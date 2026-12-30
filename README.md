# CTX.app

The native macOS window for [ctx](https://github.com/Dissipation-AI/ctx) (it also builds on Linux, for development and testing). It holds no shells and no scrollback of its own: it
shows what the `ctx` server has and sends it your keys. Anything you do here, an agent can do with
the `ctx` command, and the app shows it at once. See [SPEC.md](SPEC.md).

## Build and run

Needs Rust 1.99 and an installed [ctx](https://github.com/Dissipation-AI/ctx), or one named by `CTX_BIN`:

```sh
cargo build --release          # target/release/CTX (run it directly while developing)
cargo xtask bundle             # target/CTX.app with that ctx and its ctx-launch inside, signed ad hoc
CTX_SIGN_IDENTITY="Developer ID Application: …" CTX_NOTARY_PROFILE=<notarytool profile> cargo xtask bundle
```

The app runs `ctx view as json`, which writes what the tabs show as lines of JSON and reads what you do ([the format](https://github.com/Dissipation-AI/ctx/blob/main/docs/view.md)). It uses none of ctx's code, so the two needn't be of one version, only agree on the format's number. CTX says so when there's no ctx, or when its format isn't one it knows.

The bundled app uses the ctx inside it. It registers the server with `SMAppService` and offers to link `ctx` into your PATH the first time it runs. A development build has ctx start the server.

To update an installed CTX.app, together with `ctx` and the root helper, to the newest versions that
passed CI:

```sh
sudo ctx update
```

To replace only an installed CTX.app with a build of this checkout, and have macOS ask its privacy questions again:

```sh
scripts/install-mac.sh          # build, quit CTX, stop the server (asks), remove the old app,
                                # reset TCC for CTX, ctx-launch and launchers, install, launch
scripts/install-mac.sh --help   # --debug, --keep-tcc, --keep-server, --uninstall, --dest, --yes
```

Set `CTX_HOME=/some/folder` to try it against a separate server (`ctx server` with the same
`CTX_HOME`) without touching your tabs, launchd or PATH.

### Coding agents

ctx can be a coding agent's shell, so you watch the agent's commands in CTX as it runs them. In a
CTX tab:

```sh
ctx install hooks for claude        # or antigravity, codex, cursor, pi, opencode
```

For Claude Code and Antigravity this also installs ctx's skills, `using-ctx` and
`interactive-programs`, which teach the agent to read and restart programs in other tabs and to
drive consoles, setup wizards, REPLs, debuggers and ssh through a tab; the agent loads them only
when a task needs them. To add only the skills to Claude Code:

```sh
claude plugin install ctx-skills --marketplace Dissipation-AI/ctx
```

See [Using it with coding agents](https://github.com/Dissipation-AI/ctx#using-it-with-coding-agents)
in ctx's README.

### A shortcut from anywhere (macOS)

CTX offers two system services, **New CTX Window** and **New CTX Tab**. They work from any app
and launch CTX if it isn't running. Give one a shortcut in System Settings → Keyboard → Keyboard
Shortcuts → Services → General, for example ⌃⌥T. Or from the command line:

```sh
defaults write pbs NSServicesStatus -dict-add '"ai.dissipation.ctx - New CTX Window - newWindow"' \
    '{ enabled_context_menu = 1; enabled_services_menu = 1; key_equivalent = "^~t"; }'
/System/Library/CoreServices/pbs -update
```

(`^` is ⌃, `~` is ⌥, `$` is ⇧ and `@` is ⌘.) The services appear once CTX.app is in
/Applications (or after `pbs -update`).

### Linux

Needs the X11 and fontconfig development packages, and Xvfb, xdotool and ImageMagick for the
harness. `cargo build` makes `target/debug/CTX`; `scripts/dev-linux.sh start` runs it on a virtual
display against a throwaway server (`shot`, `ctx …`, `stop`; drive it with `xdotool`). Shortcuts are
Ctrl+Shift where macOS uses ⌘.

## Tests

```sh
cargo test                     # unit tests and reference screens (needs ctx, as above)
tests/selftest.sh              # the app drives itself with real events (Xvfb on Linux)
tests/crash.sh                 # kill -9 and relaunch restores windows, tabs and scrollback
scripts/budgets.sh             # memory: 3 windows, 15 tabs, top running
```

`CTX_APP_HIDDEN=1` runs any of them on a Mac someone is using: the windows are drawn but never shown, and the app has its own clipboard and never comes to the front.

`CTX_APP_DUMP=<folder>` saves every window's pixels (and tab bar) as PNGs after each draw.
`CTX_APP_INSPECT=<file>` writes the app's state as JSON after each draw. `CTX --render <tab> out.png`
draws one tab without a window. All of these run on Linux too.

## Results (2026-10-11, M4 Pro, macOS 27, release build)

| Check | Result |
|---|---|
| 3 windows (900×600 pt), 15 tabs, `top` running | **app 49 MB** (budget < 80), **server 4.6 MB** (budget < 40), app CPU ~0% |
| Same with 3 near-full-screen windows (1700×1050 pt) | app 88 MB: over budget; the three window pixel buffers alone are ~85 MB |
| Keystroke to pixels (key → server → program echo → drawn), `cat` | median 0.5–1.3 ms, 95th percentile ~2 ms (plus the compositor's next frame) |
| Self-test (typing, IME path, selection, copy/paste, find, scrollback, ⌘T/⌘W, tiles, rename, History/Reopen, badges, panels, font size) | 21/21 pass |
| Reference screens (colours, emoji/CJK, box drawing, Ink-style redraw, vim) | pass |
| `kill -9` and relaunch | every window and tab back, scrollback kept |

## Results on Linux (2026-10-13, Xvfb at 2× scale, release build)

| Check | Result |
|---|---|
| 3 windows (900×600 pt), 15 tabs, `top` running | **app 48 MB PSS** (budget < 80), **server 7 MB**, app CPU ~3% (software presenting) |
| Keystroke to pixels | median 2.0 ms |
| Self-test (typing, arrow keys before typing, copy/paste, find, scrollback, the + / History / Activity buttons, tab clicks, tiles, rename, per-tab theme, Reopen, badges, Find All, Overview, drag out to a new window, window drag area, latency) | 30/30 pass |
| Reference screens (`tests/reference/linux`) | pass |
| `kill -9` and relaunch | 4/4 checks pass |

The tab bar is the top of the window, with red/yellow/green buttons CTX draws itself. On macOS the
window is a normal titled window whose title bar is see-through and covered by the tab bar; the
system's own buttons (SwiftUI views, ~3 MB) are never created. A borderless window looks the same
but cost ~130 MB more in WindowServer, mostly for the shadow it works out from the window's
pixels; see [docs/memory.md](docs/memory.md). On Linux the window is undecorated; its drawn
buttons and resizing from its edges haven't been run yet and need a pass. `tabs_in_titlebar =
false` brings back the window system's title bar with the tabs below it.

### Memory against other terminals

`scripts/membench/run.sh all active` runs the same workload in Ghostty, Terminal.app and CTX and
counts what each costs the whole Mac: the app, per-tab launchers, helper processes macOS starts for
it, and its share of WindowServer. See [scripts/membench/README.md](scripts/membench/README.md).

## Not done yet

- Side-by-side comparison with Ghostty, and Claude Code, htop and lazygit by eye: the screens here
  were checked against references this app drew, not against Ghostty.
- Terminal.app's footprint for the same workload (the "< 25% of Terminal.app" check) wasn't
  measured: driving Terminal.app needs an Automation permission prompt.
- Manual pass with a person at the keyboard: dragging tabs between windows and out to a new window,
  tile divider dragging, real IME input (the self-test covers the text-input path, not a Japanese
  input method), dictation, the first-run install flow on a clean account.
- Developer ID signing and notarization (the xtask does it given an identity; none was available).
- VoiceOver.
- A faint dot under some emoji sequences (🏳️‍🌈, 👨‍👩‍👧).
