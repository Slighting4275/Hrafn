//! Measure real CLI round trips and assert the effects against local fixtures.

use super::{Ctx, run_with_fixture, tree_preview};
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, Instant};

const HELP: &str = "usage: cargo xtask bench [--samples N]";

pub(super) fn run(mut args: impl Iterator<Item = String>) -> i32 {
    let samples = match args.next().as_deref() {
        None => 5,
        Some("--help" | "-h") => {
            println!("{HELP}");
            return 0;
        }
        Some("--samples") => {
            let samples = args.next().and_then(|n| n.parse::<usize>().ok());
            let Some(samples) = samples.filter(|&n| n > 0 && args.next().is_none()) else {
                eprintln!("{HELP}\nN must be a positive integer");
                return 2;
            };
            samples
        }
        Some(_) => {
            eprintln!("{HELP}");
            return 2;
        }
    };
    run_with_fixture(true, |c| {
        match benchmark(c, c.session.site(), c.session.path(), samples) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("benchmark failed: {error}");
                1
            }
        }
    })
}

fn benchmark(c: &Ctx<'_>, site: &str, work: &Path, samples: usize) -> Result<(), String> {
    let home = format!("{site}/");
    let reload = format!("{site}/reload-fixture");
    let fallback = format!("{site}/extension-frame");
    command(c, &["status"])?;
    println!(
        "Median CLI round-trip time ({} verified samples per action)",
        samples
    );

    measure("Status", samples, |_| {
        let (elapsed, out) = command(c, &["status"])?;
        let status = parse(&out)?;
        expect(
            ["extension", "browser"].iter().all(|field| {
                status[*field].as_str().is_some_and(|value| !value.is_empty())
            }),
            "status contains the extension version and browser information",
        )?;
        Ok(elapsed)
    })?;
    measure("Open a blank tab", samples, |_| {
        let (elapsed, out) = command(c, &["open", "about:blank"])?;
        ready(&out, "about:blank", None)?;
        command(c, &["tab", "close"])?;
        Ok(elapsed)
    })?;

    open(c, &home, "Hrafn test page")?;
    measure("Navigate to a local page", samples, |sample| {
        let url = format!("{site}/two?sample={sample}");
        let (elapsed, out) = command(c, &["navigate", &url])?;
        ready(&out, &url, Some("Page two"))?;
        Ok(elapsed)
    })?;
    ready(
        &command(c, &["navigate", &reload])?.1,
        &reload,
        Some("Load 1"),
    )?;
    measure("Reload the same URL", samples, |sample| {
        let (elapsed, out) = command(c, &["reload"])?;
        ready(&out, &reload, Some(&format!("Load {}", sample + 2)))?;
        Ok(elapsed)
    })?;
    ready(
        &command(c, &["navigate", &home])?.1,
        &home,
        Some("Hrafn test page"),
    )?;

    measure("Click a local button", samples, |_| {
        reset_output(c)?;
        let (elapsed, out) = command(c, &["click", "#go"])?;
        expect(out.starts_with("clicked #go"), "click acknowledged")?;
        expect_text(c, "#out", "clicked")?;
        Ok(elapsed)
    })?;
    measure("Hover over a different element", samples, |_| {
        command(c, &["hover", "#go"])?;
        command(c, &["eval", "delete rightClickTarget.dataset.approachTrusted"])?;
        let (elapsed, out) = command(c, &["hover", "#ctx"])?;
        expect(out.starts_with("hovering over #ctx"), "hover acknowledged")?;
        let (_, observed) = command(c, &["eval", "rightClickTarget.matches(':hover') && rightClickTarget.dataset.approachTrusted === 'true' && rightClickTarget.dataset.approachButtons === '0'"])?;
        expect(observed == "true", "hover delivered a trusted, unpressed move to its target")?;
        Ok(elapsed)
    })?;
    measure("Move to a button and click", samples, |_| {
        command(c, &["hover", "#ctx"])?;
        reset_output(c)?;
        command(c, &["eval", "clickTrace = []"])?;
        let (elapsed, out) = command(c, &["click", "#go"])?;
        expect(out.starts_with("clicked #go"), "click acknowledged")?;
        let (_, trace) = command(c, &["--json", "eval", "clickTrace"])?;
        expect(
            parse(&trace)? == serde_json::json!([["mousemove",0,true],["mousedown",1,true],["click",0,true]]),
            "the move reached the target before the trusted press and click",
        )?;
        expect_text(c, "#out", "clicked")?;
        Ok(elapsed)
    })?;
    let clicks = work.join("alternating-clicks.plan");
    let targets = ["#go", "#ctx"].repeat(10);
    let script: String = targets.iter().map(|target| format!("click {target}\n")).collect();
    std::fs::write(&clicks, script).map_err(|error| format!("write click replay fixture: {error}"))?;
    let clicks = clicks.to_str().ok_or("fixture plan path is not UTF-8")?;
    measure("Replay 20 alternating clicks", samples, |_| {
        command(c, &["hover", "#ctx"])?;
        command(c, &["eval", "clickTrace = null; replayHits = []"])?;
        let (elapsed, out) = command(c, &["run", clicks, "--quiet"])?;
        expect(out == "20 passed, 0 failed", "all clicks replayed")?;
        let (_, hits) = command(c, &["--json", "eval", "replayHits"])?;
        expect(
            parse(&hits)? == serde_json::json!(["go", "ctx"].repeat(10)),
            "all 20 clicks reached the intended targets in order and exactly once",
        )?;
        Ok(elapsed)
    })?;
    command(c, &["eval", "replayHits = null"])?;
    measure("Submit a local form with Enter", samples, |sample| {
        let text = format!("bench-{sample}");
        command(c, &["type", "#q", &text])?;
        let (elapsed, _) = command(c, &["keys", "Enter"])?;
        let (_, title) = command(c, &["eval", "document.title"])?;
        expect(
            title == format!("submitted:{text}"),
            "Enter submitted the form",
        )?;
        Ok(elapsed)
    })?;
    for (label, step_arg) in [("Drag across the local page", None), ("Drag with one move", Some("1"))] {
        measure(label, samples, |sample| {
            let url = format!("{home}?drag={}-{}", step_arg.unwrap_or("default"), sample);
            ready(
                &command(c, &["navigate", &url])?.1,
                &url,
                Some("Hrafn test page"),
            )?;
            command(c, &["scroll", "top"])?;
            let mut args = vec!["drag", "#src", "#dst"];
            if let Some(steps) = step_arg {
                args.extend(["--steps", steps]);
            }
            let (elapsed, _) = command(c, &args)?;
            let (_, report) = command(c, &["--json", "eval", "dragReport()"])?;
            let count = if step_arg.is_some() { 1 } else { 12 };
            expect(
                parse(&report)? == serde_json::json!(["dropped", 0, count, true]),
                "the drag kept its unpressed approach and each trusted move in order",
            )?;
            Ok(elapsed)
        })?;
    }
    measure("Instant scroll to bottom", samples, |_| {
        command(c, &["scroll", "top"])?;
        let (elapsed, out) = command(c, &["scroll", "bottom"])?;
        let y = out
            .rsplit_once("y=")
            .and_then(|(_, y)| y.strip_suffix(')'))
            .and_then(|y| y.parse::<u64>().ok());
        let (_, offsets) = command(c, &[
            "eval",
            "[Math.round(window.scrollY), document.scrollingElement.scrollHeight - document.scrollingElement.clientHeight]",
        ])?;
        let offsets = parse(&offsets)?;
        let observed = offsets[0].as_u64();
        let bottom = offsets[1].as_u64();
        expect(
            bottom.is_some_and(|bottom| bottom > 0 && observed == Some(bottom)),
            &format!("the page reached its maximum scroll offset (observed {observed:?}, maximum {bottom:?}, command {out:?})"),
        )?;
        expect(
            observed == y,
            "reported scroll position matches the browser",
        )?;
        Ok(elapsed)
    })?;

    measure("Scroll a page with the wheel", samples, |sample| {
        let (direction, offset, change) = if sample % 2 == 0 {
            ("down", "0", ">")
        } else {
            ("up", "document.scrollingElement.scrollHeight", "<")
        };
        let reset_scroll = format!(
            "window.scrollTo(0, {offset}); new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))"
        );
        command(c, &["eval", &reset_scroll])?;
        command(
            c,
            &[
                "eval",
                "window.wheelStart = window.scrollY; window.wheelEnd = null; document.addEventListener('scrollend', () => { window.wheelEnd = window.scrollY }, {once: true})",
            ],
        )?;
        let (elapsed, out) = command(c, &["scroll", direction])?;
        let check = format!(
            "window.wheelEnd === window.scrollY && window.scrollY {change} window.wheelStart ? Math.round(window.scrollY) : null"
        );
        let (_, offset) = command(c, &["eval", &check])?;
        expect(
            offset.parse::<u64>().is_ok() && out == format!("scrolled {direction} (y={offset})"),
            "the wheel moved in the requested direction and reported the final position",
        )?;
        Ok(elapsed)
    })?;
    command(c, &["scroll", "top"])?;
    command(
        c,
        &[
            "eval",
            "window.addEventListener('wheel', event => event.preventDefault(), {once: true, passive: false})",
        ],
    )?;
    let (_, out) = command(c, &["scroll", "down"])?;
    expect(
        out == "scrolled down (y=0)",
        "a canceled wheel event leaves the page in place",
    )?;

    let settle = work.join("settle-response.plan");
    let request = "window.settleBody = null; fetch('/bench/settle', {cache: 'no-store'}).then(response => { response.text().then(body => { window.settleBody = body; }); })";
    let check = "if (window.settleBody !== 'ready') throw new Error('wait-stable returned before the response completed')";
    let script = format!(
        "eval {}\nwait-stable --ms 0 --timeout 2000\neval {}\n",
        serde_json::json!(request), serde_json::json!(check),
    );
    std::fs::write(&settle, script).map_err(|error| format!("write response fixture: {error}"))?;
    let settle = settle.to_str().ok_or("fixture plan path is not UTF-8")?;
    measure("Replay with a pending response", samples, |_| {
        let (elapsed, out) = command(c, &["run", settle])?;
        expect(out.ends_with("3 passed, 0 failed"), "the plan waited for the complete response")?;
        Ok(elapsed)
    })?;

    let plan = work.join("bench.plan");
    std::fs::write(&plan, "click #go\n").map_err(|e| format!("write fixture plan: {e}"))?;
    let plan = plan.to_str().ok_or("fixture plan path is not UTF-8")?;
    measure("Replay one click on a quiet page", samples, |_| {
        reset_output(c)?;
        let (elapsed, out) = command(c, &["run", plan, "--quiet"])?;
        expect(out == "1 passed, 0 failed", "replay completed its click")?;
        expect_text(c, "#out", "clicked")?;
        Ok(elapsed)
    })?;

    let replay = work.join("replay-many.plan");
    let steps = 100;
    let script: String = (0..steps)
        .map(|step| format!(
            "eval window.replayCount = window.replayCount === {step} ? {} : -1\n",
            step + 1
        ))
        .collect();
    std::fs::write(&replay, script).map_err(|error| format!("write replay fixture: {error}"))?;
    let replay = replay.to_str().ok_or("replay fixture path is not UTF-8")?;
    measure("Replay 100 browser commands", samples, |_| {
        command(c, &["eval", "window.replayCount = 0"])?;
        let (elapsed, out) = command(c, &["run", replay, "--quiet"])?;
        expect(out == "100 passed, 0 failed", "all replay steps succeeded")?;
        let (_, count) = command(c, &["eval", "window.replayCount"])?;
        expect(count == "100", "replay commands ran in order and exactly once")?;
        Ok(elapsed)
    })?;

    let expression = r#"Array.from({length: 12000}, (_, i) => ({i,role:"item",text:"Row " + i + " • name\nnext line",ids:[i,i+1]}))"#;
    let quiet_eval = format!("(window.quietCount += 1, {expression})");
    std::fs::write(plan, format!("eval {}\n", serde_json::json!(quiet_eval)))
        .map_err(|error| format!("write quiet eval fixture: {error}"))?;
    measure("Replay an eval with a large unused reply", samples, |_| {
        command(c, &["eval", "window.quietCount = 0"])?;
        let (elapsed, out) = command(c, &["run", plan, "--quiet"])?;
        expect(out == "1 passed, 0 failed", "quiet replay reports success")?;
        let (_, count) = command(c, &["eval", "window.quietCount"])?;
        expect(count == "1", "the quiet evaluation ran exactly once")?;
        Ok(elapsed)
    })?;
    let mut reply_bytes = 0;
    measure("Copy a large browser reply", samples, |_| {
        let (elapsed, out) = command(c, &["--json", "eval", expression])?;
        reply_bytes = out.len();
        let rows = parse(&out)?;
        expect(
            rows.as_array().is_some_and(|rows| rows.len() == 12000)
                && rows[0]["text"] == "Row 0 • name\nnext line"
                && rows[11999]["i"] == 11999
                && rows[11999]["ids"] == serde_json::json!([11999, 12000]),
            "the large reply kept its rows, Unicode, and line breaks",
        )?;
        Ok(elapsed)
    })?;
    println!("Large browser reply bytes: {reply_bytes}");

    let panel = r#"<section id="bench-panel" aria-label="Read panel"><h2>Read panel</h2><button id="bench-confirm">Confirm</button></section>"#;
    let sibling = "<section><h2>Unrelated heading</h2><button>Unrelated button</button><p>Unrelated description</p></section>";
    let enlarge_page = format!(
        "document.body.insertAdjacentHTML('beforeend', {} + {}.repeat(400))",
        serde_json::json!(panel),
        serde_json::json!(sibling),
    );
    command(c, &["eval", &enlarge_page])?;
    measure("Read a small accessibility subtree", samples, |_| {
        let (elapsed, out) = command(c, &["read", "#bench-panel", "--tree-only"])?;
        expect(
            out == "- region \"Read panel\" [e1]\n  - heading \"Read panel\" (level=2) [e2]\n  - button \"Confirm\" [e3]",
            "the scoped tree contains the panel and its element references",
        )?;
        Ok(elapsed)
    })?;
    let (_, html) = command(c, &["html", "e3"])?;
    expect(
        html.contains(r#"id="bench-confirm""#),
        "the scoped button reference resolves to the same element",
    )?;
    let (_, full_tree) = command(c, &["read", "--tree-only"])?;
    let expected_preview = tree_preview(&full_tree, 160);
    measure("Read a bounded accessibility preview", samples, |_| {
        let (elapsed, out) = command(c, &["read", "--tree-only", "--max-chars", "160"])?;
        expect(out == expected_preview, "the preview matches the full tree prefix and refs")?;
        Ok(elapsed)
    })?;
    measure("Read the full accessibility tree", samples, |_| {
        let (elapsed, out) = command(c, &["read", "--tree-only"])?;
        expect(
            out.contains("Unrelated heading") && out.contains("truncated"),
            "the full tree includes unrelated sections and respects the output limit",
        )?;
        Ok(elapsed)
    })?;

    open(c, &fallback, "Hrafn test page")?;
    command(
        c,
        &[
            "wait-for",
            "--text",
            "Extension frame loaded",
            "--timeout",
            "2500",
        ],
    )?;
    let (ok, _, error) = c.h(&["eval", "document.title"]);
    expect(
        !ok && error.contains("Cannot access a chrome-extension:// URL of different extension"),
        "the extension frame blocks the debugger before timing the fallback click",
    )?;
    measure("Main-page fallback click", samples, |sample| {
        let input = format!("fixture input {sample}");
        command(c, &["type", "#q", &input])?;
        expect_text(
            c,
            "#out",
            &format!("field received {} characters", input.len()),
        )?;
        let (elapsed, out) = command(c, &["click", "#go"])?;
        expect(
            out.starts_with("clicked #go"),
            "fallback click acknowledged",
        )?;
        expect_text(c, "#out", "clicked")?;
        Ok(elapsed)
    })?;
    let chatgpt = format!("{site}/chatgpt?send-button");
    open(c, &chatgpt, "ChatGPT")?;
    let mut first_bytes = Vec::with_capacity(samples);
    measure("Stream a fixture chat answer", samples, |sample| {
        let prompt = format!("Ravens-{sample}");
        let start = Instant::now();
        let (output, first_byte) = c.session
            .output_with_first_byte(&["chatgpt", "send", &prompt, "--stream", "--timeout", "8"])
            .map_err(|error| error.to_string())?;
        let elapsed = start.elapsed();
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
        let answer = String::from_utf8_lossy(&output.stdout);
        expect(
            answer.trim() == format!("You said: {prompt}. Ravens fly at dawn."),
            "the stream contains the complete answer for this prompt",
        )?;
        first_bytes.push(first_byte.ok_or("the stream produced no output")?);
        Ok(elapsed)
    })?;
    print_times("First streamed chat text", &mut first_bytes);
    let history = r#"(() => {
        const words = '<p>A longer prior message in the fixture, with enough text to require layout.</p>'.repeat(10);
        const thread = document.getElementById('thread');
        thread.innerHTML = Array.from({length: 900}, (_, i) =>
            ['user', 'assistant'].map(role =>
                `<article data-content-search-unit-key="fixture:${i}:${role}"><p>${role} ${i} notes</p>${words}</article>`
            ).join('')
        ).join('');
    })()"#;
    command(c, &["eval", history])?;
    measure("Check a long chat's status", samples, |_| {
        let (elapsed, out) = command(c, &["--json", "chatgpt", "status"])?;
        let state = parse(&out)?;
        expect(
            state["assistant_count"] == 900
                && state["last"].as_str().is_some_and(|text| text.starts_with("assistant 899 notes")),
            "status includes the complete answer count and latest text",
        )?;
        Ok(elapsed)
    })?;
    command(c, &["eval", r#"(() => {
        const def = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'innerText');
        window.hrafnFixtureHistoryReads = 0;
        Object.defineProperty(HTMLElement.prototype, 'innerText', {
            configurable: true, set: def.set, get() {
                if (this.hasAttribute('data-content-search-unit-key')) window.hrafnFixtureHistoryReads++;
                return def.get.call(this);
            }
        });
    })()"#])?;
    command(c, &["--json", "chatgpt", "status"])?;
    let (_, reads) = command(c, &["eval", "window.hrafnFixtureHistoryReads"])?;
    println!("Message bodies read by a status check: {reads}");
    Ok(())
}

fn measure(
    label: &str,
    samples: usize,
    mut sample: impl FnMut(usize) -> Result<Duration, String>,
) -> Result<(), String> {
    let mut times = (0..samples)
        .map(|i| sample(i).map_err(|e| format!("{label}, sample {}: {e}", i + 1)))
        .collect::<Result<Vec<_>, _>>()?;
    print_times(label, &mut times);
    Ok(())
}

fn print_times(label: &str, times: &mut [Duration]) {
    times.sort_unstable();
    let samples = times.len();
    let left = times[(samples - 1) / 2];
    let right = times[samples / 2];
    let median = left + (right - left) / 2;
    let millis = |duration: Duration| duration.as_secs_f64() * 1000.0;
    println!(
        "{label:<32} {:>7.1} ms ({:.1}–{:.1} ms)",
        millis(median),
        millis(times[0]),
        millis(times[samples - 1]),
    );
}

fn command(c: &Ctx<'_>, args: &[&str]) -> Result<(Duration, String), String> {
    let start = Instant::now();
    let (ok, stdout, stderr) = c.h(args);
    let elapsed = start.elapsed();
    if ok {
        Ok((elapsed, stdout.trim().to_owned()))
    } else {
        Err(format!(
            "hrafn {} failed: {} {}",
            args.join(" "),
            stdout.trim(),
            stderr.trim()
        ))
    }
}

fn parse(output: &str) -> Result<Value, String> {
    serde_json::from_str(output).map_err(|e| format!("expected a JSON browser response: {e}"))
}

fn open(c: &Ctx<'_>, url: &str, title: &str) -> Result<(), String> {
    ready(&command(c, &["open", url])?.1, url, Some(title))
}

fn ready(output: &str, url: &str, title: Option<&str>) -> Result<(), String> {
    let tab = parse(output)?;
    expect(
        tab["status"] == "complete" && tab["url"] == url,
        "expected URL finished loading",
    )?;
    if let Some(title) = title {
        expect(
            tab["title"] == title,
            &format!("loaded document has title {title:?}"),
        )?;
    }
    Ok(())
}

fn reset_output(c: &Ctx<'_>) -> Result<(), String> {
    command(
        c,
        &[
            "eval",
            "document.getElementById('out').textContent = 'waiting'",
        ],
    )?;
    Ok(())
}

fn expect_text(c: &Ctx<'_>, selector: &str, expected: &str) -> Result<(), String> {
    let (_, text) = command(c, &["read", selector, "--text-only"])?;
    expect(
        text == expected,
        &format!("{selector} contains {expected:?}"),
    )
}

fn expect(condition: bool, description: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(description.into())
    }
}
