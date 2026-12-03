import os
import re
from pathlib import Path

actions = (
    "Replay an eval with a large unused reply",
    "Copy a large browser reply",
    "Replay 100 browser commands",
    "Hover over a different element",
    "Move to a button and click",
    "Replay 20 alternating clicks",
    "Drag across the local page",
    "Drag with one move",
    "Instant scroll to bottom",
    "Scroll a page with the wheel",
    "Navigate to a local page",
    "Reload the same URL",
    "Replay with a pending response",
    "Replay one click on a quiet page",
    "Click a local button",
    "Read a small accessibility subtree",
    "Read the full accessibility tree",
    "Stream a fixture chat answer",
    "First streamed chat text",
)

def read_timings(variant):
    data = Path(f"{variant}-benchmark.log").read_bytes()
    encoding = "utf-16" if data.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig"
    log = data.decode(encoding, errors="replace")
    timings = dict(re.findall(r"^(.+?)[ \t]+(\d+\.\d+) ms \(", log, re.MULTILINE))
    missing = set(actions) - timings.keys()
    if missing:
        raise ValueError(f"{variant}: missing {sorted(missing)}; available: {list(timings)}")
    return timings

baseline = read_timings("baseline")
candidate = read_timings("candidate")
rows = ["| Workload | Baseline median | Candidate median | Change |", "| --- | ---: | ---: | ---: |"]
for action in actions:
    before, after = float(baseline[action]), float(candidate[action])
    delta = 100 * (after - before) / before
    print(f"::notice title={action}::{before:.1f} ms to {after:.1f} ms ({delta:+.1f}%)")
    rows.append(f"| {action} | {before:.1f} ms | {after:.1f} ms | {delta:+.1f}% |")

with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary:
    summary.write("## Release-package timings\n\n")
    summary.write("Both packages used the same runner, Chrome version, and 12 verified samples per workload.\n\n")
    summary.write("\n".join(rows) + "\n")
