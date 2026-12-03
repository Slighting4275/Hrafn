# Hrafn

Drive your real browser from the terminal: open pages, read them, click, type,
take screenshots, and watch console and network activity. Hrafn uses your
existing browser profile and sends commands through a local native host.

Hrafn runs on Linux and Windows. Brave, Chrome, Chromium, Edge, Vivaldi, and
Opera support the full command set. Firefox and LibreWolf support the
[page-script commands](#firefox-and-librewolf).

The command line tool and native host are Rust binaries. The browser extension
runs Rust compiled to WebAssembly. JavaScript starts the extension and runs
the recorder and basic page actions in the browser.

[Install](#build-and-install) · [Commands](#commands) · [Release downloads][releases] · [Changelog](CHANGELOG.md)

## How it works

```
hrafn (CLI) ──unix socket / named pipe──▶ hrafn-host ──native messaging──▶ extension (Rust/WASM)
                                                                                     │
                                                 chrome.debugger (DevTools Protocol), or page scripts in Firefox
                                                                                     ▼
                                                                                your tabs
```

On Linux the CLI reaches the host through a Unix socket in the browser's config
folder (mode 0600). On Windows it is a named pipe whose access list admits only
your user, and the CLI refuses a pipe served by anyone else, so another account
can't claim the name first.

The extension controls tabs through the browser's debugger API. While a tab is
attached, Brave shows a "Hrafn started debugging this browser" bar;
`hrafn detach` removes it.

If another extension embeds a frame that blocks debugger attachment, Hrafn can
still read the web page's text and use CSS selectors for HTML, click, focus,
type, select, and wait-for. These actions work in the main page. Fallback clicks
and input events are synthetic. Accessibility refs, arbitrary JavaScript, and
network inspection still need the debugger.
If the debugger drops a reply during a click, Hrafn can confirm a matching
browser click in the main page. An unconfirmed click should be checked before
repeating the command.

`wait-stable` waits for the document to finish loading and for page requests to
go quiet. Requests abandoned during navigation, browser-extension resources,
and event streams that have finished their handshake do not extend the wait.
They still appear in the network log. Use `wait-for` with destination text or
a selector when a click starts a navigation or schedules an update.

### Sandboxed browsers (firejail)

If your browser runs under firejail, its AppArmor profile only lets it run
programs from system folders, so the browser-side host lives at
`/usr/local/libexec/hrafn/hrafn-host` (one `sudo install` step). It is a small
separate program that rarely changes, so updating the CLI or the extension does
not need root again. Its socket and log
go in the browser's config folder (`~/.config/BraveSoftware/hrafn/`), which the
sandbox can write and the CLI can reach. Nothing in the sandbox profile is
changed.

## Build and install

### Linux

From the source checkout, install the Rust WebAssembly target and the matching
`wasm-bindgen-cli` version, then build and install Hrafn.

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
cargo xtask install
```

The installer puts `hrafn` in `~/.local/bin`, registers the native host with
each browser whose configuration directory exists, and copies the add-ons to
`~/Downloads`. The Chromium folder is `Hrafn-Extension`. The Firefox-family
packages are `Hrafn-Extension-Firefox` and `Hrafn-Extension-Firefox.xpi`.

If the installer prints a `sudo install` command for the system host, run it,
then run `hrafn setup`. If the system host is already current, the installer
opens setup for you. Use `cargo xtask install --no-setup` to build and register
the package without opening a browser.

### Windows

Extract the [Windows ZIP][windows-download] and double-click `setup.cmd`. Setup
runs as your regular user. It installs Hrafn in `%LOCALAPPDATA%\Programs\hrafn`,
registers the native host under `HKEY_CURRENT_USER`, adds Hrafn to your user
PATH, and guides you through loading the extension.

Run `hrafn.exe setup --install-only` for Windows installation and host
registration without opening a browser.

To build the Windows package from Linux, install [Zig](https://ziglang.org)
and the WebAssembly tools above, then run the following from the checkout.

```sh
rustup target add x86_64-pc-windows-gnu
cargo xtask windows    # writes target/hrafn-windows.zip
```

### Loading the extension: `hrafn setup`

`hrafn setup` opens your browser's extensions page, prints the loading steps,
and waits for the browser to connect.

```sh
hrafn setup            # the first installed browser
hrafn setup firefox    # or brave, chrome, chromium, edge, vivaldi, opera, librewolf
hrafn setup --no-open --no-wait   # just print the steps
```

- **Chromium family:** turn on Developer mode, click **Load unpacked**, pick the folder.
- **LibreWolf:** set `xpinstall.signatures.required` to false in `about:config`,
  then install `Hrafn-Extension-Firefox.xpi` from `about:addons`. It stays installed.
- **Firefox:** `about:debugging` → **Load Temporary Add-on** → pick `manifest.json`
  in `Hrafn-Extension-Firefox`. Firefox keeps only Mozilla-signed add-ons, so this
  lasts until Firefox closes (ESR, Developer Edition and Nightly can keep it, like LibreWolf).

Once connected, check the connection and try reading a page.

```sh
hrafn doctor
hrafn open https://example.com
hrafn read --text-only
```

### Automatic updates

After installing an updater-capable build, run `hrafn update enable` once as
your regular user. Hrafn checks every 15 minutes while you are signed in. It
uses a systemd user timer on x86-64 Linux and a per-user Scheduled Task on
64-bit Windows. You can use `hrafn update now` on Linux without systemd.

```sh
hrafn update enable    # enable the 15-minute update schedule
hrafn update status    # show the installed commit build and last result
hrafn update check     # look for a new build
hrafn update now       # install the latest build now
hrafn update disable   # turn off background checks
```

The GitHub `main` workflow builds and tests the packages before publishing
`hrafn-linux-x64.zip`, `hrafn-windows.zip`, and `hrafn-update.json` together.
Updates follow the latest successful build even when the app version stays the
same. Hrafn checks the package's SHA-256 and retries interrupted installations.
Normal browser commands never wait for an update check. [Release downloads][releases]

On Windows, the CLI, native host, and extension packages update in the user
install. If Windows holds a file open, the updater retries at the next check.
On Linux, the CLI and extension packages update in your home directory.
When `hrafn update status` reports a staged host, run the `sudo install` command
it prints and restart the browser to start the new system host.

Restart the browser or reload the unpacked extension to pick up new extension
files. Firefox temporary add-ons can be reloaded in `about:debugging`. If you
installed the LibreWolf `.xpi`, reinstall it from the updated file.

### Firefox and LibreWolf

Firefox gives extensions no debugger API, so Hrafn works through page scripts
there: `status`, `tabs`, `open`, `navigate`, `back`, `forward`, `reload`, `tab`,
`read` (page text), `html`, `click`/`type`/`focus`/`select` by CSS selector,
`wait-for`, `eval` (in the page's own context, under its content security
policy), `screenshot` (the visible area) and `cookies`. Accessibility refs,
coordinate clicks, keys, console and network logs, recording, and request
interception need the debugger; those commands say so. The Firefox add-on is
Manifest V2, which Firefox keeps supporting: it gets site access at install and
can take screenshots, which a V3 add-on in Firefox can't do without a click on
its own button.

## Commands

```
hrafn status | tabs | open <url> [--background] | navigate <url> | back | forward | reload
hrafn tab new [url] [--background] | tab switch <id> | tab close [id]
hrafn read [target] [--tree-only|--text-only] [--max-chars N] | tree | text | diff
hrafn find <words> [--role ROLE] | html <target>
hrafn click <target> [--double|--triple|--right] | click --at X,Y
hrafn dblclick|rightclick|hover|focus <target> | drag <from> <to> [--steps N]
hrafn type <target> <text> [--append] | select <target> <value>
hrafn upload <file-input> <file>...   (files in a folder the browser can see, e.g. ~/Downloads)
hrafn keys <combo> | scroll <up|down|top|bottom>
hrafn wait <ms> | wait-stable [--ms N] [--timeout N]
hrafn wait-for <selector> | wait-for --text TEXT  [--gone] [--timeout MS]
hrafn screenshot [file.png] [--full] | eval <javascript>
hrafn record start | record stop [plan-file] | record status
hrafn run <plan-file|-> [--keep-going] [--quiet]
hrafn console [--limit N] [--clear] | sse [--filter TEXT] | sse clear
hrafn net log [--filter TEXT] [--limit N] | net body <id> [--out FILE] | net clear
hrafn headers [list] | headers add <name> <value> | headers remove <name> | headers clear
hrafn override [list] | override add <url-pattern> [--status N] [--type MIME]
               [--body TEXT | --file PATH] | override clear
hrafn style add '<css>' | style remove <id> | style clear
hrafn ocr [--target T] [--full] [--boxes] | ocr <image-file>
hrafn ocr --find TEXT | ocr --click TEXT
hrafn cookies <domain> | cookies set '<json>' | cookies delete <url> <name>
hrafn detach | doctor | help
```

`open --background` leaves the visible tab and window focus in place. Hrafn
uses the new tab as its target for subsequent commands. Use `hrafn tabs` to
see the current target or `--tab ID` to select a tab for one command.

On Chromium, `hrafn read main --tree-only` reads the accessibility subtree
matching the `main` selector. Use `--max-chars` to adjust the output limit.

### JSON output

Put `--json` before the command to get machine-readable output. Commands such
as `eval` and `tabs` write compact JSON on one line.

```sh
hrafn --json eval '({title: document.title, url: location.href})'
```

Pipe the result through `jq .` for indentation when reading it in a terminal.

### Sites: ChatGPT, LinkedIn, Google Docs

These work in your own signed-in browser session and are built from the generic
commands, so the sites see a normal browser. Their page structure changes often;
each reader has several fallbacks, and an empty result says so instead of
guessing.

```
hrafn chatgpt status | send <prompt> [--stream] [--timeout S] | read [--all]
hrafn chatgpt conversations | switch <id> | new | stop | model [name]
hrafn linkedin job|event|post|profile [url] | attendees [url] [--max N]
hrafn gdocs info | text | export <format> <file> | insert <text> [--end]
hrafn gdocs slides | slide <n> | notes
```

- `chatgpt send` types the prompt, submits when the Send control is enabled,
  and waits for the answer to settle. Layouts without a Send control use Enter.
  `--stream` prints text as it arrives. Use `-` to read the prompt from stdin
  and `chatgpt read --all` to read the full transcript.
- `linkedin` reads the page you have open (or opens the URL you give). It never
  opens LinkedIn on its own. Automated use can break LinkedIn's terms; keep it to
  pages you would read anyway. `attendees` stops at 100 people unless `--max`.
- `gdocs text`/`export` use Google's own export links inside your session
  (Docs: txt, md, pdf, docx, odt, rtf, html, epub; Sheets: csv, tsv, xlsx, ods,
  pdf; Slides: txt, pdf, pptx, odp). Docs draws text on a canvas, so this is the
  reliable way to read it; `hrafn ocr` reads what is on screen.

### Reading text from pixels (OCR)

`hrafn ocr` reads the text that is actually drawn on screen, including text
inside images and canvas apps where the page has no readable text. It uses
[ocrs](https://github.com/robertknight/ocrs), a pure-Rust OCR engine, so nothing
leaves your computer during recognition. Hrafn downloads two model files
(about 12 MB) from the ocrs project and verifies their pinned SHA-256 hashes.
The cache is `$XDG_DATA_HOME/hrafn/models` on Linux, with
`~/.local/share/hrafn/models` as the default, and `%LOCALAPPDATA%\hrafn\models`
on Windows. Hrafn downloads a model again if its hash fails verification.

`--boxes` prints each line with its centre as `X,Y` (viewport coordinates, the
same ones `click --at` takes). `--find TEXT` prints where TEXT is, and
`--click TEXT` clicks it. Matching ignores case and spacing and allows about one
misread character in five, because OCR output is never perfect.
`hrafn ocr image.png` works on any image file without a browser.

### Recording and replay

`hrafn record start` records your clicks, typing, dropdown choices and
Enter/Tab/Escape presses on the current tab. `hrafn record stop flow.txt` saves
them as a plan: one hrafn command per line, editable, `#` for comments.
`hrafn run flow.txt` replays it, waiting for the page to settle after each
step, and prints ok/FAIL per line (it stops at the first failure unless
`--keep-going`). On tabs with a blocked debugger, it waits for the main page to
load and its DOM to stop changing. Use `wait-for` when the next step needs a
specific result. Hand-written plans accept matching single quotes at argument
boundaries and double quotes with escapes. Bare apostrophes such as in `'tis`
and `'tain't` are literal. `hrafn run - --quiet` reads a plan from
stdin and prints only failed line numbers and a summary. Use it when plan
arguments or results should stay out of terminal output.

A *target* is a ref from `read` (`e12`) or a CSS selector. Run `read` again
after navigation to get refs for the new page.

## Tests

```sh
cargo test --workspace --locked
cargo check --locked -p hrafn-ext --target wasm32-unknown-unknown
cargo xtask e2e --unsandboxed
cargo xtask e2e
cargo xtask e2e-firefox
cargo xtask bench --samples 5
```

### Windows setup and transport under Wine

Use [Wine](https://www.winehq.org) for Windows installer, registry, and
named-pipe checks. `cargo xtask windows` creates the Zig compiler and linker
wrappers in `target/zig-windows`.

```sh
cargo xtask windows   # also creates target/zig-windows
export PATH=$PWD/target/zig-windows/bin:$PATH \
  CC_x86_64_pc_windows_gnu=$PWD/target/zig-windows/cc-windows.sh AR_x86_64_pc_windows_gnu="zig ar" \
  CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=$PWD/target/zig-windows/cc-windows.sh
cargo test -p hrafn --target x86_64-pc-windows-gnu --config "target.x86_64-pc-windows-gnu.runner='wine'"
```

For an installer smoke test, use a throwaway Wine prefix to run
`wine target/hrafn-windows/hrafn.exe setup --install-only`. Run `hrafn.exe doctor`
under the same prefix to inspect the host registrations.

### Native Windows browser checks and timing

For browser behavior and Windows–Linux timings, open the
[Native browser benchmark](https://github.com/Slighting4275/Hrafn/actions/workflows/native-browser-benchmark.yml)
in GitHub Actions, choose **Run workflow**, and select the branch to test.
The hosted runners use the same pinned Chrome for Testing version and the
same fixtures. The workflow builds the Win64 ZIP, runs both benchmarks, and
runs the browser regression suite on Windows. Check the job logs for timings,
runner CPU models, and test results. The [changelog](CHANGELOG.md)
records the paired Linux and Windows timings and links to the regression runs.

### Running browser fixtures locally

`e2e-firefox` loads the add-on into a throwaway headless LibreWolf or Firefox
(set `FIREFOX_BIN`) the way people do, as a temporary add-on, with its own HOME
and config folders, and drives a local test page through the real host and CLI.

Browser tests and benchmarks run headlessly in a throwaway Brave profile
against a local test site. They print the fixture source SHA-256 and clean up
the browser and profile on Ctrl-C and, on Linux, SIGTERM. A shutdown failure
leaves the profile in place and reports its path.

Use `e2e --unsandboxed` for the direct Brave binary, or `e2e` to test through
the Firejail wrapper with the current system host installed. The benchmark uses
the direct binary. Set `BRAVE_BIN` to select another Brave executable.

Run the same benchmark on Windows from a source checkout in a test account or
VM. Extract the Windows package built from that checkout, install it in that
account, and point the runner at the package and the Brave executable. For
example, in PowerShell run the following.

```powershell
$env:HRAFN_TEST_PACKAGE = 'C:\test\hrafn'
$env:BRAVE_BIN = 'C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe'
& (Join-Path $env:HRAFN_TEST_PACKAGE 'hrafn.exe') setup --install-only
cargo xtask bench --samples 20
cargo xtask e2e
```

The Windows runner checks that the installed binaries match the package. It
uses the existing registry registration, a unique named pipe, and a separate
browser profile. The Linux runner builds Hrafn before launching the fixture.
Use the same browser version and sample count to compare timings.

The benchmark checks each action's effect and prints the median and range for
each CLI round trip. It also reports the output size in bytes for the
12,000-row browser reply. `--samples` sets the number of samples per action
and defaults to five.

## License

MIT

[releases]: https://github.com/Slighting4275/Hrafn/releases
[windows-download]: https://github.com/Slighting4275/Hrafn/releases/latest/download/hrafn-windows.zip
