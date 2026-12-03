//! End-to-end test: a throwaway headless Brave with its own temporary profile loads
//! the built extension, starts the real `hrafn` host, and every CLI command is run
//! against a small local test site. The user's own browser and profile are untouched.

mod bench;
mod interrupt;
mod process;
mod session;
#[cfg(unix)]
#[path = "e2e_firefox.rs"]
pub(crate) mod firefox;

use self::interrupt::Interrupt;
use self::session::BrowserSession;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PAGE_ONE: &str = r#"<!doctype html><html lang="en"><head><title>Hrafn test page</title></head><body>
<h1>Hrafn test</h1>
<button id="go" onclick="document.getElementById('out').textContent='clicked'">Press me</button>
<p id="out">waiting</p>
<label for="name">Your name</label> <input id="name" value="old">
<select id="color"><option value="red">Red</option><option value="blue">Blue</option></select>
<form id="f" onsubmit="event.preventDefault(); document.title='submitted:' + document.getElementById('q').value">
  <input id="q" aria-label="Search box"></form>
<a href="/two">Second page</a>
<div id="dbl" ondblclick="this.textContent='double'">double me</div>
<div id="ctx" oncontextmenu="event.preventDefault(); this.textContent='right'">right me</div>
<div id="src" style="width:80px;height:30px;background:#ccc">drag me</div>
<div id="dst" style="width:120px;height:40px;background:#eee;margin-top:20px">drop here</div>
<input type="file" id="files" multiple onchange="document.getElementById('picked').textContent = [...this.files].map((f) => f.name + ':' + f.size).join(',')"><span id="picked"></span>
<button id="later-btn" onclick="setTimeout(() => { const p = document.createElement('p'); p.id = 'later'; p.textContent = 'Arrived late'; document.body.appendChild(p); }, 700)">Load later</button>
<div style="height:3000px"></div><p id="bottom">Bottom of page</p>
<script>
console.log("hello from page");
fetch("/api/data").then(r => r.json()).then(d => console.log("data", d.n));
const rightClickTarget = document.getElementById("ctx");
rightClickTarget.addEventListener("mousemove", (event) => {
  rightClickTarget.dataset.approachButtons = event.buttons;
  rightClickTarget.dataset.approachTrusted = event.isTrusted;
});
const clickTarget = document.getElementById("go");
let clickTrace;
let replayHits;
document.addEventListener("click", (event) => {
  if (replayHits) replayHits.push(event.isTrusted ? event.target.id : null);
});
clickTarget.addEventListener("mousemove", (event) => {
  if (clickTrace) clickTrace.push([event.type, event.buttons, event.isTrusted]);
});
clickTarget.addEventListener("mousedown", (event) => {
  if (clickTrace) clickTrace.push([event.type, event.buttons, event.isTrusted]);
});
clickTarget.addEventListener("click", (event) => {
  if (clickTrace) clickTrace.push([event.type, event.buttons, event.isTrusted]);
});
// Track the last movement onto the source before the press and finish the drag
// on release. Keep the state synchronous so earlier clicks cannot clear it late.
const dragSource = document.getElementById("src");
const dragTarget = document.getElementById("dst");
let dragging = false;
const dragMoves = [];
dragSource.addEventListener("mousemove", (event) => {
  if (!dragging) dragSource.dataset.approachButtons = event.buttons;
});
document.addEventListener("mousedown", (event) => {
  dragging = event.target === dragSource && event.button === 0;
  if (dragging) dragMoves.length = 0;
}, true);
document.addEventListener("mousemove", (event) => {
  if (dragging) dragMoves.push({ y: event.clientY, buttons: event.buttons, trusted: event.isTrusted });
}, true);
document.addEventListener("mouseup", (event) => {
  if (dragging && event.target === dragTarget && event.button === 0) {
    dragTarget.textContent = "dropped";
  }
  dragging = false;
}, true);
function dragReport() {
  return [dragTarget.textContent, Number(dragSource.dataset.approachButtons), dragMoves.length,
    dragMoves.every((move, index) => move.trusted && move.buttons === 1 &&
      (index === 0 || move.y > dragMoves[index - 1].y))];
}
</script></body></html>"#;

/// Mock of ChatGPT's late-2026 page structure, as seen on the real site: messages
/// tagged `data-content-search-unit-key="<conv>:<n>:<role>"` with "… said:" labels,
/// hidden duplicate model/Stop buttons, a visible Stop button only while
/// answering, and no data-testid attributes.
const FAKE_CHATGPT: &str = r#"<!doctype html><html><head><title>ChatGPT</title></head><body>
<nav><a href="/c/conv-one">First chat</a> <a href="/c/conv-two">Second chat</a></nav>
<button aria-label="Select ChatGPT model" aria-haspopup="menu" style="display:none">Select effortTest-4HighLow</button>
<button aria-label="Stop" style="display:none"></button>
<button id="model" aria-label="Select ChatGPT model" aria-haspopup="menu" onclick="document.getElementById('menu').hidden = false">Test-4<br>High</button>
<div id="menu" role="menu" hidden><div role="menuitem" onclick="pick(this)">Test-5 mini</div><div role="menuitem" onclick="pick(this)">Test-5 pro</div></div>
<main id="thread"></main>
<form id="f"><div id="prompt-textarea" contenteditable="true" style="min-height:2em;border:1px solid #888"></div></form>
<script>
let n = 0;
function pick(el) { document.getElementById('model').innerHTML = el.textContent + '<br>High'; document.getElementById('menu').hidden = true; }
function unit(role, label) { const d = document.createElement('div'); d.setAttribute('data-content-search-unit-key', 'conv-x:' + (n++) + ':' + role);
  const h = document.createElement('h5'); h.textContent = label; d.appendChild(h); const body = document.createElement('div'); d.appendChild(body);
  document.getElementById('thread').appendChild(d); return body; }
const box = document.getElementById('prompt-textarea');
function send() {
  const prompt = box.textContent.trim(); box.textContent = '';
  unit('user', 'You said:').textContent = prompt;
  const a = unit('assistant', 'ChatGPT said:');
  const stop = document.createElement('button'); stop.setAttribute('aria-label', 'Stop'); stop.textContent = '■'; document.body.appendChild(stop);
  const words = ('You said: ' + prompt + '. Ravens fly at dawn.').split(' ');
  let i = 0;
  const t = setInterval(() => { a.textContent += (i ? ' ' : '') + words[i++]; if (i >= words.length) { clearInterval(t); stop.remove(); } }, 80);
  stop.onclick = () => { clearInterval(t); stop.remove(); };
}
if (location.search.startsWith('?send-button')) {
  const enableDelay = location.search === '?send-button-slow' ? 450 : 50;
  const button = document.createElement('button');
  button.type = 'button';
  button.setAttribute('aria-label', 'Send prompt');
  button.textContent = 'Send';
  button.disabled = true;
  button.onclick = () => { button.disabled = true; send(); };
  box.after(button);
  box.addEventListener('input', () => {
    button.disabled = true;
    setTimeout(() => { button.disabled = !box.textContent.trim(); }, enableDelay);
  });
} else {
  box.addEventListener('keydown', (e) => {
    if (e.key !== 'Enter') return;
    e.preventDefault();
    send();
  });
}
</script></body></html>"#;

const FAKE_LINKEDIN_JOB: &str = r#"<!doctype html><html><head><title>Warehouse Lead | Example Freight | LinkedIn</title></head><body>
<h1 class="job-details-jobs-unified-top-card__job-title">Warehouse Lead</h1>
<div class="job-details-jobs-unified-top-card__company-name"><a>Example Freight</a></div>
<div class="job-details-jobs-unified-top-card__primary-description-container"><span class="tvm__text">Springfield, WA</span> · 3 days ago · 25 applicants</div>
<button class="job-details-fit-level-preferences"><span>Full-time</span></button>
<div class="jobs-description__content"><p>Lead a small warehouse team.</p><p>Forklift experience helps.</p></div>
</body></html>"#;

/// Late-2026 LinkedIn job search page: scrambled class names, facts joined with
/// " · ", an upsell line, and a long paragraph mentioning "Applicants".
const FAKE_LINKEDIN_JOB_2026: &str = r#"<!doctype html><html><head><title>Parcel Courier | Example Parcel Co | LinkedIn</title></head><body>
<h1 class="x9f2">0 notifications</h1>
<ul class="a81kq"><li class="b2xx"><span>Selected, Parcel Courier</span><span class="zz1">Parcel Courier</span><div>Example Parcel Co</div><div>Springfield, WA</div></li></ul>
<div class="p0q"><div class="r7t"><div><span class="k3j">Parcel Courier</span></div><div>Example Parcel Co</div>
<div>Springfield, WA · 2 weeks ago · 19 people clicked apply</div><div>Full-time</div><div>Pay: $25.42/hr-$35.96/hr</div><div>Try Premium for $0</div></div>
<section><h2>About the job</h2><p>Deliver parcels on a set route.</p><p>Applicants who need accommodations can ask at any time during the process, which is described in detail here for people who want it.</p></section>
<section><h2>About the company</h2><p>Example Parcel Co moves boxes.</p></section></div>
</body></html>"#;

const FAKE_LINKEDIN_EVENT: &str =r#"<!doctype html><html><head><title>Raven Meetup | LinkedIn</title>
<script type="application/ld+json">{"@context":"https://schema.org","@type":"Event","name":"Raven Meetup","startDate":"2026-12-01T18:00","organizer":{"@type":"Organization","name":"Example Birders"},"location":{"@type":"VirtualLocation","url":"https://example.com/live"},"description":"An evening about corvids."}</script></head><body>
<h1>Raven Meetup</h1><a id="att" href="javascript:void 0">12 attendees</a>
<div id="dlg" role="dialog" hidden><div class="artdeco-modal__content" style="height:120px;overflow:auto"><ul id="people"></ul></div></div>
<script>
let n = 0;
function more() { const ul = document.getElementById('people'); for (let k = 0; k < 4 && n < 12; k++, n++) {
  const li = document.createElement('li'); li.innerHTML = '<a href="https://www.linkedin.com/in/person-' + n + '?mini=1">Person ' + n + '</a><div>Bird watcher ' + n + '</div><button>Connect</button>'; li.style.height = '40px'; ul.appendChild(li); } }
document.getElementById('att').onclick = () => { document.getElementById('dlg').hidden = false; more(); };
document.querySelector('.artdeco-modal__content').addEventListener('scroll', (e) => { const s = e.target; if (s.scrollTop + s.clientHeight >= s.scrollHeight - 5) more(); });
</script></body></html>"#;

const FAKE_LINKEDIN_POST: &str = r#"<!doctype html><html><head><title>Post | LinkedIn</title></head><body>
<div class="feed-shared-update-v2"><div class="update-components-actor__title"><span aria-hidden="true">Example Person</span></div>
<div class="update-components-actor__description"><span aria-hidden="true">Ornithologist</span></div>
<div class="update-components-text">Ravens can count to seven.</div>
<span class="social-details-social-counts__reactions-count">42</span><button class="social-details-social-counts__comments">5 comments</button></div>
</body></html>"#;

const FAKE_GOOGLE_DOC: &str = r#"<!doctype html><html><head><title>Test Doc - Google Docs</title></head><body>
<div class="kix-appview-editor" contenteditable="true" style="min-height:4em;border:1px solid #888">Existing text.</div>
</body></html>"#;

const FAKE_GOOGLE_SHEET: &str = r#"<!doctype html><html><head><title>Test Sheet - Google Sheets</title></head><body><div>grid</div></body></html>"#;

const FAKE_GOOGLE_SLIDES: &str = r##"<!doctype html><html><head><title>Test Deck - Google Slides</title></head><body>
<svg width="200" height="260">
  <g onclick="go(1)"><rect class="punch-filmstrip-thumbnail" x="0" y="0" width="200" height="120" fill="#ddd"></rect><text x="10" y="60">Opening slide</text></g>
  <g onclick="go(2)"><rect class="punch-filmstrip-thumbnail" x="0" y="130" width="200" height="120" fill="#ddd"></rect><text x="10" y="190">Second slide</text></g>
</svg>
<div id="speakernotes">Notes for slide 1</div>
<script>function go(n) { document.getElementById('speakernotes').textContent = 'Notes for slide ' + n; }</script>
</body></html>"##;

const PAGE_TWO: &str =r#"<!doctype html><html><head><title>Page two</title></head><body><h1>Page two</h1></body></html>"#;

struct Ctx<'a> {
    session: BrowserSession<'a>,
    failures: Vec<String>,
}

impl Ctx<'_> {
    fn h(&self, args: &[&str]) -> (bool, String, String) {
        let out = self.session.output(args).expect("run hrafn");
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// Run a command and check its output with `ok`.
    fn check(&mut self, label: &str, args: &[&str], ok: impl Fn(&str) -> bool) -> String {
        let (success, out, err) = self.h(args);
        if success && ok(&out) {
            eprintln!("PASS {label}");
        } else {
            eprintln!("FAIL {label}\n     hrafn {}\n     stdout: {}\n     stderr: {}", args.join(" "), out.trim(), err.trim());
            self.failures.push(label.to_string());
        }
        out
    }
}

fn tree_preview(tree: &str, max: usize) -> String {
    let mut prefix = String::new();
    for line in tree.lines() {
        if prefix.len() + line.len() + 1 > max {
            prefix.push_str("… (truncated; use --max-chars or read <ref> for a part of the page)");
            return prefix;
        }
        prefix.push_str(line);
        prefix.push('\n');
    }
    prefix.trim_end().to_owned()
}

fn extension_frame_fixture(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("manifest.json"), serde_json::json!({
        "manifest_version": 3,
        "name": "Hrafn extension frame fixture",
        "version": "1.0",
        "content_scripts": [{"matches": ["http://127.0.0.1/extension-frame*"], "js": ["embed.js"]}],
        "web_accessible_resources": [{"resources": ["frame.html"], "matches": ["http://127.0.0.1/*"]}]
    }).to_string()).unwrap();
    std::fs::write(dir.join("embed.js"), r#"
        const frame = document.createElement('iframe');
        frame.id = 'other-extension';
        frame.src = chrome.runtime.getURL('frame.html');
        frame.addEventListener('load', () => document.body.append('Extension frame loaded'));
        if (location.search === '?dynamic') {
            const show = document.createElement('button');
            show.id = 'show-extension-frame';
            show.textContent = 'Show extension frame';
            let clicks = 0;
            show.addEventListener('click', () => {
                document.querySelector('#out').textContent = `Frame click count: ${++clicks}`;
                document.body.prepend(frame);
            });
            document.body.prepend(show);
        } else {
            document.body.prepend(frame);
        }
        document.querySelector('#q').addEventListener('input', (event) => {
            document.querySelector('#out').textContent = `field received ${event.target.value.length} characters`;
            if (event.target.value === 'show late action') setTimeout(() => {
                const action = document.createElement('button');
                action.id = 'late-action';
                action.textContent = 'Late action';
                action.addEventListener('click', () => document.querySelector('#out').textContent = 'Late action clicked');
                document.body.prepend(action);
            }, 180);
        });
        const number = document.createElement('input');
        number.type = 'number';
        number.id = 'fixture-number';
        number.addEventListener('input', () => document.querySelector('#out').textContent = `numeric value ${number.value}`);
        document.body.prepend(number);
        const changeAddress = document.createElement('button');
        changeAddress.id = 'change-address';
        changeAddress.textContent = 'Change address';
        changeAddress.addEventListener('click', () => setTimeout(() => {
            location.hash = 'changed';
            document.body.append('Address change complete');
        }, 700));
        document.body.prepend(changeAddress);
    "#).unwrap();
    std::fs::write(dir.join("frame.html"), "<!doctype html><p>Private fixture frame content</p>").unwrap();
}

fn run_with_fixture(
    unsandboxed: bool,
    run: impl FnOnce(&mut Ctx<'_>) -> i32,
) -> i32 {
    let source = match crate::source_digest() {
        Ok(source) => source,
        Err(error) => {
            eprintln!("read browser test build inputs: {error}");
            return 2;
        }
    };
    let (brave, program, base) = match fixture_config(unsandboxed) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    eprintln!("browser: {brave} (headless throwaway profile)");
    Interrupt::run(|interrupt| {
        let session = match BrowserSession::start_chromium(&base, &brave, program.as_deref(), interrupt) {
            Ok(session) => session,
            Err(error) => {
                eprintln!("{error}");
                return 2;
            }
        };
        match crate::source_digest() {
            Ok(current) if current == source => eprintln!("fixture source SHA-256 {source}"),
            Ok(_) => {
                eprintln!("source changed while preparing the browser fixture. Run the command again for the new source.");
                return 2;
            }
            Err(error) => {
                eprintln!("verify browser test build inputs: {error}");
                return 2;
            }
        }
        let mut c = Ctx { session, failures: Vec::new() };
        let result = run(&mut c);
        if let Err(error) = c.session.stop() {
            eprintln!("{error}");
            return 1;
        }
        result
    })
}

#[cfg(unix)]
fn fixture_config(unsandboxed: bool) -> Result<(String, Option<PathBuf>, PathBuf), String> {
    // Sandboxed runs use the installed host. Direct runs copy each freshly
    // built artifact into the private work directory.
    let package = std::env::var_os("HRAFN_TEST_PACKAGE").map(PathBuf::from);
    if let Some(package) = &package {
        if !unsandboxed || !package.is_dir() {
            return Err("Linux package testing needs an extracted HRAFN_TEST_PACKAGE and unsandboxed mode".into());
        }
    } else {
        crate::compile();
    }
    let (brave, program) = if unsandboxed {
        let b = std::env::var("BRAVE_BIN").unwrap_or_else(|_| "/opt/brave-bin/brave".into());
        (b, package)
    } else {
        if !crate::system_host_current() {
            return Err(format!(
                "The sandboxed test needs the current host installed at {}.\nRun:\n\n    {}\n\nor use `cargo xtask e2e --unsandboxed`.",
                crate::SYSTEM_HOST,
                crate::sudo_install_command()
            ));
        }
        (std::env::var("BRAVE_BIN").unwrap_or_else(|_| "brave".into()), Some(PathBuf::from(crate::SYSTEM_HOST)))
    };
    Ok((brave, program, crate::home().join(".config/BraveSoftware")))
}

#[cfg(windows)]
fn fixture_config(_: bool) -> Result<(String, Option<PathBuf>, PathBuf), String> {
    let package = std::env::var_os("HRAFN_TEST_PACKAGE").map(PathBuf::from)
        .ok_or("Set HRAFN_TEST_PACKAGE to the extracted Windows release package")?;
    let brave = std::env::var("BRAVE_BIN")
        .map_err(|_| "Set BRAVE_BIN to the full path to the test browser executable")?;
    Ok((brave, Some(package), std::env::temp_dir()))
}

pub fn run(unsandboxed: bool) -> i32 {
    run_with_fixture(unsandboxed, run_suite)
}

pub fn benchmark(args: impl Iterator<Item = String>) -> i32 {
    bench::run(args)
}

fn run_suite(c: &mut Ctx<'_>) -> i32 {
    let site = c.session.site().to_owned();
    let work = c.session.path().to_owned();
    c.check("status", &["status"], |o| o.contains("\"extension\"") && o.contains("Chrome/"));
    page_commands(c, &site, &work);
    plan_replay(c, &site, &work);
    extension_frame_commands(c, &site, &work);
    site_adapters(c, &site, &work);

    if let Err(error) = c.session.stop() {
        eprintln!("{error}");
        return 1;
    }
    // Give the host a moment to notice the browser is gone and remove its socket.
    std::thread::sleep(Duration::from_millis(500));
    let (ok, _, err) = c.h(&["status"]);
    if !ok && err.contains("No browser is connected") {
        eprintln!("PASS clear message when the browser is gone");
    } else {
        eprintln!("FAIL message when the browser is gone: {err}");
        c.failures.push("disconnected message".into());
    }

    if c.failures.is_empty() {
        eprintln!("\nALL E2E CHECKS PASSED");
        0
    } else {
        eprintln!("\n{} FAILED: {}", c.failures.len(), c.failures.join(", "));
        1
    }
}

fn page_commands(c: &mut Ctx<'_>, site: &str, work: &Path) {
    c.check("open the redirect fixture", &["open", &format!("{site}/redirect-start")], |_| true);
    c.check("click through two redirects", &["click", "#redirect"], |o| o.contains("clicked #redirect"));
    c.check("the redirected document has loaded", &["wait-for", "--text", "Page two", "--timeout", "2500"], |o| o.contains("is there"));
    c.check("redirected page settles", &["wait-stable", "--timeout", "1500"], |o| o.contains("stable"));
    c.check("network log shows both redirect statuses", &["net", "log", "--filter", "/redirect"], |o| {
        o.lines().any(|l| l.contains("302") && l.ends_with("/redirect"))
            && o.lines().any(|l| l.contains("307") && l.ends_with("/redirect-last"))
    });
    c.check("close the redirect fixture", &["tab", "close"], |o| o.contains("closed tab"));
    c.check("open the counted reload fixture", &["open", &format!("{site}/reload-fixture")], |o| o.contains("Load 1"));
    c.check("reload returns the new document at the same URL", &["reload"], |o| {
        o.contains("Load 2") && o.contains("\"status\": \"complete\"")
    });
    c.check("close the reload fixture", &["tab", "close"], |o| o.contains("closed tab"));
    refs_after_detached_navigation(c, site);
    let url = format!("{site}/");
    let opened = c.check("open", &["open", &url], |o| o.contains("Hrafn test page"));
    let main_tab = serde_json::from_str::<serde_json::Value>(&opened).unwrap_or_default()["id"]
        .as_i64().unwrap_or_default().to_string();
    c.check("tabs lists the current tab", &["tabs"], |o| o.lines().any(|l| l.starts_with('*') && l.contains("Hrafn test page")));
    c.check("network log covers the first load", &["net", "log"], |o| o.contains("/api/data") && o.contains(&format!("{site}/")));
    c.check("reload", &["reload"], |o| o.contains("Hrafn test page"));
    c.check("wait-stable", &["wait-stable"], |o| o.contains("stable"));
    let tree = c.check("read tree", &["read", "--tree-only"], |o| o.contains("heading \"Hrafn test\"") && o.contains("button \"Press me\""));
    let preview = tree_preview(&tree, 256);
    c.check("bounded read preserves the outline and refs", &["read", "--tree-only", "--max-chars", "256"], |o| {
        o.trim_end() == preview
    });
    c.check("scoped tree keeps the accessible name and value", &["read", "#name", "--tree-only"], |o| {
        o.contains(r#"textbox "Your name" (value="old") [e1]"#)
    });
    let tree = c.check("restore full-tree refs", &["read", "--tree-only"], |o| o == tree);
    let button_ref = tree
        .lines()
        .find(|l| l.contains("button \"Press me\""))
        .and_then(|l| l.rsplit('[').next())
        .map(|r| r.trim_end_matches(']').to_string())
        .unwrap_or_default();
    c.check("read text", &["text"], |o| o.contains("Bottom of page") && o.contains("waiting"));
    c.check("find", &["find", "press", "--role", "button"], |o| o.contains("button \"Press me\""));
    c.check("click by ref", &["click", &button_ref], |o| o.contains("clicked"));
    c.check("click changed the page", &["eval", "document.getElementById('out').textContent"], |o| o.trim() == "clicked");
    c.check("type replaces", &["type", "#name", "Test User"], |o| o.contains("typed 9"));
    c.check("typed value", &["eval", "document.getElementById('name').value"], |o| o.trim() == "Test User");
    c.check("type --append", &["type", "#name", "!", "--append"], |_| true);
    c.check("appended value", &["eval", "document.getElementById('name').value"], |o| o.trim() == "Test User!");
    c.check("type text that looks like a global flag", &["type", "#name", "--json"], |o| o.contains("typed 6"));
    c.check("flag-like text is entered literally", &["eval", "document.getElementById('name').value"], |o| o.trim() == "--json");
    c.check("restore the form value", &["type", "#name", "Test User!"], |o| o.contains("typed 10"));
    c.check("select", &["select", "#color", "blue"], |o| o.contains("blue"));
    c.check("type into form", &["type", "#q", "ravens"], |_| true);
    c.check("keys Enter submits", &["keys", "Enter"], |_| true);
    c.check("form submitted", &["eval", "document.title"], |o| o.trim() == "submitted:ravens");
    c.check("keys Control+A", &["keys", "Control+a"], |_| true);
    c.check("scroll bottom", &["scroll", "bottom"], |o| !o.contains("y=0)"));
    c.check("scroll up (wheel)", &["scroll", "up"], |o| o.contains("scrolled up"));
    c.check("scroll top", &["scroll", "top"], |o| o.contains("y=0)"));
    c.check("html", &["html", "#out"], |o| o.contains("<p id=\"out\">clicked</p>"));
    c.check("hover", &["hover", "a"], |o| o.contains("hovering"));
    c.check("console log", &["console"], |o| o.contains("hello from page") && o.contains("data 42"));
    c.check("network log", &["net", "log", "--filter", "api"], |o| o.contains("/api/data") && o.contains("200"));
    c.check("cookies", &["cookies", "127.0.0.1"], |o| o.contains("hrafn_test"));

    // ---- extras
    c.check("double-click", &["dblclick", "#dbl"], |o| o.contains("double-clicked"));
    c.check("double-click worked", &["eval", "document.getElementById('dbl').textContent"], |o| o.trim() == "double");
    c.check("right-click", &["rightclick", "#ctx"], |o| o.contains("right-clicked"));
    c.check(
        "right-click worked after an unpressed move",
        &["eval", "(() => { const target = document.getElementById('ctx'); return target.textContent + ':' + target.dataset.approachButtons; })()"],
        |o| o.trim() == "right:0",
    );
    c.check("drag", &["drag", "#src", "#dst"], |o| o.contains("dragged"));
    c.check(
        "drag released after 12 ordered, trusted moves",
        &["--json", "eval", "dragReport()"],
        |o| serde_json::from_str::<serde_json::Value>(o).ok() == Some(serde_json::json!(["dropped", 0, 12, true])),
    );
    c.check("prepare a native HTML drag and drop", &["eval", r#"(() => {
        const source = document.getElementById('src');
        const target = document.getElementById('dst');
        source.draggable = true;
        source.addEventListener('dragstart', event => event.dataTransfer.setData('text/plain', 'native drop'));
        target.addEventListener('dragover', event => event.preventDefault());
        target.addEventListener('drop', event => {
            event.preventDefault();
            target.textContent = event.dataTransfer.getData('text/plain');
        });
    })()"#], |_| true);
    c.check("drag a native HTML element", &["drag", "#src", "#dst"], |o| o.contains("dragged"));
    c.check("native drag delivered its data", &["eval", "document.getElementById('dst').textContent"], |o| o.trim() == "native drop");
    c.check("click --at coordinates", &["eval", "(() => { const r = document.getElementById('go').getBoundingClientRect(); document.getElementById('out').textContent = 'reset'; return Math.round(r.x + r.width / 2) + ',' + Math.round(r.y + r.height / 2); })()"], |_| true);
    let (_, at, _) = c.h(&["eval", "(() => { const r = document.getElementById('go').getBoundingClientRect(); return Math.round(r.x + r.width / 2) + ',' + Math.round(r.y + r.height / 2); })()"]);
    c.check("click at X,Y", &["click", "--at", at.trim()], |o| o.contains("clicked"));
    c.check("click at X,Y worked", &["eval", "document.getElementById('out').textContent"], |o| o.trim() == "clicked");
    let up = work.join("upload-me.txt");
    std::fs::write(&up, "raven feathers").unwrap();
    let up_s = up.display().to_string();
    c.check("upload a file", &["upload", "#files", &up_s], |o| o.contains("attached 1 file"));
    c.check("upload reached the page", &["eval", "document.getElementById('picked').textContent"], |o| o.trim() == "upload-me.txt:14");
    c.check("diff baseline", &["diff"], |o| o.contains("first read"));
    c.check("start a late element", &["click", "#later-btn"], |_| true);
    c.check("wait-for selector", &["wait-for", "#later", "--timeout", "5000"], |o| o.contains("is there"));
    c.check("wait-for text", &["wait-for", "--text", "Arrived late"], |o| o.contains("is there"));
    c.check("diff shows the new element", &["diff"], |o| o.contains("+ ") && o.contains("Arrived late"));
    c.check("diff with no change", &["diff"], |o| o.trim() == "no changes");
    let (ok, _, err) = c.h(&["wait-for", "#never", "--timeout", "600"]);
    if !ok && err.contains("timed out") {
        eprintln!("PASS wait-for times out clearly");
    } else {
        eprintln!("FAIL wait-for timeout: {err}");
        c.failures.push("wait-for timeout".into());
    }
    let style = c.check("style add", &["style", "add", "#out { color: rgb(255, 0, 0) !important }"], |o| o.contains("added style s"));
    let style_id = style.split_whitespace().nth(2).unwrap_or("s1").to_string();
    c.check("style applied", &["eval", "getComputedStyle(document.getElementById('out')).color"], |o| o.trim() == "rgb(255, 0, 0)");
    c.check("style remove", &["style", "remove", &style_id], |o| o.contains("removed"));
    c.check("style gone", &["eval", "getComputedStyle(document.getElementById('out')).color"], |o| o.trim() != "rgb(255, 0, 0)");
    c.check("headers add", &["headers", "add", "X-Hrafn-Test", "raven"], |o| o.contains("X-Hrafn-Test"));
    c.check("header is sent", &["eval", "fetch('/api/echo').then(r => r.json()).then(j => j.header)"], |o| o.trim() == "raven");
    let (ok, _, error) = c.h(&["headers", "add", "X-Hrafn-Test", "invalid\r\nvalue"]);
    if !ok && error.contains("Network.setExtraHTTPHeaders") {
        eprintln!("PASS the browser rejected an invalid header update");
    } else {
        eprintln!("FAIL expected the browser to reject an invalid header update: {error}");
        c.failures.push("browser rejects an invalid header update".into());
    }
    c.check("the previous header stays listed after rejection", &["headers"], |o| o.trim() == "X-Hrafn-Test: raven");
    c.check("the previous header is still sent after rejection", &["eval", "fetch('/api/echo').then(r => r.json()).then(j => j.header)"], |o| o.trim() == "raven");
    c.check("detach with a configured header", &["detach"], |o| o.contains("stopped debugging"));
    c.check("reattach restores the configured header", &["eval", "fetch('/api/echo').then(r => r.json()).then(j => j.header)"], |o| o.trim() == "raven");
    c.check("headers clear", &["headers", "clear"], |_| true);
    c.check("header no longer sent", &["eval", "fetch('/api/echo').then(r => r.json()).then(j => j.header)"], |o| o.trim().is_empty());
    c.check("override add", &["override", "add", "*/api/data", "--status", "201", "--body", r#"{"n":7}"#], |o| o.contains("fake response"));
    c.check("override answers", &["eval", "fetch('/api/data').then(async r => r.status + ' ' + await r.text())"], |o| o.trim() == r#"201 {"n":7}"#);
    c.check("override leaves other URLs alone", &["eval", "fetch('/api/echo').then(r => r.status)"], |o| o.trim() == "200");
    c.check("override list", &["override"], |o| o.contains("*/api/data") && o.contains("201"));
    c.check("detach with a configured override", &["detach"], |o| o.contains("stopped debugging"));
    c.check("reattach restores the configured override", &["eval", "fetch('/api/data').then(r => r.status)"], |o| o.trim() == "201");
    c.check("open a second tab for HTTP isolation", &["tab", "new", &format!("{site}/two")], |o| o.contains("Page two"));
    c.check("the override stays on its original tab", &["eval", "fetch('/api/data').then(r => r.status)"], |o| o.trim() == "200");
    c.check("close the HTTP isolation tab", &["tab", "close"], |o| o.contains("closed tab"));
    c.check("return to the original HTTP test tab", &["tab", "switch", &main_tab], |o| o.contains("Hrafn test page") || o.contains("submitted:ravens"));
    c.check("add an overlapping override", &["override", "add", "*/api/*", "--status", "202", "--body", "wide"], |o| o.contains("fake response"));
    c.check("the earlier override wins for an overlapping URL", &["eval", "fetch('/api/data').then(r => r.status)"], |o| o.trim() == "201");
    c.check("replace the specific override", &["override", "add", "*/api/data", "--status", "203", "--body", "specific"], |o| o.contains("fake response"));
    c.check("the replacement is listed after the broader rule", &["override", "list"], |o| {
        let mut rules = o.lines();
        rules.next().is_some_and(|line| line.starts_with("*/api/* ") && line.contains("202"))
            && rules.next().is_some_and(|line| line.starts_with("*/api/data ") && line.contains("203"))
            && rules.next().is_none()
    });
    c.check("the broader override now wins the overlap", &["eval", "fetch('/api/data').then(r => r.status)"], |o| o.trim() == "202");
    c.check("override clear", &["override", "clear"], |_| true);
    c.check("real response again", &["eval", "fetch('/api/data').then(r => r.text())"], |o| o.trim() == r#"{"n":42}"#);
    let net = c.check("net log has ids", &["net", "log", "--filter", "/api/data", "--limit", "1"], |o| o.contains("/api/data"));
    let req_id = net.split_whitespace().next().unwrap_or("").to_string();
    c.check("net body", &["net", "body", &req_id], |o| o.contains(r#""n":42"#));
    c.check("open an event stream", &["eval", "window.__es = new EventSource('/events'); 'ok'"], |_| true);
    c.check("wait for stream", &["wait", "1500"], |_| true);
    c.check("sse log", &["sse"], |o| o.contains("[tick] one") && o.contains("[message] two"));
    c.check("close the stream", &["eval", "window.__es.close(); 'closed'"], |_| true);
    c.check("receive the first event from a held-open stream", &["eval", "new Promise(resolve => { window.__es = new EventSource('/held-events'); window.__es.onmessage = e => resolve(e.data); })"], |o| o.trim() == "ready");
    c.check("page settles while the event stream is still open", &["wait-stable", "--timeout", "1500"], |o| o.contains("stable"));
    c.check("close the held-open stream", &["eval", "window.__es.close(); window.__es.readyState"], |o| o.trim() == "2");
    c.check("start receiving an ordinary response", &["eval", "fetch('/held-response').then(r => r.status)"], |o| o.trim() == "200");
    let (settled, _, err) = c.h(&["wait-stable", "--ms", "0", "--timeout", "300"]);
    if settled || !err.contains("page did not settle") {
        c.failures.push(format!("ordinary unfinished response blocks settlement: {err}"));
    }
    c.check("detach while the ordinary response is pending", &["detach"], |o| o.contains("stopped debugging"));
    c.check("a new debugger session settles", &["wait-stable", "--timeout", "1500"], |o| o.contains("stable"));
    c.check("detach preserves captured requests", &["net", "log", "--filter", "/held-response"], |o| o.contains("/held-response"));

    let shot = work.join("shot.png");
    let shot_s = shot.display().to_string();
    c.check("screenshot", &["screenshot", &shot_s], |_| true);
    let png = std::fs::read(&shot).unwrap_or_default();
    if png.starts_with(b"\x89PNG") && png.len() > 1000 {
        eprintln!("PASS screenshot is a PNG ({} bytes)", png.len());
    } else {
        eprintln!("FAIL screenshot file is not a PNG");
        c.failures.push("screenshot png".into());
    }
    let full = work.join("full.png");
    let full_s = full.display().to_string();
    c.check("full-page screenshot", &["screenshot", &full_s, "--full"], |_| true);
    let full_len = std::fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
    if full_len > png.len() as u64 {
        eprintln!("PASS full-page screenshot is larger");
    } else {
        eprintln!("FAIL full-page screenshot is not larger than the viewport one");
        c.failures.push("full screenshot".into());
    }
    // ---- OCR (pure-Rust engine; models are downloaded once if missing)
    c.check("scroll to top for OCR", &["scroll", "top"], |_| true);
    c.check("ocr page", &["ocr"], |o| o.contains("Hrafn test") && o.contains("Press me"));
    c.check("ocr --find", &["ocr", "--find", "Press me"], |o| o.split_whitespace().next().is_some_and(|xy| xy.contains(',')));
    c.check("reset output", &["eval", "document.getElementById('out').textContent = 'waiting'"], |_| true);
    c.check("ocr --click", &["ocr", "--click", "Press me"], |o| o.contains("clicked \"Press me\""));
    c.check("ocr --click hit the button", &["eval", "document.getElementById('out').textContent"], |o| o.trim() == "clicked");
    c.check("ocr one element", &["ocr", "--target", "h1"], |o| o.trim() == "Hrafn test");
    c.check("scroll down for OCR", &["scroll", "bottom"], |_| true);
    c.check("ocr element after scrolling", &["ocr", "--target", "#bottom"], |o| o.trim() == "Bottom of page");
    c.check("ocr image file", &["ocr", &shot_s], |o| o.contains("Hrafn test"));
    let (ok, _, err) = c.h(&["ocr", "--find", "no such words here"]);
    if !ok && err.contains("is not visible") {
        eprintln!("PASS ocr --find reports missing text");
    } else {
        eprintln!("FAIL ocr --find missing text: {err}");
        c.failures.push("ocr find missing".into());
    }

    c.check("navigate", &["navigate", &format!("{site}/two")], |o| o.contains("Page two"));
    let (ok, _, err) = c.h(&["click", &button_ref]);
    if !ok && err.contains("unknown ref") {
        eprintln!("PASS refs reset after navigation");
    } else {
        eprintln!("FAIL refs should reset after navigation: {err}");
        c.failures.push("refs reset".into());
    }
    // The title was changed by the form test, so check the address.
    c.check("back", &["back"], |o| o.contains(&format!("\"url\": \"{site}/\"")));
    c.check("eval prints compact JSON with structured values from promises", &[
        "--json", "eval", r#"Promise.resolve({z:[null,true],a:'Rocket 🚀\nnext',number:9007199254740991})"#,
    ], |o| {
        o.lines().count() == 1
            && serde_json::from_str::<serde_json::Value>(o).ok() == Some(serde_json::json!({
                "a": "Rocket 🚀\nnext", "number": 9007199254740991_u64, "z": [null, true],
            }))
    });
    c.check("eval preserves UTF-8 output for a lone surrogate", &[
        "--json", "eval", "[String.fromCharCode(0xd800)]",
    ], |o| serde_json::from_str::<serde_json::Value>(o).ok() == Some(serde_json::json!(["�"])));
    let (ok, out, err) = c.h(&["--json", "eval", "throw new Error('boom')"]);
    if !ok && out.is_empty() && err.contains("boom") {
        eprintln!("PASS eval errors fail with the message on stderr");
    } else {
        eprintln!("FAIL eval errors");
        c.failures.push("eval error".into());
    }
    let (ok, _, err) = c.h(&["click", "#does-not-exist"]);
    if !ok && err.contains("nothing matches") {
        eprintln!("PASS missing element is a clear error");
    } else {
        eprintln!("FAIL missing element error: {err}");
        c.failures.push("missing element".into());
    }
    c.check("tab new", &["tab", "new", &format!("{site}/two")], |o| o.contains("Page two"));
    c.check("tab close", &["tab", "close"], |o| o.contains("closed tab"));
    background_open(c, site);
    c.check("detach", &["detach"], |o| o.contains("stopped debugging"));

}

fn refs_after_detached_navigation(c: &mut Ctx<'_>, site: &str) {
    let old_url = format!("{site}/?before-detach");
    let new_url = format!("{site}/two?after-detach");
    c.check("open a tab for detached navigation", &["open", &old_url], |o| o.contains("Hrafn test page"));
    let tree = c.check("read refs before detaching", &["read", "--tree-only"], |o| o.contains("button \"Press me\""));
    let button_ref = tree.lines()
        .find(|line| line.contains("button \"Press me\""))
        .and_then(|line| line.rsplit_once('['))
        .and_then(|(_, reference)| reference.strip_suffix(']'))
        .unwrap_or_default();
    c.check("schedule a navigation while detached", &[
        "eval", "void setTimeout(() => { location.href = '/two?after-detach'; }, 1500)",
    ], |_| true);
    c.check("detach before the navigation", &["detach"], |o| o.contains("stopped debugging"));
    c.check("the detached tab is still on the original page", &["tabs"], |o| o.contains(&old_url));

    // Listing tabs observes navigation without reattaching the debugger.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (ok, out, _) = c.h(&["tabs"]);
        if ok && out.lines().any(|line| line.contains("Page two") && line.ends_with(&new_url)) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            eprintln!("FAIL the detached tab did not navigate");
            c.failures.push("detached tab navigation".into());
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let (ok, _, err) = c.h(&["html", button_ref]);
    if !ok && err.contains("unknown ref") {
        eprintln!("PASS refs reset after navigating while detached");
    } else {
        eprintln!("FAIL refs should reset after navigating while detached: {err}");
        c.failures.push("refs reset after detached navigation".into());
    }
    c.check("close the detached navigation fixture", &["tab", "close"], |o| o.contains("closed tab"));
}

fn plan_replay(c: &mut Ctx<'_>, site: &str, work: &Path) {
    let url = format!("{site}/");
    let opened = c.check("open the replay fixture", &["open", &url], |o| o.contains("Hrafn test page"));
    let test_tab = serde_json::from_str::<serde_json::Value>(&opened)
        .ok().and_then(|v| v["id"].as_i64()).unwrap_or(0).to_string();
    c.check("record start", &["record", "start"], |o| o.contains("recording tab"));
    c.check("rec: type", &["type", "#q", "ravens"], |_| true);
    c.check("rec: Enter", &["keys", "Enter"], |_| true);
    c.check("rec: select", &["select", "#color", "blue"], |_| true);
    c.check("rec: click", &["click", "#go"], |_| true);
    c.check("record status", &["record", "status"], |o| o.contains("step(s)"));
    let plan = work.join("plan.txt");
    let plan_s = plan.display().to_string();
    c.check("record stop", &["record", "stop", &plan_s], |o| o.contains("saved"));
    let plan_text = std::fs::read_to_string(&plan).unwrap_or_default();
    let steps: Vec<&str> = plan_text.lines().filter(|l| !l.starts_with('#')).collect();
    let want = [
        format!("open {site}/"),
        "type #q ravens".to_string(),
        "keys Enter".to_string(),
        "select #color blue".to_string(),
        "click #go".to_string(),
    ];
    if steps == want.iter().map(String::as_str).collect::<Vec<_>>() {
        eprintln!("PASS recorded plan is exact");
    } else {
        eprintln!("FAIL recorded plan:\n{plan_text}");
        c.failures.push("recorded plan".into());
    }
    let tabs_before_replay = tab_ids(c);
    c.check("replay plan", &["run", &plan_s], |o| o.contains("5 passed, 0 failed"));
    c.check("replay reached the same end state", &["eval", "document.title + ' / ' + document.getElementById('out').textContent + ' / ' + document.getElementById('color').value"], |o| o.trim() == "submitted:ravens / clicked / blue");
    std::fs::write(&plan, format!("open {site}/\ntype #q explicit-tab-target\n")).unwrap();
    c.check("replay can open a tab from an explicit starting tab", &["--tab", &test_tab, "run", &plan_s], |o| o.contains("2 passed, 0 failed"));
    c.check("replay follows its new tab", &["eval", "document.getElementById('q').value"], |o| o.trim() == "explicit-tab-target");
    c.check("replay leaves the starting tab's input alone", &["--tab", &test_tab, "eval", "document.getElementById('q').value"], |o| o.trim() == "ravens");
    std::fs::write(&plan, "open about:blank\nclick \"#does-not-exist\"\nkeys Enter\n").unwrap();
    let (ok, out, _) = c.h(&["run", &plan_s]);
    if !ok && out.contains("FAIL line 2") && out.contains("1 passed, 1 failed") {
        eprintln!("PASS replay stops at the first failing step");
    } else {
        eprintln!("FAIL replay failure handling:\n{out}");
        c.failures.push("replay failure".into());
    }
    for id in tab_ids(c).into_iter().filter(|id| !tabs_before_replay.contains(id)) {
        c.check("close a replay tab", &["tab", "close", &id], |o| o.contains("closed tab"));
    }
    c.check("switch back to the test tab", &["tab", "switch", &test_tab], |o| o.contains("submitted:ravens"));
    std::fs::write(&plan, "eval 'document.body.dataset.note = \"fixture secret\"'\neval 'throw new Error(\"fixture secret\")'\n").unwrap();
    let (ok, out, err) = c.h(&["run", &plan_s, "--quiet"]);
    if !ok && out.trim() == "FAIL line 2\n1 passed, 1 failed" && err.is_empty() {
        eprintln!("PASS quiet replay keeps plan details out of its output");
    } else {
        eprintln!("FAIL quiet replay: {out}{err}");
        c.failures.push("quiet replay".into());
    }
    c.check("single-quoted replay sets the intended value", &["eval", "document.body.dataset.note"], |o| o.trim() == "fixture secret");
    std::fs::write(&plan, concat!(
        "eval 'Promise.resolve().then(() => (window.quietStep = \"1\", {text: \"unused\"}))'\n",
        "eval 'Promise.reject(new Error(\"fixture rejection\"))'\n",
        "eval '(() => { const value = {}; value.self = value; return value; })()'\n",
        "eval 'window.quietStep += \"4\"'\n",
    )).unwrap();
    let (ok, out, err) = c.h(&["run", &plan_s, "--quiet", "--keep-going"]);
    if !ok && out.trim() == "FAIL line 2\nFAIL line 3\n2 passed, 2 failed" && err.is_empty() {
        eprintln!("PASS quiet replay preserves rejected promises and cyclic reply errors");
    } else {
        eprintln!("FAIL quiet replay evaluation errors: {out}{err}");
        c.failures.push("quiet replay evaluation errors".into());
    }
    c.check("quiet replay awaits its promise and keeps going in order", &["eval", "window.quietStep"], |o| o.trim() == "14");
    std::fs::write(&plan, "eval 'String.fromCharCode(72, 105)'\n").unwrap();
    c.check("verbose replay still prints the eval result", &["run", &plan_s], |o| o.contains("(Hi)\n1 passed, 0 failed"));
    std::fs::write(&plan, "eval \"fixture secret\n").unwrap();
    let (ok, out, err) = c.h(&["run", &plan_s, "--quiet"]);
    if !ok && out.trim() == "FAIL line 1\n0 passed, 1 failed" && err.is_empty() {
        eprintln!("PASS quiet replay keeps parse diagnostics out of its output");
    } else {
        eprintln!("FAIL quiet replay parse error: {out}{err}");
        c.failures.push("quiet replay parse error".into());
    }
    c.check("close the replay fixture", &["tab", "close", &test_tab], |o| o.contains("closed tab"));
    let (ok, _, error) = c.h(&["--tab", &test_tab, "eval", "document.title"]);
    if !ok && error.contains(&format!("there is no tab {test_tab}")) {
        eprintln!("PASS eval rejects the closed explicit target");
    } else {
        eprintln!("FAIL eval after closing its target: {error}");
        c.failures.push("eval rejects the closed explicit target".into());
    }
}

fn extension_frame_commands(c: &mut Ctx<'_>, site: &str, work: &Path) {
    let plan = work.join("fallback-plan.txt");
    let plan_s = plan.display().to_string();
    c.check("open a form with another extension frame", &["tab", "new", &format!("{site}/extension-frame")], |o| o.contains("Hrafn test page"));
    c.check("wait for extension frame", &["wait-for", "--text", "Extension frame loaded", "--timeout", "2000"], |o| o.contains("is there"));
    c.check("read the top-level page with an extension frame", &["read", "--text-only"], |o| {
        o.contains("Extension frame loaded") && !o.contains("Private fixture frame content")
    });
    c.check("type in the top-level form with an extension frame", &["type", "#q", "fixture input"], |o| o.contains("typed 13 characters"));
    c.check("the top-level form receives the input event", &["read", "#out", "--text-only"], |o| o.trim() == "field received 13 characters");
    c.check("type in a numeric field with a blocked debugger", &["type", "#fixture-number", "17"], |o| o.contains("typed 2 characters"));
    c.check("the numeric field receives the input event", &["read", "#out", "--text-only"], |o| o.trim() == "numeric value 17");
    let (ok, _, err) = c.h(&["focus", "#out"]);
    if !ok && err.contains("element did not receive focus") {
        eprintln!("PASS fallback focus checks whether the target gained focus");
    } else {
        eprintln!("FAIL fallback focus on an unfocusable element: {err}");
        c.failures.push("fallback focus on an unfocusable element".into());
    }
    let (ok, _, err) = c.h(&["wait-for", "#q", "--gone", "--timeout", "200"]);
    if !ok && err.contains("timed out waiting for `#q` to go away") {
        eprintln!("PASS wait-for --gone still detects the form field");
    } else {
        eprintln!("FAIL wait-for --gone with a blocked debugger: {err}");
        c.failures.push("wait-for --gone with a blocked debugger".into());
    }
    let (ok, _, err) = c.h(&["eval", "document.title"]);
    if !ok && err.contains("Cannot access a chrome-extension:// URL of different extension") {
        eprintln!("PASS arbitrary evaluation still needs the debugger");
    } else {
        eprintln!("FAIL arbitrary evaluation with a blocked debugger: {err}");
        c.failures.push("eval with a blocked debugger".into());
    }
    c.check("click the top-level button with an extension frame", &["click", "#go"], |o| o.contains("clicked #go"));
    c.check("read the result of the top-level click", &["read", "--text-only"], |o| o.contains("clicked"));
    std::fs::write(&plan, "type #q 'show late action'\nclick #late-action\n").unwrap();
    c.check("replay waits for a dependent fallback action", &["run", &plan_s, "--quiet"], |o| o.trim() == "2 passed, 0 failed");
    c.check("the dependent fallback action ran", &["read", "#out", "--text-only"], |o| o.trim() == "Late action clicked");
    c.check("start the delayed address change", &["click", "#change-address"], |o| o.contains("clicked #change-address"));
    c.check("wait through the address change with a blocked debugger", &["wait-for", "--text", "Address change complete", "--timeout", "2500"], |o| o.contains("is there"));
    c.check("close the extension frame test page", &["tab", "close"], |o| o.contains("closed tab"));
    c.check("open the dynamic extension frame test page", &["tab", "new", &format!("{site}/extension-frame?dynamic")], |o| o.contains("Hrafn test page"));
    c.check("attach before the frame appears", &["tree"], |o| o.contains("Show extension frame"));
    c.check("show the frame on an attached tab", &["click", "#show-extension-frame"], |o| o.contains("clicked #show-extension-frame"));
    c.check("wait for the dynamically inserted frame to load", &["wait-for", "--text", "Extension frame loaded", "--timeout", "5000"], |o| o.contains("is there"));
    c.check("read after the debugger loses access", &["read", "--text-only"], |o| o.contains("Extension frame loaded"));
    c.check("the dynamic frame click was delivered exactly once", &["read", "#out", "--text-only"], |o| o.trim() == "Frame click count: 1");
    c.check("close the dynamic extension frame test page", &["tab", "close"], |o| o.contains("closed tab"));

}

// Site adapters use local mock-ups of the supported page structures.
fn site_adapters(c: &mut Ctx<'_>, site: &str, work: &Path) {
    c.check("open mock ChatGPT", &["open", &format!("{site}/chatgpt")], |o| o.contains("ChatGPT"));
    c.check("chatgpt status", &["chatgpt", "status"], |o| o.contains("signed in: yes") && o.contains("model: Test-4"));
    c.check("chatgpt send", &["chatgpt", "send", "Hello", "raven"], |o| o.trim() == "You said: Hello raven. Ravens fly at dawn.");
    c.check("chatgpt send --stream", &["chatgpt", "send", "--stream", "Second", "question"], |o| o.trim() == "You said: Second question. Ravens fly at dawn.");
    c.check("chatgpt read", &["chatgpt", "read"], |o| o.trim() == "You said: Second question. Ravens fly at dawn.");
    c.check("chatgpt read --all", &["chatgpt", "read", "--all"], |o| o.matches("--- user").count() == 2 && o.matches("--- assistant").count() == 2);
    c.check("chatgpt conversations", &["chatgpt", "conversations"], |o| o.contains("conv-one  First chat") && o.contains("conv-two  Second chat"));
    c.check("chatgpt model switch", &["chatgpt", "model", "pro"], |o| o.contains("model: Test-5 pro"));
    let (ok, _, err) = c.h(&["chatgpt", "model", "turbo-ultra"]);
    if !ok && err.contains("Test-5 mini") {
        eprintln!("PASS chatgpt model lists choices when there is no match");
    } else {
        eprintln!("FAIL chatgpt model no-match: {err}");
        c.failures.push("chatgpt model no match".into());
    }
    c.check("chatgpt switch", &["chatgpt", "switch", "conv-two"], |o| o.contains("conv-two"));
    c.check("chatgpt switch landed", &["eval", "location.pathname"], |o| o.trim() == "/c/conv-two");
    c.check("open a chat with a delayed send control", &["open", &format!("{site}/chatgpt?send-button-slow")], |o| o.contains("ChatGPT"));
    c.check("chatgpt sends when the control becomes enabled", &["chatgpt", "send", "--timeout", "5", "Delayed control"], |o| o.trim() == "You said: Delayed control. Ravens fly at dawn.");
    c.check("the delayed control submitted exactly once", &["eval", "document.querySelectorAll('#thread > div').length"], |o| o.trim() == "2");

    c.check("linkedin job", &["linkedin", "job", &format!("{site}/li/job")], |o| {
        o.contains("title: Warehouse Lead") && o.contains("company: Example Freight") && o.contains("Springfield, WA") && o.contains("Lead a small warehouse team")
    });
    c.check("linkedin job --json", &["--json", "linkedin", "job"], |o| o.contains("\"title\": \"Warehouse Lead\""));
    c.check("linkedin job (2026 scrambled markup)", &["--json", "linkedin", "job", &format!("{site}/li/job2026")], |o| {
        let j: serde_json::Value = serde_json::from_str(o).unwrap_or_default();
        j["title"] == "Parcel Courier"
            && j["company"] == "Example Parcel Co"
            && j["location"] == "Springfield, WA"
            && j["summary"] == "Springfield, WA · 2 weeks ago · 19 people clicked apply"
            && j["details"] == serde_json::json!(["Full-time", "Pay: $25.42/hr-$35.96/hr"])
            && j["description"].as_str().is_some_and(|d| d.starts_with("Deliver parcels on a set route.") && !d.contains("Example Parcel Co moves"))
    });
    c.check("linkedin event", &["linkedin", "event", &format!("{site}/li/event")], |o| {
        o.contains("title: Raven Meetup") && o.contains("organizer: Example Birders") && o.contains("attendees: 12 attendees") && o.contains("2026-12-01")
    });
    c.check("linkedin attendees --max", &["linkedin", "attendees", &format!("{site}/li/event"), "--max", "10"], |o| {
        o.contains("(10 people)") && o.contains("Person 0 — Bird watcher 0  https://www.linkedin.com/in/person-0")
    });
    c.check("linkedin attendees (loads more by scrolling)", &["linkedin", "attendees", &format!("{site}/li/event")], |o| o.contains("(12 people)") && o.contains("Person 11"));
    c.check("linkedin post", &["linkedin", "post", &format!("{site}/li/post")], |o| {
        o.contains("author: Example Person") && o.contains("Ravens can count to seven") && o.contains("reactions: 42")
    });

    c.check("open mock Google Doc", &["navigate", &format!("{site}/document/d/TESTDOC/edit")], |o| o.contains("Test Doc"));
    c.check("gdocs info", &["gdocs", "info"], |o| o.contains("document: Test Doc") && o.contains("id: TESTDOC"));
    c.check("gdocs text", &["gdocs", "text"], |o| o.starts_with("Hello from the test doc\nSecond line"));
    let pdf = work.join("doc.pdf");
    let pdf_s = pdf.display().to_string();
    c.check("gdocs export pdf", &["gdocs", "export", "pdf", &pdf_s], |o| o.contains("bytes"));
    if std::fs::read(&pdf).unwrap_or_default().starts_with(b"%PDF") {
        eprintln!("PASS exported file is the PDF");
    } else {
        eprintln!("FAIL exported PDF content");
        c.failures.push("gdocs pdf".into());
    }
    let (ok, _, err) = c.h(&["gdocs", "export", "exe", &pdf_s]);
    if !ok && err.contains("docx") {
        eprintln!("PASS gdocs export lists formats for a bad one");
    } else {
        eprintln!("FAIL gdocs bad format: {err}");
        c.failures.push("gdocs bad format".into());
    }
    c.check("gdocs insert --end", &["gdocs", "insert", " Added by hrafn.", "--end"], |o| o.contains("inserted"));
    c.check("insert landed at the end", &["eval", "document.querySelector('.kix-appview-editor').textContent"], |o| o.trim() == "Existing text. Added by hrafn.");
    c.check("open mock Sheet", &["navigate", &format!("{site}/spreadsheets/d/TESTSHEET/edit#gid=5")], |_| true);
    c.check("gdocs text (sheet as CSV)", &["gdocs", "text"], |o| o.trim() == "a,b\n1,2");
    c.check("open mock Slides", &["navigate", &format!("{site}/presentation/d/TESTDECK/edit")], |_| true);
    c.check("gdocs slides", &["gdocs", "slides"], |o| o.contains("1  Opening slide") && o.contains("2  Second slide"));
    c.check("gdocs notes", &["gdocs", "notes"], |o| o.trim() == "Notes for slide 1");
    c.check("gdocs slide 2", &["gdocs", "slide", "2"], |o| o.contains("on slide 2"));
    c.check("gdocs notes follow the slide", &["gdocs", "notes"], |o| o.trim() == "Notes for slide 2");
    c.check("gdocs text (slides)", &["gdocs", "text"], |o| o.contains("Opening slide") && o.contains("Second slide"));
    c.check("leave the Google pages", &["navigate", &format!("{site}/two")], |_| true);
    let (_, tabs_before, _) = c.h(&["tabs"]);
    let (ok, _, err) = c.h(&["gdocs", "info"]);
    let (_, tabs_after, _) = c.h(&["tabs"]);
    if !ok && err.contains("no docs.google.com page is open") && tabs_before.lines().count() == tabs_after.lines().count() {
        eprintln!("PASS gdocs without a Google file says so and opens nothing");
    } else {
        eprintln!("FAIL gdocs without a file: {err}");
        c.failures.push("gdocs no page".into());
    }
    let (_, tabs_before, _) = c.h(&["tabs"]);
    let (ok, _, err) = c.h(&["linkedin", "job"]);
    let (_, tabs_after, _) = c.h(&["tabs"]);
    if !ok && err.contains("no linkedin.com page is open") && tabs_before.lines().count() == tabs_after.lines().count() {
        eprintln!("PASS linkedin without a LinkedIn page says so and opens nothing");
    } else {
        eprintln!("FAIL linkedin without a page: {err}");
        c.failures.push("linkedin no page".into());
    }

}

/// Tab ids from `hrafn tabs` (lines look like "* 1234567  Title  URL").
/// The browser's active tab id, from `--json tabs`.
fn active_tab(c: &Ctx<'_>) -> Option<i64> {
    let (_, out, _) = c.h(&["--json", "tabs"]);
    let tabs: serde_json::Value = serde_json::from_str(&out).ok()?;
    tabs.as_array()?.iter().find(|t| t["active"] == true)?["id"].as_i64()
}

/// `open --background` loads the page and makes it Hrafn's current tab, while the
/// browser's active tab stays the one the user was looking at.
fn background_open(c: &mut Ctx<'_>, site: &str) {
    let before = active_tab(c);
    c.check("open --background", &["open", "--background", &format!("{site}/two")], |o| o.contains("Page two"));
    let after = active_tab(c);
    if before.is_some() && before == after {
        eprintln!("PASS open --background leaves the active tab alone");
    } else {
        eprintln!("FAIL open --background changed the active tab: {before:?} -> {after:?}");
        c.failures.push("open --background".into());
    }
    c.check("the background tab is Hrafn's current tab", &["tabs"], |o| o.lines().any(|l| l.starts_with('*') && l.contains("/two")));
    c.check("a background tab still reads", &["text"], |o| o.contains("Page two"));
    let first = current_tab(c);
    c.check("tab new --background", &["tab", "new", "--background", &format!("{site}/two")], |o| o.contains("Page two"));
    if active_tab(c) == before {
        eprintln!("PASS tab new --background leaves the active tab alone");
    } else {
        eprintln!("FAIL tab new --background changed the active tab");
        c.failures.push("tab new --background".into());
    }
    // Close by id: once the current tab is gone, a bare `tab close` would fall back to the active tab.
    for id in [current_tab(c), first].into_iter().flatten() {
        c.check("close a background tab", &["tab", "close", &id.to_string()], |o| o.contains("closed tab"));
    }
}

/// Hrafn's current tab id, from `--json tabs`.
fn current_tab(c: &Ctx<'_>) -> Option<i64> {
    let (_, out, _) = c.h(&["--json", "tabs"]);
    let tabs: serde_json::Value = serde_json::from_str(&out).ok()?;
    tabs.as_array()?.iter().find(|t| t["current"] == true)?["id"].as_i64()
}

fn tab_ids(c: &Ctx<'_>) -> Vec<String> {
    let (_, out, _) = c.h(&["tabs"]);
    out.lines()
        .filter_map(|l| l.trim_start_matches('*').split_whitespace().next().map(String::from))
        .filter(|w| w.chars().all(|ch| ch.is_ascii_digit()))
        .collect()
}
