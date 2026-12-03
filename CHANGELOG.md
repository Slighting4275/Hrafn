# Changelog

This log covers Hrafn's `main` branch. Dates for [GitHub releases][releases] are
in UTC. In the benchmark tables, arrows show the median CLI round trip from
the preceding build to the candidate. Each comparison used 12 verified
samples per package on the same native runner for each platform.

[Published builds](#published-builds) · [Early source history](#before-the-first-published-update)

## Published builds

### [Build 16][build-16] · 2026-12-03

- Short unscoped Chromium reads with `--max-chars 256` or less try a shallow
  accessibility snapshot. The CLI gets the same outline and refs when the
  snapshot covers the requested prefix. If needed nodes are missing, Hrafn
  reads the full tree and remembers that for the same or larger limits on
  the current document.

| Workload | Linux median | Windows median |
| --- | ---: | ---: |
| Preview of a 400-section page with `--max-chars 160` | 136.4 → 82.2 ms | 182.8 → 107.1 ms |
| Full tree on the same page | 144.8 → 154.3 ms | 182.0 → 189.3 ms |

Both platforms passed 239 browser regression checks. The release workflow
passed the Windows scheduled-updater test.
[Native benchmark][bench-16] · [Release checks][checks-16]

### [Build 15][build-15] · 2026-12-03

- Quiet replays discard successful `eval` results before sending them to the
  native host. The browser still awaits promises and reports evaluation errors,
  including cyclic results. Verbose replays still show eval results.

| Replay of one eval with an unused 12,000-row result | Linux median | Windows median |
| --- | ---: | ---: |
| Build 14 first | 181.6 → 150.4 ms | 167.9 → 135.9 ms |
| Candidate first | 184.2 → 173.3 ms | 150.2 → 123.8 ms |

The separate Linux benchmark that prints a large JSON reply took 1.7% less
time in the first comparison and 17.4% more in the repeat.

Both platforms passed 238 browser regression checks in both comparisons. The
release workflow passed the Windows scheduled-updater test.
[Native benchmark][bench-15] · [Reversed order][bench-15-reverse] · [Release checks][checks-15]

### [Build 14][build-14] · 2026-12-03

- Commands such as `hrafn --json eval` and `hrafn --json tabs` write compact
  JSON directly from the native host's reply. The CLI skips rebuilding and
  indenting the result. JSON values, nested results, and Unicode are preserved.
- The 12,000-row JSON payload shrank from 1,563,566 to 975,565 bytes.

| Workload | Linux median | Windows median |
| --- | ---: | ---: |
| Copy a 12,000-row browser reply | 245.9 → 204.7 ms | 217.3 → 185.2 ms |

Both platforms passed 235 browser regression checks. The release workflow
passed the Windows scheduled-updater test.
[Native benchmark][bench-14] · [Release checks][checks-14]

### [Build 13][build-13] · 2026-12-03

- Chromium reuses the ready debugger target for repeated `eval` calls.
  Commands still look up untracked or detached tabs. Closing or replacing a
  tab clears its cached target. A browser test verifies that an explicit eval
  against a closed tab fails instead of running elsewhere.

| Replay 100 evals | Linux median | Windows median |
| --- | ---: | ---: |
| Candidate first | 100.1 → 87.4 ms | 87.1 → 68.9 ms |
| Build 12 first | 113.8 → 81.4 ms | 129.6 → 100.7 ms |

The Linux large-reply median took 28.5 ms longer in the first comparison and
2.0 ms longer in the repeat.

Both platforms passed 235 browser regression checks in both comparisons. The
release workflow passed the Windows scheduled-updater test.
[Native benchmark][bench-13] · [Reversed order][bench-13-reverse] · [Release checks][checks-13]

### [Build 12][build-12] · 2026-12-03

- Chromium uses unbuffered input for hovers and the move before a click. The
  benchmarks verify trusted pointer events and count each replayed click once,
  in order, on its intended target.

| Replay 20 alternating clicks | Linux median | Windows median |
| --- | ---: | ---: |
| Build 11 first | 334.3 → 165.2 ms | 328.0 → 188.2 ms |
| Candidate first | 333.8 → 192.5 ms | 352.4 → 270.2 ms |

Linux hover took 40–57% less time across the two runs. Windows hover and
click-after-move timings varied between runs. The Linux 100-eval replay took
about 12% longer, and the 12-step drag took 6–16% longer.

Both platforms passed 234 browser regression checks in both comparisons. The
release workflow passed the Windows scheduled-updater test.
[Native benchmark][bench-12] · [Reversed order][bench-12-reverse] · [Release checks][checks-12]

### [Build 11][build-11] · 2026-12-03

- Chromium uses unbuffered input during `drag` and restores normal buffering
  afterward. Drag moves stay trusted and ordered, including native HTML
  drag-and-drop and its data transfer.

| Workload | Linux median | Windows median |
| --- | ---: | ---: |
| Default 12-move drag | 211.9 → 20.9 ms | 231.2 → 26.7 ms |
| One-move drag | 29.2 → 13.3 ms | 48.6 → 21.1 ms |

Both platforms passed 234 browser regression checks. The release workflow
passed the Windows scheduled-updater test.
[Native benchmark][bench-11] · [Release checks][checks-11]

### [Build 10][build-10] · 2026-12-03

- Chromium forwards structured `eval` results directly through the native
  messaging port, removing a JSON parse and rebuild through WebAssembly.

| Workload | Linux median | Windows median |
| --- | ---: | ---: |
| Copy a 12,000-row browser reply | 247.0 → 222.6 ms | 263.0 → 236.5 ms |

Both platforms passed 231 browser regression checks, including nested values,
promise results, and Unicode edge cases. The release workflow passed the
Windows scheduled-updater test.
[Native benchmark][bench-10] · [Release checks][checks-10]

### [Build 9][build-9] · 2026-12-03

- `wait-stable` rechecks the page as soon as the last pending request finishes
  or the browser reports a completed document load. It still observes the
  configured quiet period and timeout.
- Added a replay benchmark that verifies the full HTTP response arrives before
  the plan continues.

| Workload | Linux median | Windows median |
| --- | ---: | ---: |
| Replay with a local response delayed by 45 ms | 108.6 → 52.4 ms | 126.0 → 60.9 ms |

Both platforms passed 229 browser regression checks. The release workflow
passed the Windows scheduled-updater test.
[Native benchmark][bench-9] · [Release checks][checks-9]

### [Build 8][build-8] · 2026-12-03

- ChatGPT sends a prompt as soon as its visible Send control is enabled. It
  waits for a slow control, retains the Enter fallback for layouts without a
  Send button, and reports a disabled control without retrying the submission.
- Accessibility reads copy only the Chrome DevTools fields the renderer uses.
  The extension also skips decoding unused debugger events and reuses
  structured evaluation results without deep-copying them.
- Browser regressions verify that a delayed Send control submits exactly once
  and that scoped accessibility reads retain names, values, and element refs.

Both packages used the same Chrome version. Chat timings use a local fixture.

| Workload | Linux median | Windows median |
| --- | ---: | ---: |
| First streamed chat text | 418 → 172 ms | 427 → 186 ms |
| Complete streamed chat answer | 2,130 → 1,883 ms | 2,142 → 1,900 ms |
| Full accessibility tree | 200 → 194 ms | 193 → 186 ms |
| Large browser reply | 214 → 208 ms | 196 → 187 ms |

Both platforms passed 229 browser regression checks.
[Linux benchmark][bench-linux] · [Windows benchmark][bench-windows]

### [Build 7][build-7] · 2026-12-03

- Large browser results cross the WebAssembly bridge in bulk. The native host
  relays validated JSON results directly and compacts multiline results when
  needed for framing.
- Regression tests cover routing replies to concurrent clients, multiline
  framing, and a 12,000-row response containing Unicode and line breaks.

### [Build 6][build-6] · 2026-12-03

- Replay, site commands, and OCR reuse one native connection within a CLI
  invocation. A failed exchange drops the connection without resending the
  current command. Later commands can reconnect.
- The browser benchmark checks that 100 replay commands execute in order and
  exactly once.

### [Build 5][build-5] · 2026-12-03

- Navigation and page waits poll sooner for quick updates and honor short
  timeouts more closely. Opening a web URL waits for the destination to replace
  the initial `about:blank` page. Requests abandoned by a previous navigation
  stop blocking `wait-stable` while remaining in the network log.
- Wheel scrolling returns after the browser reaches its final position, with a
  bounded fallback for canceled input and browsers without `scrollend`.
- Scoped accessibility reads query the requested subtree first, with a
  full-tree fallback. Accessibility diffs use indexed line lookups while
  preserving output order and reference handling.
- ChatGPT streaming polls more frequently at the start. Status and streaming
  read the newest assistant message without extracting the whole transcript.
  `chatgpt read --all` still returns the full transcript.
- Release rebuilds use Thin LTO and parallel code generation. Windows-only
  packaging builds the extension and Win64 binaries without a Linux CLI build.

### [Build 4][build-4] · 2026-12-03

- Manual reinstall rolls back package files and updater records together when
  installation fails.

### [Build 3][build-3] · 2026-12-02

- Manual setup and automatic updates share package layout and rollback logic.
  The updater writes its pending and installed records under the package lock
  so concurrent installs cannot leave the files and records out of sync.
- CLI and replay share command parsing and replay behavior. Page command
  capabilities and click recovery follow the same policy on each path.
- Chromium and Firefox fixtures share browser lifecycle management, with
  isolated profiles and consistent cleanup.

### [Build 2][build-2] · 2026-12-02

- Added Windows x64 support with a per-user ZIP installer, native host
  registration, and user-restricted named pipes. Pipe operations have bounded
  timeouts and verify the server account before sending requests.
- Added Edge, Chromium, Vivaldi, Opera, Firefox, and LibreWolf alongside Brave
  and Chrome. Firefox and LibreWolf use page scripts for supported commands.
- Added `hrafn setup` to guide add-on loading and `open --background` to make a
  new tab Hrafn's target while leaving browser focus where it is.
- Added `hrafn update` for Linux x86-64 and Windows x64. GitHub publishes ZIPs
  and a SHA-256 update manifest after validation. A systemd user timer or a
  per-user Windows Scheduled Task checks for updates every 15 minutes. Failed
  installations can resume from the staged package.
- Windows task registration writes its XML in UTF-16. GitHub checks that the
  real scheduled task installs a staged package under the expected user.
- Added native Linux and Windows browser benchmarks, Firefox-family browser
  fixtures, and GitLab checks for Rust, WebAssembly, and Windows compilation.
  Corrected drag input to approach the source before pressing the button.

Build 2 was the first published update. The build 1 workflow did not publish
a release.

## Before the first published update

### 2026-11-30

- Made tab navigation and debugger reconnection track the current tab,
  document, and native port. Stale replies and reconnect timers can no longer
  affect a replacement connection. Accessibility refs are reset on navigation.
- Preserved request overrides and added headers through debugger reattachment.
  Improved ChatGPT answer tracking so it can distinguish a new answer from the
  previous one and finish after the latest text settles.
- Added repeatable CLI benchmarks against a local site. Isolated headless
  browser runs so overlapping fixtures keep their own profiles and add-on files.

### 2026-11-21 to 2026-11-22

- Added main-page CSS selector controls and text reads for Chromium tabs where
  another extension's frame prevents debugger access. The fallback checks the
  document before acting and waits for the DOM to settle between replay steps.
- Confirmed interrupted clicks through a matching browser event when possible
  and surfaced an uncertain result without retrying the action.
- Improved replay target tracking and preserved accepted quote syntax. Improved
  network waits around redirects, extension resources, and open event streams.
- Tightened site matching, command argument validation, and native-host framing
  and disconnect handling.

### 2026-11-19

- Introduced the Rust CLI and native host, with a Rust/WebAssembly extension for
  Brave and Chrome on Linux. The initial commands covered tabs, navigation,
  accessibility refs and page text, input, screenshots, JavaScript evaluation,
  console and network logs, and cookies. The native host supported Firejail.
- Added recording and replay, double and right clicks, coordinate clicks,
  dragging, condition waits, accessibility diffs, CSS injection, extra request
  headers, response overrides, response bodies, and server-sent event logs.
- Added local OCR, file uploads, and adapters for ChatGPT, LinkedIn, and Google
  Docs, Sheets, and Slides. Refreshed selectors for ChatGPT and LinkedIn layouts.
- Improved debugger attachment during cross-site navigation. Hid redundant
  inline text boxes, bounded accessibility tree traversal, and preserved
  multiline input in recordings. Added randomized tests for command, protocol,
  and renderer inputs and a host test for concurrent clients.

[releases]: https://github.com/Slighting4275/Hrafn/releases
[build-16]: https://github.com/Slighting4275/Hrafn/releases/tag/main-16-40c4146e82d6e7ea9a680e43b5f7144072c498f7
[build-15]: https://github.com/Slighting4275/Hrafn/releases/tag/main-15-a7532209bce1f4e43916f2331a09f5a25544e31f
[build-14]: https://github.com/Slighting4275/Hrafn/releases/tag/main-14-72b85069408e02533472207ed7a89443bed8b789
[build-13]: https://github.com/Slighting4275/Hrafn/releases/tag/main-13-91b40bb89796ece1c51124e87e6687b6ad9bee50
[build-12]: https://github.com/Slighting4275/Hrafn/releases/tag/main-12-bc54aebf3e720a47c440e35297b002c28c13083c
[build-11]: https://github.com/Slighting4275/Hrafn/releases/tag/main-11-34b34a071fbebde5b91fbf4a7320510e4252467d
[build-10]: https://github.com/Slighting4275/Hrafn/releases/tag/main-10-0b57a436e6a7e0b628efce987ebd44ed66c6c22a
[build-9]: https://github.com/Slighting4275/Hrafn/releases/tag/main-9-c6a631eb44b60989d7273ac2d7bc721fd142e4f6
[build-8]: https://github.com/Slighting4275/Hrafn/releases/tag/main-8-310812704c991735f3c11b76d0958636585aad00
[build-7]: https://github.com/Slighting4275/Hrafn/releases/tag/main-7-ea8f153335068fbb79f823a82b7fd711bca5d5d9
[build-6]: https://github.com/Slighting4275/Hrafn/releases/tag/main-6-ceeb426bb02f2cefde30bea93a33e432a612148c
[build-5]: https://github.com/Slighting4275/Hrafn/releases/tag/main-5-d2144c7b33ea49882c23271ddd0f727f9d1062a0
[build-4]: https://github.com/Slighting4275/Hrafn/releases/tag/main-4-e898550d84fd9bd4d9d53782a8177e2610667724
[build-3]: https://github.com/Slighting4275/Hrafn/releases/tag/main-3-96527982de98c789cd128ac31142637b8b39afaf
[build-2]: https://github.com/Slighting4275/Hrafn/releases/tag/main-2-90b2e769a4943f76dfa4bc532d3c62e2d2227d65
[bench-16]: https://github.com/Slighting4275/Hrafn/actions/runs/47132896021
[checks-16]: https://github.com/Slighting4275/Hrafn/actions/runs/47134114080
[bench-15]: https://github.com/Slighting4275/Hrafn/actions/runs/47123758313
[bench-15-reverse]: https://github.com/Slighting4275/Hrafn/actions/runs/47125768540
[checks-15]: https://github.com/Slighting4275/Hrafn/actions/runs/47126614675
[bench-14]: https://github.com/Slighting4275/Hrafn/actions/runs/47117975913
[checks-14]: https://github.com/Slighting4275/Hrafn/actions/runs/47120258790
[bench-13]: https://github.com/Slighting4275/Hrafn/actions/runs/47066779027
[bench-13-reverse]: https://github.com/Slighting4275/Hrafn/actions/runs/47067656012
[checks-13]: https://github.com/Slighting4275/Hrafn/actions/runs/47114859772
[bench-12]: https://github.com/Slighting4275/Hrafn/actions/runs/47061055987
[bench-12-reverse]: https://github.com/Slighting4275/Hrafn/actions/runs/47061964655
[checks-12]: https://github.com/Slighting4275/Hrafn/actions/runs/47064754661
[bench-11]: https://github.com/Slighting4275/Hrafn/actions/runs/47055696671
[checks-11]: https://github.com/Slighting4275/Hrafn/actions/runs/47059150508
[bench-10]: https://github.com/Slighting4275/Hrafn/actions/runs/47050468376
[checks-10]: https://github.com/Slighting4275/Hrafn/actions/runs/47052634163
[bench-9]: https://github.com/Slighting4275/Hrafn/actions/runs/47046968057
[checks-9]: https://github.com/Slighting4275/Hrafn/actions/runs/47048395526
[bench-linux]: https://github.com/Slighting4275/Hrafn/actions/runs/47037538108/job/144020081819
[bench-windows]: https://github.com/Slighting4275/Hrafn/actions/runs/47038873392/job/144021881217
