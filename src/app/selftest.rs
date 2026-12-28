//! `CTX_APP_SELFTEST=1`: the app drives itself through the same entry points the window system
//! calls (key presses, text input, clicks at points in the window, menu actions) against a
//! running server, checks what it sees, prints a report and quits with 0 when everything passed.
//! The same test runs on macOS and Linux; it needs no Accessibility or Screen Recording
//! permission because the events never leave the app.

use super::chrome::{self, Hit};
use super::panels::Kind;
use super::ui::MenuAction;
use super::{App, later, plat};
use crate::keys::{self, Press};
use crate::model::{Place, ViewPos};
use crate::shortcuts::Action;
use std::collections::VecDeque;

type Step = Box<dyn FnOnce(&mut App, &mut Report)>;

#[derive(Default)]
pub struct Report {
    pub passed: Vec<String>,
    pub failed: Vec<String>,
    pub window: u64,
    pub tab: u64,
    pub saved_clipboard: Option<String>,
    pub count: usize,
    pub cols: u16,
    pub cursor: Option<(u16, u16)>,
    /// Another app had Secure Keyboard Entry on before the test (so "off" can't be checked).
    pub secure_elsewhere: bool,
    /// With `CTX_APP_SELFTEST_AGENT`: the tab switched to that agent, and its place in its window.
    pub switched: Option<(u64, usize)>,
    /// With `CTX_APP_SHOTS`: screenshots taken so far, and the checks the last one covered up to.
    pub shots: usize,
    pub checks_shot: usize,
    /// Every check, in the order it was made.
    pub order: Vec<String>,
    /// What `CTX_APP_COUNTS` lines are part of: "test", or "ladder" for the memory ladder.
    pub phase: &'static str,
    /// What the screen must show before the next step, which waits for it up to `WAIT` (a loaded
    /// machine can take longer than the pause between steps).
    until: Option<Box<dyn Fn(&App) -> bool>>,
}

const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

impl Report {
    fn check(&mut self, ok: bool, what: &str) {
        self.order.push(what.to_string());
        if ok {
            self.passed.push(what.to_string());
        } else {
            self.failed.push(what.to_string());
        }
    }
}

/// Run the steps one after another, `gap` ms apart (time for the server to answer).
fn run(mut steps: VecDeque<Step>, report: Report) {
    let Some(step) = steps.pop_front() else {
        later(move |app| {
            let mut report = report;
            shoot(app, &mut report);
            finish(report);
        });
        return;
    };
    later(move |app| {
        let mut report = report;
        shoot(app, &mut report);
        count(app, report.phase);
        step(app, &mut report);
        plat::after(700, Box::new(move || settle(steps, report, std::time::Instant::now())));
    });
}

/// The next step, once what the last one waits for has happened (or `WAIT` has passed: the next
/// step's check then fails and says what's missing).
fn settle(steps: VecDeque<Step>, report: Report, since: std::time::Instant) {
    later(move |app| {
        let mut report = report;
        if report.until.as_ref().is_some_and(|u| !u(app)) && since.elapsed() < WAIT {
            plat::after(100, Box::new(move || settle(steps, report, since)));
            return;
        }
        report.until = None;
        run(steps, report);
    });
}

/// With `CTX_APP_SHOTS=<folder>` (and `CTX_APP_DUMP`, which the frames are copied from): once a
/// step has settled, every window as `<NN>-w<window>.png`, with `<NN>-w<window>.json` holding the
/// checks that step made and the app's own view of the screen. So a person or a model can look at
/// every state the test reaches.
fn shoot(app: &mut App, r: &mut Report) {
    let (Some(dir), Some(dump)) = (std::env::var_os("CTX_APP_SHOTS"), std::env::var_os("CTX_APP_DUMP")) else {
        return;
    };
    let (dir, dump) = (std::path::PathBuf::from(dir), std::path::PathBuf::from(dump));
    let checks: Vec<String> = r.order[r.checks_shot..].to_vec();
    r.checks_shot = r.order.len();
    let failed: Vec<&String> = checks.iter().filter(|c| r.failed.contains(c)).collect();
    let wins: Vec<u64> = app.wins.keys().copied().filter(|w| *w != super::PLACEHOLDER).collect();
    for w in wins {
        if let Some(win) = app.wins.get_mut(&w) {
            win.dirty = Some(super::Dirty::All);
        }
        app.redraw_dirty();
        let name = format!("{:02}-w{w}", r.shots);
        if std::fs::copy(dump.join(format!("window-{w}.png")), dir.join(format!("{name}.png"))).is_err() {
            continue;
        }
        let meta = serde_json::json!({
            "step": r.shots, "window": w, "checks": checks, "failed": failed, "inspect": app.inspect(),
        });
        let _ = std::fs::write(dir.join(format!("{name}.json")), serde_json::to_vec_pretty(&meta).unwrap_or_default());
    }
    r.shots += 1;
}

/// With `CTX_APP_COUNTS=<file>`: a line per step, `<unix ms> <windows> <tabs> <phase>`, so a
/// memory sampler outside the app can tell how much each window and tab costs.
fn count(app: &App, phase: &str) {
    let Some(path) = std::env::var_os("CTX_APP_COUNTS") else { return };
    let windows = app.list.windows.len();
    let tabs: usize = app.list.windows.iter().map(|w| w.tabs.len()).sum();
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{ms} {windows} {tabs} {}", if phase.is_empty() { "test" } else { phase });
    }
}

fn finish(report: Report) {
    for p in &report.passed {
        println!("ok   {p}");
    }
    for f in &report.failed {
        println!("FAIL {f}");
    }
    println!("{} passed, {} failed", report.passed.len(), report.failed.len());
    if let Some(c) = &report.saved_clipboard {
        plat::set_clipboard(c);
    }
    let code = if report.failed.is_empty() { 0 } else { 1 };
    // Leave the tabs as they are (the test server is thrown away).
    later(move |a| {
        a.quitting = true;
        a.loaded.keep_tabs_when_app_quits = true;
        std::process::exit(code);
    });
}

/// A named key (macOS key codes, which the key mapper speaks on every platform).
fn key(app: &mut App, w: u64, keycode: u16, flags: u64) {
    let p = Press { keycode, chars: String::new(), chars_ignoring: String::new(), flags };
    app.key_down(w, &p);
}

fn type_text(app: &mut App, w: u64, text: &str) {
    for c in text.chars() {
        let p = Press { keycode: 0xFFFF, chars: c.to_string(), chars_ignoring: c.to_string(), flags: 0 };
        if app.key_down(w, &p) == keys::Input::TextInput {
            app.insert_text(w, &c.to_string());
        }
    }
}

fn enter(app: &mut App, w: u64) {
    key(app, w, 36, 0);
}

/// Where a cell of a tile is, in points within the window.
fn cell_point(app: &mut App, w: u64, tab: u64, col: usize, row: usize) -> Option<(f64, f64)> {
    let (r, scale) =
        app.wins.get(&w).and_then(|win| win.tile_rects.iter().find(|(t, _)| *t == tab).map(|x| (x.1, win.scale)))?;
    let fonts = app.tab_fonts(tab, scale);
    Some((
        r.x + crate::render::PAD_X + (col as f64 + 0.5) * fonts.cell_w / scale,
        r.y + crate::render::PAD_Y + (row as f64 + 0.5) * fonts.cell_h / scale,
    ))
}

fn click_at(app: &mut App, w: u64, x: f64, y: f64, clicks: isize, button: u8) {
    app.mouse_down(w, x, y, clicks, 0, button);
    app.mouse_up(w, x, y, 0, button);
}

fn screen_text(app: &App, tab: u64) -> Vec<String> {
    app.views.get(&tab).map(|v| v.screen.lines.iter().map(|r| r.text()).collect()).unwrap_or_default()
}

fn find_row(app: &App, tab: u64, exact: &str) -> Option<usize> {
    let v = app.views.get(&tab)?;
    let y = v.screen.lines.iter().position(|r| r.text().trim_end() == exact)?;
    v.drawn.iter().position(|p| *p == Place::Screen(y as u16))
}

/// The tabs shown side by side in a window.
fn tiles(app: &App, w: u64) -> Vec<u64> {
    app.wins.get(&w).map(|w| w.tile_rects.iter().map(|x| x.0).collect()).unwrap_or_default()
}

/// With `CTX_APP_DUMP`, keep the window's last frame as `<name>.png` (to look at afterwards).
fn keep_frame(app: &mut App, w: u64, name: &str) {
    if let Some(dir) = std::env::var_os("CTX_APP_DUMP") {
        if let Some(win) = app.wins.get_mut(&w) {
            win.dirty = Some(super::Dirty::All);
        }
        app.redraw_dirty();
        let dir = std::path::Path::new(&dir);
        let _ = std::fs::copy(dir.join(format!("window-{w}.png")), dir.join(format!("{name}.png")));
    }
}

fn tab_count(app: &App, w: u64) -> usize {
    app.window_info(w).map(|i| i.tabs.len()).unwrap_or(0)
}

pub fn start() {
    let mut steps: VecDeque<Step> = VecDeque::new();
    steps.push_back(Box::new(|app, r| {
        r.saved_clipboard = plat::get_clipboard();
        r.window = app.wins.keys().next().copied().unwrap_or(0);
        r.tab = app.focused_tab(r.window).unwrap_or(0);
        r.check(r.window != 0 && r.tab != 0, "a window with a tab is shown");
        r.check(
            app.wins.len() == 1 && !app.wins.contains_key(&super::PLACEHOLDER),
            "the window shown at launch became that window (not a second one)",
        );
        if let Some(win) = app.wins.get(&r.window) {
            plat::show_window(&win.views, true);
        }
        app.window_key(r.window, true);
    }));
    steps.push_back(Box::new(|app, r| {
        type_text(app, r.window, "echo ctx-self''test-ok");
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        let lines = screen_text(app, r.tab);
        r.check(lines.iter().any(|l| l.trim_end() == "ctx-selftest-ok"), "typing goes through text input and runs");
        // Arrow keys at the prompt move the cursor, with nothing else changing on screen.
        type_text(app, r.window, "abcdef");
        let tab = r.tab;
        r.until = Some(Box::new(move |app| screen_text(app, tab).iter().any(|l| l.trim_end().ends_with("abcdef"))));
    }));
    steps.push_back(Box::new(|app, r| {
        let cursor = |app: &App, tab| app.views.get(&tab).and_then(|v| v.screen.cursor);
        r.cursor = cursor(app, r.tab);
        for _ in 0..3 {
            key(app, r.window, 123, 0);
        }
        let (tab, before) = (r.tab, r.cursor);
        r.until = Some(Box::new(
            move |app| matches!((before, cursor(app, tab)), (Some((x0, _)), Some((x1, _))) if x1 + 3 <= x0),
        ));
    }));
    steps.push_back(Box::new(|app, r| {
        let now = app.views.get(&r.tab).and_then(|v| v.screen.cursor);
        r.check(
            matches!((r.cursor, now), (Some((x0, y0)), Some((x1, y1))) if y0 == y1 && x1 + 3 == x0),
            "the cursor moves on arrow keys before anything is typed",
        );
        // Clear the line.
        app.input(r.tab, ctx_protocol::AppInput::Key { key: "ctrl-u".into(), text: None });
    }));
    steps.push_back(Box::new(|app, r| match find_row(app, r.tab, "ctx-selftest-ok") {
        Some(row) => {
            if let Some((x, y)) = cell_point(app, r.window, r.tab, 3, row) {
                click_at(app, r.window, x, y, 2, 1);
            }
        }
        None => r.check(false, "found the output row to click"),
    }));
    steps.push_back(Box::new(|app, r| {
        app.copy(r.window);
        r.check(
            plat::get_clipboard().as_deref() == Some("ctx-selftest-ok"),
            "double-click selects a word; Copy copies it",
        );
    }));
    steps.push_back(Box::new(|app, r| {
        app.open_find(r.window);
        type_text(app, r.window, "test-ok");
        let n = app.views.get(&r.tab).and_then(|v| v.find.as_ref()).map(|f| f.matches.len()).unwrap_or(0);
        r.check(n >= 2, "find in this tab finds the command and its output");
        key(app, r.window, 53, 0);
        r.check(app.wins.get(&r.window).is_some_and(|w| w.find.is_none()), "Escape closes the find bar");
    }));
    steps.push_back(Box::new(|app, r| {
        plat::set_clipboard("echo pasted-ok");
        app.paste(r.window);
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        r.check(screen_text(app, r.tab).iter().any(|l| l.trim_end() == "pasted-ok"), "paste goes to the program");
        type_text(app, r.window, "seq 1 400");
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        let cols = app.views.get(&r.tab).map(|v| v.columns).unwrap_or(80);
        app.scroll_rows(r.tab, 150, true, cols);
        app.redraw_dirty();
        let v = app.views.get(&r.tab);
        let scrolled = v.is_some_and(|v| matches!(v.pos, ViewPos::At { .. }));
        let shows_history = v.is_some_and(|v| v.drawn.iter().any(|p| matches!(p, Place::History { .. })));
        r.check(scrolled && shows_history, "scrolling back fetches scrollback lines from the server");
        app.scroll_rows(r.tab, 10_000, false, cols);
        r.check(
            app.views.get(&r.tab).is_some_and(|v| v.pos == ViewPos::Live),
            "scrolling down returns to the live screen",
        );
        r.count = tab_count(app, r.window);
        // The + menu, and New Tab from it.
        let plus = app.wins.get(&r.window).map(|w| w.bar.plus);
        if let Some(p) = plus {
            click_at(app, r.window, p.x + 4.0, p.y + 4.0, 1, 1);
        }
        r.check(app.wins.get(&r.window).is_some_and(|w| w.menu.is_some()), "the + button opens its menu");
        enter_menu_first(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        r.check(tab_count(app, r.window) == r.count + 1, "New Tab from the + menu opens a tab in this window");
        let new = app.focused_tab(r.window);
        r.check(new.is_some() && new != Some(r.tab), "the new tab is selected");
        // Click the first tab in the bar: it's selected again.
        let first = app.wins.get(&r.window).and_then(|w| w.bar.tabs.first().copied());
        if let Some((t, rect)) = first {
            click_at(app, r.window, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, 1, 1);
            r.check(app.focused_tab(r.window) == Some(t), "clicking a tab in the bar selects it");
        }
        if let Some(t) = new {
            app.tile(r.window, r.tab, Some(t), crate::layout::Edge::Left);
        }
    }));
    steps.push_back(Box::new(|app, r| {
        let n = app.wins.get(&r.window).map(|w| w.tile_rects.len()).unwrap_or(0);
        r.check(n == 2, "two tabs side by side");
        let sizes: Vec<u16> = app
            .wins
            .get(&r.window)
            .map(|w| w.tile_rects.iter().filter_map(|(t, _)| app.tab_info(*t).map(|i| i.columns)).collect())
            .unwrap_or_default();
        r.check(sizes.len() == 2 && sizes.iter().all(|c| *c < 200), "each tile resized its tab");
        // ⌘⌥← and ⌘⌥→ move the focus between them.
        let ts = tiles(app, r.window);
        app.perform(Action::FocusLeft);
        let left = app.focused_tab(r.window);
        app.perform(Action::FocusRight);
        let right = app.focused_tab(r.window);
        r.check(
            ts.len() == 2 && left == Some(ts[0]) && right == Some(ts[1]),
            &format!("Focus Tile on the Left/Right moves between tiles ({left:?}, {right:?} of {ts:?})"),
        );
        // Some text in the tile without the `seq` output, to select in each.
        let other = tiles(app, r.window).into_iter().find(|t| find_row(app, *t, "400").is_none());
        if let Some(t) = other
            && let Some((x, y)) = cell_point(app, r.window, t, 0, 0)
        {
            click_at(app, r.window, x, y, 1, 1);
            type_text(app, r.window, "printf 'right-%s\\n' a b c d e");
            enter(app, r.window);
        }
    }));
    steps.push_back(Box::new(|app, r| {
        // Drag-select in each of two side-by-side tiles: the selection is in the tile dragged in
        // only (starting one clears the other's), grows with the pointer, and copies what was
        // dragged over.
        let ts = tiles(app, r.window);
        for (first, last) in [("398", "400"), ("right-a", "right-c")] {
            let Some(t) = ts.iter().copied().find(|t| find_row(app, *t, first).is_some()) else {
                r.check(false, &format!("a tile shows {first}"));
                continue;
            };
            let (a, b) = (find_row(app, t, first).unwrap_or(0), find_row(app, t, last).unwrap_or(0));
            let mut steady = true;
            if let Some((x, y)) = cell_point(app, r.window, t, 0, a) {
                app.mouse_down(r.window, x, y, 1, 0, 1);
            }
            for (col, row) in [(1, a), (3, a), (2, a + 1), (5, a + 1), (1, b), (last.len() - 1, b)] {
                let Some((x, y)) = cell_point(app, r.window, t, col, row) else { continue };
                app.mouse_dragged(r.window, x, y, 0, 1);
                let here = app.views.get(&t).and_then(|v| v.selection);
                let elsewhere = ts.iter().any(|o| *o != t && app.views.get(o).is_some_and(|v| v.selection.is_some()));
                let drawn = app.views.get(&t).and_then(|v| v.drawn.get(row).copied());
                steady &= !elsewhere
                    && here
                        .is_some_and(|s| s.anchor.column == 0 && s.head.column == col && Some(s.head.place) == drawn);
            }
            if let Some((x, y)) = cell_point(app, r.window, t, last.len() - 1, b) {
                app.mouse_up(r.window, x, y, 0, 1);
            }
            r.check(steady, &format!("dragging in the tile with {first} selects in that tile only, under the pointer"));
            app.copy(r.window);
            let want = format!("{first}\n{}\n{last}", if first == "398" { "399" } else { "right-b" });
            let got = plat::get_clipboard().unwrap_or_default();
            r.check(got == want, &format!("and copies what it covers ({got:?})"));
        }
        if let Some(t) = app.wins.get(&r.window).and_then(|w| w.tile_rects.first().map(|x| x.0)) {
            r.tab = t;
        }
        r.count = tab_count(app, r.window);
        app.perform(Action::CloseTab);
    }));
    steps.push_back(Box::new(|app, r| {
        r.check(tab_count(app, r.window) + 1 == r.count, "Close Tab closes the focused tab");
        let n = app.wins.get(&r.window).map(|w| w.tile_rects.len()).unwrap_or(0);
        r.check(n == 1, "closing a tiled tab gives its space to the neighbour");
        let t = app.focused_tab(r.window).unwrap_or(r.tab);
        r.tab = t;
        // Double-clicking a tab renames it in place: no dialog, the name selected in a field.
        let rect = app.wins.get(&r.window).and_then(|x| x.bar.tabs.iter().find(|x| x.0 == t)).map(|x| x.1);
        if let Some(rc) = rect {
            app.mouse_down(r.window, rc.x + rc.w / 2.0, rc.y + rc.h / 2.0, 2, 0, 1);
            app.mouse_up(r.window, rc.x + rc.w / 2.0, rc.y + rc.h / 2.0, 0, 1);
        }
        let editing = app
            .wins
            .get(&r.window)
            .is_some_and(|x| x.dialog.is_none() && x.rename.as_ref().is_some_and(|e| e.tab == t));
        r.check(editing, "double-clicking a tab edits its name in the bar, with no dialog");
        type_text(app, r.window, "bad/name");
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        let refused = app
            .wins
            .get(&r.window)
            .and_then(|x| x.rename.as_ref())
            .is_some_and(|e| e.error.is_some() && e.field.text == "bad/name");
        let no_dialog = app.wins.get(&r.window).is_some_and(|x| x.dialog.is_none());
        r.check(refused && no_dialog, "a refused name stays in the field with why, with no dialog");
        // Select it all and type the new name.
        if let Some(e) = app.wins.get_mut(&r.window).and_then(|x| x.rename.as_mut()) {
            e.field = crate::app::ui::Field::with_text("Tab name", &e.field.text);
        }
        type_text(app, r.window, "Self test");
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        let name = app.tab_info(r.tab).and_then(|i| i.name.clone());
        r.check(name.as_deref() == Some("Self test"), "renaming a tab");
        // Its own theme: the server gets that tab's colours.
        app.set_tab_theme(r.tab, Some("forest".into()));
        let bg = app.views.get(&r.tab).and_then(|v| v.look.as_ref().map(|l| l.background));
        r.check(
            bg == Some(crate::theme::load("forest", std::path::Path::new("/"), true).unwrap().background),
            "a tab's own theme is sent to the server",
        );
        // The History button opens History over the terminal.
        let b = app
            .wins
            .get(&r.window)
            .and_then(|w| w.bar.buttons.iter().find(|(b, _)| *b == chrome::Button::History).map(|x| x.1));
        if let Some(b) = b {
            click_at(app, r.window, b.x + b.w / 2.0, b.y + b.h / 2.0, 1, 1);
        }
    }));
    steps.push_back(Box::new(|app, r| {
        let p = app.wins.get(&r.window).and_then(|w| w.panel.as_ref());
        r.check(p.is_some_and(|p| p.kind == Kind::History), "the History button opens History");
        let closed = p.map(|p| p.closed.len()).unwrap_or(0);
        r.check(closed >= 1, "History lists the closed tab");
        r.count = app.list.windows.iter().map(|w| w.tabs.len()).sum();
        if let Some(t) = p.and_then(|p| p.closed.first().map(|c| c.number)) {
            app.reopen(t);
        }
    }));
    steps.push_back(Box::new(|app, r| {
        let total: usize = app.list.windows.iter().map(|w| w.tabs.len()).sum();
        r.check(total > r.count, "Reopen brings a closed tab back");
        app.close_panel(r.window);
        // Another client reads the tab: a badge.
        if let Some(ctx) = plat::install::ctx_program() {
            let _ = std::process::Command::new(&ctx)
                .args(["read", "last", "2", "lines", "in", "tab", &r.tab.to_string()])
                .output();
        }
    }));
    steps.push_back(Box::new(|app, r| {
        r.check(app.touched.contains_key(&r.tab), "another client's read shows a badge on the tab");
        if let Some(t) = app.key_window().and_then(|w| app.focused_tab(w)) {
            r.tab = t;
        }
        r.cols = app.views.get(&r.tab).and_then(|v| v.asked_size).map(|s| s.0).unwrap_or(0);
        app.perform(Action::Bigger);
        app.perform(Action::Bigger);
    }));
    steps.push_back(Box::new(|app, r| {
        let cols = app.views.get(&r.tab).and_then(|v| v.asked_size).map(|s| s.0).unwrap_or(0);
        r.check(cols < r.cols, "⌘+ makes the text bigger (fewer columns)");
        app.perform(Action::ActualSize);
        app.perform(Action::Activity);
    }));
    steps.push_back(Box::new(|app, r| {
        r.check(app.activity.iter().any(|e| e.tab.is_some()), "the Activity panel has what another client did");
        app.open_panel(r.window, Kind::FindAll);
        type_text(app, r.window, "selftest-ok");
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        let found = app
            .wins
            .get(&r.window)
            .and_then(|w| w.panel.as_ref())
            .and_then(|p| p.found.as_ref())
            .map(|f| f.hits.len())
            .unwrap_or(0);
        r.check(found >= 1, "Find in All Tabs finds text in open and saved tabs");
        app.toggle_panel(r.window, Kind::Overview);
        r.check(
            app.wins.get(&r.window).and_then(|w| w.panel.as_ref()).is_some_and(|p| p.kind == Kind::Overview),
            "the Overview opens",
        );
        app.close_panel(r.window);
        // A child tab (a session's terminal, a subagent) for the tree check below.
        if let Some(ctx) = plat::install::ctx_program() {
            let _ = std::process::Command::new(&ctx)
                .args(["open", "tab", "under", "tab", &r.tab.to_string(), "named", "Selftest child"])
                .output();
        }
    }));
    steps.push_back(Box::new(|app, r| {
        let child =
            app.list.windows.iter().flat_map(|w| w.tabs.iter()).find(|t| t.name.as_deref() == Some("Selftest child"));
        r.check(child.is_some_and(|c| c.parent == Some(r.tab)), "a tab opened under another has it as its parent");
        let child = child.map(|c| c.number);
        app.toggle_panel(r.window, Kind::Overview);
        // The child's card sits right of its parent's, in the Overview's tab column.
        let card_x = |app: &mut App, t: u64| {
            let area = app.panel_area(r.window)?;
            app.with_panel_ctx(r.window, |p, ctx| {
                super::panels::layout(p, area, ctx)
                    .iter()
                    .find(|i| i.hit == Some(super::panels::PanelHit::Card(t)))
                    .map(|i| i.rect.x)
            })
            .flatten()
        };
        let (px, cx) = (card_x(app, r.tab), child.and_then(|c| card_x(app, c)));
        r.check(
            matches!((px, cx), (Some(p), Some(c)) if c > p),
            "the Overview draws a child tab under its parent, indented",
        );
        keep_frame(app, r.window, "overview-tree");
        app.close_panel(r.window);
        if let (Some(ctx), Some(c)) = (plat::install::ctx_program(), child) {
            let _ =
                std::process::Command::new(&ctx).args(["close", "tab", &c.to_string(), "without", "asking"]).output();
        }
        // Drag a tab out of the window: it gets a window of its own.
        r.count = app.list.windows.len();
        let first = app.wins.get(&r.window).and_then(|w| w.bar.tabs.first().copied());
        if let Some((_, rect)) = first {
            let (x, y) = (rect.x + 40.0, rect.y + rect.h / 2.0);
            app.mouse_down(r.window, x, y, 1, 0, 1);
            app.mouse_dragged(r.window, x + 20.0, y + 30.0, 0, 1);
            let (cw, ch) = app.wins.get(&r.window).map(|w| plat::content_size(&w.views)).unwrap_or((800.0, 600.0));
            app.mouse_dragged(r.window, cw + 400.0, ch + 300.0, 0, 1);
            app.mouse_up(r.window, cw + 400.0, ch + 300.0, 0, 1);
        }
    }));
    steps.push_back(Box::new(|app, r| {
        r.check(app.list.windows.len() == r.count + 1, "dragging a tab out of the window opens a new window for it");
        let hit = app.chrome_hit(r.window, 2.0, 2.0);
        r.check(matches!(hit, Hit::Bar), "the empty bar is where the window is dragged from");
        // `cat` echoes at once, so this times the terminal, not the shell's line editor.
        type_text(app, r.window, "cat");
        enter(app, r.window);
    }));
    // A password prompt turns on Secure Keyboard Entry, only while CTX.app is active.
    steps.push_back(Box::new(|app, r| {
        r.secure_elsewhere = plat::secure_input_enabled();
        if let Some(win) = app.wins.get(&r.window) {
            plat::show_window(&win.views, true);
        }
        app.window_key(r.window, true);
        app.input(r.tab, ctx_protocol::AppInput::Key { key: "ctrl-c".into(), text: None });
    }));
    steps.push_back(Box::new(|app, r| {
        type_text(app, r.window, "read -s 'pw?Password: '");
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        let on = |app: &App| app.secure_input && (cfg!(not(target_os = "macos")) || plat::secure_input_enabled());
        r.check(on(app), "Secure Keyboard Entry is on at a password prompt");
        app.app_active(false);
        r.check(
            !app.secure_input && (r.secure_elsewhere || !plat::secure_input_enabled()),
            "and off when CTX.app isn't active",
        );
        app.app_active(true);
        r.check(on(app), "and on again when it's active");
        type_text(app, r.window, "hunter2");
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, r| {
        r.check(
            !app.secure_input && (r.secure_elsewhere || !plat::secure_input_enabled()),
            "Secure Keyboard Entry is off once the password has been entered",
        );
        r.check(!screen_text(app, r.tab).iter().any(|l| l.contains("hunter2")), "the password isn't shown");
    }));
    // Selecting in a long scrollback, scrolled back further than the app keeps cached: the view
    // stays where it is and every row stays drawn while the pointer moves.
    steps.push_back(Box::new(|app, r| {
        r.tab = app.focused_tab(r.window).unwrap_or(r.tab);
        type_text(app, r.window, "seq 1 30000");
        enter(app, r.window);
    }));
    steps.push_back(Box::new(|app, _r| app.latencies.clear()));
    steps.push_back(Box::new(|app, r| {
        let cols = app.views.get(&r.tab).map(|v| v.columns).unwrap_or(80);
        for _ in 0..30 {
            app.scroll_rows(r.tab, 300, true, cols);
            app.redraw_dirty();
        }
        let before = app.views.get(&r.tab).map(|v| v.pos);
        let rows = app.views.get(&r.tab).map(|v| v.drawn.len()).unwrap_or(0);
        if rows < 6 {
            r.check(false, &format!("scrolled back, the tab shows its rows ({rows} drawn)"));
            return;
        }
        let mid = rows / 2;
        let mut steady = matches!(before, Some(ViewPos::At { .. }));
        let mut seen = Vec::new();
        if let Some((x, y)) = cell_point(app, r.window, r.tab, 0, mid.saturating_sub(2)) {
            app.mouse_down(r.window, x, y, 1, 0, 1);
        }
        for (col, row) in [(2, mid - 2), (3, mid - 1), (1, mid), (4, mid + 1), (2, mid + 2), (0, mid - 1)] {
            let Some((x, y)) = cell_point(app, r.window, r.tab, col, row) else { continue };
            app.mouse_dragged(r.window, x, y, 0, 1);
            app.redraw_dirty();
            let v = &app.views[&r.tab];
            let blank = v.drawn.iter().any(|p| app.row_at(r.tab, *p).is_none_or(|row| row.text().trim().is_empty()));
            seen.push((v.pos, blank));
            steady &= Some(v.pos) == before && !blank && v.selection.is_some();
        }
        if let Some((x, y)) = cell_point(app, r.window, r.tab, 0, mid - 1) {
            app.mouse_up(r.window, x, y, 0, 1);
        }
        r.check(
            steady,
            &format!("selecting deep in a long scrollback keeps the view and its rows ({before:?} → {seen:?})"),
        );
        app.scroll_rows(r.tab, 1_000_000, false, cols);
    }));
    // Split Down (⇧⌘D): a new tab under this one; Focus Tile Above goes back; closing it leaves one.
    steps.push_back(Box::new(|app, r| {
        r.tab = app.focused_tab(r.window).unwrap_or(r.tab);
        r.count = tab_count(app, r.window);
        app.perform(Action::SplitDown);
    }));
    steps.push_back(Box::new(|app, r| {
        let rects: Vec<(u64, crate::layout::Rect)> =
            app.wins.get(&r.window).map(|w| w.tile_rects.clone()).unwrap_or_default();
        let new = app.focused_tab(r.window);
        let stacked = rects.len() == 2
            && rects[0].0 == r.tab
            && Some(rects[1].0) == new
            && rects[1].1.y > rects[0].1.y
            && (rects[1].1.x - rects[0].1.x).abs() < 1.0;
        r.check(stacked && tab_count(app, r.window) == r.count + 1, "Split Down opens a tab below this one, focused");
        app.perform(Action::FocusUp);
        r.check(app.focused_tab(r.window) == Some(r.tab), "Focus Tile Above goes back to it");
        if let Some(t) = new {
            app.close_tab(t, true);
        }
    }));
    steps.push_back(Box::new(|app, r| {
        let n = app.wins.get(&r.window).map(|w| w.tile_rects.len()).unwrap_or(0);
        r.check(n == 1 && app.focused_tab(r.window) == Some(r.tab), "closing the split leaves the tab whole");
    }));
    steps.push_back(Box::new(|app, _r| app.latencies.clear()));
    // Keystroke to pixels: type characters one at a time and time each echo being drawn.
    for i in 0..30 {
        steps.push_back(Box::new(move |app, r| {
            let c = (b'a' + (i % 26) as u8) as char;
            type_text(app, r.window, &c.to_string());
        }));
    }
    steps.push_back(Box::new(|app, r| {
        let mut l = app.latencies.clone();
        l.sort();
        if l.is_empty() {
            r.check(false, "keystroke latency was measured");
            return;
        }
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        let median = ms(l[l.len() / 2]);
        let p95 = ms(l[(l.len() * 95 / 100).min(l.len() - 1)]);
        println!("keystroke to pixels: median {median:.2} ms, 95th percentile {p95:.2} ms ({} keys)", l.len());
        r.check(l.len() >= 20, "keystroke latency was measured");
        if let Some(t) = app.focused_tab(r.window) {
            app.input(t, ctx_protocol::AppInput::Key { key: "ctrl-c".into(), text: None });
        }
    }));
    // Banners: one at a time under the bar, never a dialog; answering shows the next.
    steps.push_back(Box::new(|app, r| {
        let w = r.window;
        let top = |app: &App| app.wins.get(&w).map(|x| x.term_rect.y).unwrap_or(0.0);
        let bare = top(app);
        let answer = std::rc::Rc::new(std::cell::Cell::new(None));
        let heard = answer.clone();
        app.alert("There's a problem in the config file", "line 3: no such setting");
        app.ask("Close this tab?", "It's running sleep.", "Close", "Cancel", move |_, yes| heard.set(Some(yes)));
        r.check(app.wins.get(&w).is_some_and(|x| x.dialog.is_none()), "alerts and questions are banners, not dialogs");
        r.check(
            app.banners.len() == 2 && (top(app) - bare - chrome::STRIP_H).abs() < 0.5,
            "two banners take one strip: they show one at a time",
        );
        app.answer_banner(None);
        r.check(
            app.banners.front().is_some_and(|b| b.text.starts_with("Close this tab")),
            "closing one shows the next",
        );
        // Its first button, clicked where it's drawn.
        let (cw, y) = app
            .wins
            .get(&w)
            .map(|x| (x.bar.buttons.last().map(|b| b.1.x + b.1.w + 6.0).unwrap_or(800.0), x.bar.height))
            .unwrap_or((800.0, 40.0));
        let l = super::banner::layout(cw, y, &["Close".into(), "Cancel".into()]);
        click_at(app, w, l.buttons[0].x + 4.0, l.buttons[0].y + 4.0, 1, 1);
        r.check(answer.get() == Some(true) && app.banners.is_empty(), "clicking its button answers it");
        r.check((top(app) - bare).abs() < 0.5, "and with none left, the strip goes");
    }));
    // A problem goes ahead of an offer that's showing; the offer waits and comes back after.
    steps.push_back(Box::new(|app, r| {
        app.banner("An offer nobody has answered", &["Do It"], false, |_, _| {});
        app.alert("Lost the ctx server", "it stopped");
        r.check(
            app.banners.front().is_some_and(|b| b.text.starts_with("Lost the ctx server")),
            "a problem shows ahead of an offer",
        );
        app.answer_banner(None);
        r.check(
            app.banners.front().is_some_and(|b| b.text.starts_with("An offer")),
            "and the offer comes back after it",
        );
        app.answer_banner(None);
        r.check(app.banners.is_empty(), "and goes when it's answered");
    }));
    // The Agents window: closing it only hides it; its tabs keep running, and nothing asks.
    steps.push_back(Box::new(|_, r| {
        // An agent opens a tab, as an agent's hook does: the server makes the Agents window.
        let ctx = std::env::var("CTX_BIN").unwrap_or_else(|_| "ctx".into());
        let agent = |args: &[&str]| {
            std::process::Command::new(&ctx)
                .args(args)
                .env("CTX_AGENT_NAME", "selftest agent")
                .output()
                .is_ok_and(|o| o.status.success())
        };
        let ok = agent(&["open", "tab", "named", "Agent busy"])
            && agent(&["run", "in", "Agent busy", "sleep 30", "without", "waiting"]);
        r.check(ok, "an agent's ctx opens a tab and runs something in it");
    }));
    steps.push_back(Box::new(|_, _| {}));
    steps.push_back(Box::new(|app, r| {
        let Some(a) = app.agent_window() else { return r.check(false, "an Agents window was opened") };
        app.open_win(a);
    }));
    steps.push_back(Box::new(|_, _| {}));
    steps.push_back(Box::new(|app, r| {
        let Some(a) = app.agent_window() else { return r.check(false, "an Agents window was opened") };
        app.close_window(a, false);
        r.check(
            !app.wins.contains_key(&a) && app.banners.is_empty() && !app.state.agent_window_shown,
            "closing the Agents window hides it, without asking",
        );
    }));
    steps.push_back(Box::new(|_, _| {}));
    steps.push_back(Box::new(|app, r| {
        let a = app.agent_window();
        let busy = app
            .list
            .windows
            .iter()
            .find(|w| Some(w.number) == a)
            .is_some_and(|w| w.tabs.iter().any(|t| t.state == "busy"));
        r.check(busy, "and its tabs keep running");
    }));
    // Agents: the panel lists agents and edits an agent's instructions. (The throwaway server has
    // no agents' accounts, so the test gives the panel one whose home is a folder of ours.)
    steps.push_back(Box::new(|app, r| {
        app.perform(Action::Agents);
        let open = app.wins.get(&r.window).and_then(|w| w.panel.as_ref()).is_some_and(|p| p.kind == Kind::Agents);
        r.check(open, "Shell ▸ Agents opens the Agents panel");
    }));
    steps.push_back(Box::new(|app, r| {
        let home = std::env::temp_dir().join(format!("ctx-selftest-agent-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&home);
        let _ = std::fs::write(home.join("CLAUDE.md"), "# Selftest\n- one");
        app.agents.list = vec![super::agents::Agent {
            name: "selftest".into(),
            full_name: "Self test".into(),
            home: home.display().to_string(),
            colour: Some("teal".into()),
            home_access: vec![("you".into(), "read and write".into()), ("foreman".into(), "read and write".into())],
            grants: vec![("/tmp/shared".into(), false, true)],
            limits: Some((8192, 200, true)),
            spaces: vec!["job-search".into()],
            ..Default::default()
        }];
        app.agents.at = Some(std::time::Instant::now());
        let hit = app.panel_hit_center(r.window, super::panels::PanelHit::Agent(0));
        match hit {
            Some((x, y)) => click_at(app, r.window, x, y, 1, 1),
            None => r.check(false, "the agent is listed"),
        }
        let chosen = app.wins.get(&r.window).and_then(|w| w.panel.as_ref()).and_then(|p| p.agent.clone());
        r.check(chosen.as_deref() == Some("selftest"), "clicking an agent shows it");
    }));
    steps.push_back(Box::new(|app, r| {
        keep_frame(app, r.window, "agents");
        // Scroll the details to the end: the last buttons come into view.
        let remove = super::panels::PanelHit::Act(super::panels::AgentAct::Remove);
        let Some((x, y)) =
            app.panel_hit_center(r.window, super::panels::PanelHit::Act(super::panels::AgentAct::OpenTab))
        else {
            return r.check(false, "the details are shown");
        };
        app.scroll_event(r.window, x, y, 0.0, -2000.0, true, 0);
        let area = app.panel_area(r.window).unwrap_or(crate::layout::Rect::new(0.0, 0.0, 0.0, 0.0));
        let shown = app.panel_hit_center(r.window, remove).is_some_and(|(_, ry)| ry < area.y + area.h);
        r.check(shown, "an agent's details scroll to their last buttons");
        keep_frame(app, r.window, "agents-end");
        app.scroll_event(r.window, x, y, 0.0, 2000.0, true, 0);
        let edit = super::panels::PanelHit::Act(super::panels::AgentAct::Edit(0));
        if let Some((x, y)) = app.panel_hit_center(r.window, edit) {
            click_at(app, r.window, x, y, 1, 1);
        }
        let text =
            app.wins.get(&r.window).and_then(|w| w.panel.as_ref()).and_then(|p| p.editor.as_ref()).map(|e| e.text());
        r.check(text.as_deref() == Some("# Selftest\n- one"), "Edit CLAUDE.md opens it in the editor");
        // To the end, a new list item, typed.
        key(app, r.window, 125, 0); // down
        key(app, r.window, 119, 0); // end
        enter(app, r.window);
        type_text(app, r.window, "two");
    }));
    steps.push_back(Box::new(|app, r| {
        keep_frame(app, r.window, "agents-editor");
        let e = app.wins.get(&r.window).and_then(|w| w.panel.as_ref()).and_then(|p| p.editor.as_ref());
        let (text, path) = e.map(|e| (e.text(), e.path.clone())).unwrap_or_default();
        r.check(
            text == "# Selftest\n- one\n- two",
            &format!("typing edits the instructions (and keeps the list going): {text:?}"),
        );
        let save = super::panels::PanelHit::Act(super::panels::AgentAct::Save);
        if let Some((x, y)) = app.panel_hit_center(r.window, save) {
            click_at(app, r.window, x, y, 1, 1);
        }
        r.check(
            std::fs::read_to_string(&path).ok().as_deref() == Some("# Selftest\n- one\n- two"),
            "Save writes the file",
        );
    }));
    steps.push_back(Box::new(|app, r| {
        key(app, r.window, 53, 0); // escape: leave the editor
        let editing = app.wins.get(&r.window).and_then(|w| w.panel.as_ref()).is_some_and(|p| p.editor.is_some());
        r.check(!editing, "Escape closes a saved editor");
        if let Some(p) = app.agents.list.first() {
            let _ = std::fs::remove_dir_all(&p.home);
        }
        app.close_panel(r.window);
    }));
    // The bar's switch button: a menu of agents that switches the tab you're in.
    steps.push_back(Box::new(|app, r| {
        let w = r.window;
        app.agents.list = vec![super::agents::Agent { name: "selftest".into(), ..Default::default() }];
        app.agents.at = Some(std::time::Instant::now());
        let button =
            app.wins.get(&w).and_then(|x| x.bar.buttons.iter().find(|b| b.0 == chrome::Button::Switch)).map(|b| b.1);
        let Some(b) = button else { return r.check(false, "the bar has a switch button") };
        click_at(app, w, b.x + b.w / 2.0, b.y + b.h / 2.0, 1, 1);
        let menu = app.wins.get(&w).and_then(|x| x.menu.as_ref());
        let tab = app.focused_tab(w).unwrap_or(0);
        let switches = menu.is_some_and(|m| {
            m.items.iter().any(|i| i.action == Some(MenuAction::SwitchTab { tab, agent: "selftest".into() }))
        });
        r.check(switches, "the switch button lists agents that switch the tab you're in");
        if let Some(x) = app.wins.get_mut(&w) {
            x.menu = None;
        }
    }));
    // Opened before the agents have loaded: it fills in when they arrive, without reopening.
    steps.push_back(Box::new(|app, r| {
        let w = r.window;
        app.agents = Default::default();
        let button =
            app.wins.get(&w).and_then(|x| x.bar.buttons.iter().find(|b| b.0 == chrome::Button::Switch)).map(|b| b.1);
        let Some(b) = button else { return r.check(false, "the bar has a switch button") };
        click_at(app, w, b.x + b.w / 2.0, b.y + b.h / 2.0, 1, 1);
        let loading = app
            .wins
            .get(&w)
            .and_then(|x| x.menu.as_ref())
            .is_some_and(|m| m.items.iter().any(|i| i.label == "Loading agents…"));
        r.check(loading, "the switch menu says it's loading agents while they load");
    }));
    steps.push_back(Box::new(|app, r| {
        let w = r.window;
        let labels: Vec<String> = app
            .wins
            .get(&w)
            .and_then(|x| x.menu.as_ref())
            .map(|m| m.items.iter().map(|i| i.label.clone()).collect())
            .unwrap_or_default();
        let filled = !labels.is_empty()
            && !labels.iter().any(|l| l == "Loading agents…")
            && labels.len() == 1 + app.agents.list.len().max(1);
        r.check(filled, &format!("the open switch menu fills in when the agents arrive: {labels:?}"));
        keep_frame(app, w, "switch-menu");
        if let Some(x) = app.wins.get_mut(&w) {
            x.menu = None;
        }
    }));
    // A panel isn't the tab it opened over: that tab's click goes back to it.
    steps.push_back(Box::new(|app, r| {
        let w = r.window;
        let Some(t) = app.focused_tab(w) else { return r.check(false, "a tab is focused") };
        app.state.tab_themes.insert(t, "jet".into());
        // In view, to be clicked (earlier steps may have scrolled the bar away from it).
        app.select_tab(w, t);
        app.layout(w);
        let button =
            app.wins.get(&w).and_then(|x| x.bar.buttons.iter().find(|b| b.0 == chrome::Button::Overview)).map(|b| b.1);
        if let Some(b) = button {
            click_at(app, w, b.x + b.w / 2.0, b.y + b.h / 2.0, 1, 1);
        }
        let open = app.wins.get(&w).and_then(|x| x.panel.as_ref()).is_some_and(|p| p.kind == Kind::Overview);
        r.check(open, "the Overview button opens Overview");
        let base = crate::app::ui::colors(&app.theme(None)).bar;
        let own = crate::app::ui::colors(&app.tab_theme(t)).bar;
        let now = app.chrome_colors(w).bar;
        r.check(now == base && now != own, "a panel takes the base theme, not its tab's");
        let rect = app.wins.get(&w).and_then(|x| x.bar.tabs.iter().find(|x| x.0 == t)).map(|x| x.1);
        if let Some(rc) = rect {
            click_at(app, w, rc.x + rc.w / 2.0, rc.y + rc.h / 2.0, 1, 1);
        }
        let closed = app.wins.get(&w).is_some_and(|x| x.panel.is_none());
        r.check(closed && app.focused_tab(w) == Some(t), "clicking the tab the panel opened over goes back to it");
    }));
    // More tabs than fit: the bar scrolls all the way to either end, whichever tab is selected.
    steps.push_back(Box::new(|app, r| {
        for _ in 0..24 {
            app.new_tab(r.window);
        }
    }));
    steps.push_back(Box::new(|_, _| {}));
    steps.push_back(Box::new(|app, r| {
        let w = r.window;
        let bar = |app: &App| app.wins.get(&w).map(|w| w.bar.clone());
        let Some(b) = bar(app).filter(|b| b.right.is_some()) else {
            r.check(false, "24 more tabs overflow the bar");
            return;
        };
        let (first, last) = (b.tabs[0].0, b.tabs[b.tabs.len() - 1].0);
        let click = |app: &mut App, c: Option<crate::layout::Rect>| {
            for _ in 0..60 {
                if let Some(c) = c {
                    click_at(app, w, c.x + c.w / 2.0, c.y + c.h / 2.0, 1, 1);
                }
            }
        };
        let fits = |b: &chrome::BarLayout, t: u64| {
            b.tabs
                .iter()
                .find(|x| x.0 == t)
                .is_some_and(|(_, x)| x.x >= b.strip.x - 0.5 && x.x + x.w <= b.strip.x + b.strip.w + 0.5)
        };
        app.select_tab(w, first);
        click(app, b.right);
        let after = bar(app).unwrap();
        r.check(fits(&after, last) && !fits(&after, first), "with the first tab selected, the bar scrolls to the last");
        app.select_tab(w, last);
        click(app, b.left);
        let after = bar(app).unwrap();
        r.check(fits(&after, first) && !fits(&after, last), "with the last tab selected, the bar scrolls to the first");
    }));
    // The memory ladder (only with CTX_APP_COUNTS, when something outside measures memory): busy
    // tabs one at a time, then busy windows, each left to settle, so memory can be read against
    // the number of tabs and windows. Busy: 30,000 lines of scrollback, then a line every 0.1 s.
    if std::env::var_os("CTX_APP_COUNTS").is_some() {
        const BUSY: &str = "seq 1 30000; while :; do date; sleep 0.1; done";
        fn ctx(args: &[&str]) {
            if let Some(ctx) = plat::install::ctx_program() {
                let _ = std::process::Command::new(&ctx).args(args).output();
            }
        }
        steps.push_back(Box::new(|_, r| r.phase = "ladder"));
        for i in 0..10 {
            steps.push_back(Box::new(move |_, r| {
                let name = format!("Busy {i}");
                ctx(&["open", "tab", "in", "window", &r.window.to_string(), "named", &name]);
                ctx(&["run", "in", &name, BUSY, "without", "waiting"]);
            }));
            steps.push_back(Box::new(|_, _| {}));
        }
        for i in 0..3 {
            steps.push_back(Box::new(move |_, _| ctx(&["open", "window", "named", &format!("Busy window {i}")])));
            steps.push_back(Box::new(move |app, _| {
                let w = app.list.windows.iter().find(|w| w.name.as_deref() == Some(&format!("Busy window {i}")));
                if let Some(t) = w.and_then(|w| w.tabs.first()) {
                    ctx(&["run", "in", &t.number.to_string(), BUSY, "without", "waiting"]);
                }
            }));
            steps.push_back(Box::new(|_, _| {}));
        }
        steps.push_back(Box::new(|app, r| {
            let tabs: usize = app.list.windows.iter().map(|w| w.tabs.len()).sum();
            r.check(tabs >= 10, &format!("the memory ladder opened its tabs and windows ({tabs} tabs)"));
            r.phase = "test";
        }));
    }
    // With CTX_APP_SELFTEST_AGENT=<one of your agents>: choosing it from the switch menu really
    // switches the tab (an agent's tab opens in its place and the idle tab closes). Opt-in, as
    // it needs a real agent account and ctx's helper.
    if let Some(agent) = std::env::var("CTX_APP_SELFTEST_AGENT").ok().filter(|a| !a.is_empty()) {
        steps.push_back(Box::new(|app, r| {
            let w = r.window;
            app.refresh_agents(true);
            let Some(t) = app.focused_tab(w) else { return r.check(false, "a tab is focused") };
            let at = app.list.windows.iter().find_map(|x| x.tabs.iter().position(|x| x.number == t));
            r.switched = at.map(|i| (t, i));
            let button = app
                .wins
                .get(&w)
                .and_then(|x| x.bar.buttons.iter().find(|b| b.0 == chrome::Button::Switch))
                .map(|b| b.1);
            if let Some(b) = button {
                click_at(app, w, b.x + b.w / 2.0, b.y + b.h / 2.0, 1, 1);
            }
        }));
        steps.push_back(Box::new(move |app, r| {
            let w = r.window;
            let item = app.wins.get(&w).and_then(|x| x.menu.as_ref()).and_then(|m| {
                m.items.iter().find_map(|i| match &i.action {
                    Some(a @ MenuAction::SwitchTab { agent: name, .. }) if *name == agent => Some(a.clone()),
                    _ => None,
                })
            });
            let Some(action) = item else { return r.check(false, "the switch menu offers CTX_APP_SELFTEST_AGENT") };
            if let Some(x) = app.wins.get_mut(&w) {
                x.menu = None;
            }
            app.menu_chose(w, action);
        }));
        steps.push_back(Box::new(|_, _| {}));
        steps.push_back(Box::new(|_, _| {}));
        steps.push_back(Box::new(|app, r| {
            let Some((t, i)) = r.switched else { return r.check(false, "a tab was switched") };
            let name = std::env::var("CTX_APP_SELFTEST_AGENT").unwrap_or_default();
            let win =
                app.list.windows.iter().find(|x| x.tabs.iter().any(|x| x.owner.as_deref() == Some(name.as_str())));
            let placed = win.and_then(|x| x.tabs.get(i)).is_some_and(|x| x.owner.as_deref() == Some(name.as_str()));
            let gone = !app.list.windows.iter().any(|x| x.tabs.iter().any(|x| x.number == t));
            r.check(placed && gone, &format!("choosing {name} switches the tab in place, and the idle tab closes"));
        }));
    }
    run(steps, Report::default());
}

/// Choose the highlighted (or first) item of the open menu with Return.
fn enter_menu_first(app: &mut App, w: u64) {
    if let Some(m) = app.wins.get_mut(&w).and_then(|x| x.menu.as_mut())
        && m.hover.is_none()
    {
        m.step(true);
    }
    enter(app, w);
}
