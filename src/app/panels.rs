//! Panels drawn over a window's terminal area (no extra windows, so no extra pixel buffers):
//! History (closed tabs, their saved commands and output, with Reopen), Activity (what other
//! programs did), Find in All Tabs, and the Overview (every window, its tabs and what runs in
//! them, as a tree you can rearrange by dragging).
//!
//! Agents lists agents' accounts, what each may reach, and edits their instructions; every change
//! there is a `ctx` sentence.
//!
//! A panel is laid out as a list of [`Item`]s (a rectangle, how to draw it, and what clicking it
//! does), so drawing and hit-testing can't disagree.

use super::chrome::{ChromeFonts, Status};
use super::ui::{self, Colors, Field};
use crate::layout::Rect;
use crate::render::{Canvas, Fonts, PathOp, Rgb, TileFrame, Trunc, mix};
use crate::text::Row;
use ctx_protocol::*;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    History,
    Activity,
    FindAll,
    Overview,
    Agents,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Kind::History => "History",
            Kind::Activity => "Activity",
            Kind::FindAll => "Find in All Tabs",
            Kind::Overview => "Overview",
            Kind::Agents => "Agents",
        }
    }
}

/// Who opened a closed tab, for History's filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Anyone,
    You,
    Agents,
}

/// How long ago, for History's filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Any,
    Today,
    Week,
    Month,
}

/// What clicking part of a panel does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PanelHit {
    Close,
    Field,
    Who(Who),
    When(When),
    /// A closed tab in History's list.
    Closed(u64),
    Reopen(u64),
    /// An open tab (Activity, Find, Overview): show it.
    Tab(u64),
    /// One of Find's results.
    Found(usize),
    /// An Overview tab card: show it, or drag it.
    Card(u64),
    /// An Overview window card (a drop target).
    Window(u64),
    /// The Overview's "new window" drop target.
    NewWindow,
    /// An agent in the Agents list.
    Agent(usize),
    /// A button in an agent's details.
    Act(AgentAct),
}

/// What an Agents button does (each becomes a `ctx` sentence, or opens the editor).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentAct {
    OpenTab,
    /// Edit CLAUDE.md (0) or AGENTS.md (1).
    Edit(u8),
    Share,
    Administer,
    Memory,
    Processes,
    LowPriority,
    NoLimits,
    Reset,
    Remove,
    /// Take away an entry on its home (index into `home_access`).
    Forbid(usize),
    /// Take back a grant (index into `grants`).
    TakeBack(usize),
    /// Add it to a space (asks which).
    JoinSpace,
    /// Take it out of a space (index into `spaces`).
    LeaveSpace(usize),
    Save,
    CloseEditor,
    /// The editing area: place the caret.
    Text,
}

/// One panel's state.
pub struct Panel {
    pub kind: Kind,
    pub field: Field,
    /// Scroll offsets in points: the main list, and History's viewer.
    pub scroll: [f64; 2],
    pub hover: Option<PanelHit>,
    pub closed: Vec<ClosedTab>,
    pub selected: Option<u64>,
    /// The selected closed tab's saved output, as terminal rows.
    pub records: Option<(u64, Vec<Row>)>,
    pub who: Who,
    pub when: When,
    pub found: Option<FindResults>,
    pub searching: bool,
    /// A card being dragged in the Overview: tab, pointer (points).
    pub drag: Option<(u64, f64, f64, bool)>,
    /// The agent shown in Agents.
    pub agent: Option<String>,
    /// An agent's instructions being edited.
    pub editor: Option<super::editor::Editor>,
}

impl Panel {
    pub fn new(kind: Kind) -> Panel {
        let placeholder = match kind {
            Kind::History => "Filter by name, folder, who opened it, or date",
            Kind::FindAll => "Text to find in open and saved tabs, then Return",
            Kind::Activity => "Filter",
            Kind::Overview => "Filter tabs",
            Kind::Agents => "Filter, or a new agent's name and Return",
        };
        Panel {
            kind,
            field: Field::new(placeholder),
            scroll: [0.0; 2],
            hover: None,
            closed: Vec::new(),
            selected: None,
            records: None,
            who: Who::Anyone,
            when: When::Any,
            found: None,
            searching: false,
            drag: None,
            agent: None,
            editor: None,
        }
    }

    /// Closed tabs that pass History's filters, newest first.
    pub fn visible_closed(&self) -> Vec<&ClosedTab> {
        let words: Vec<String> = self.field.text.to_lowercase().split_whitespace().map(str::to_string).collect();
        let now = ctx_protocol::time::now_ms();
        self.closed
            .iter()
            .filter(|t| match self.who {
                Who::Anyone => true,
                Who::You => t.opened_by == "you",
                Who::Agents => t.opened_by != "you",
            })
            .filter(|t| {
                let age = ctx_protocol::time::parse_iso(&t.closed_at).map(|ms| now - ms).unwrap_or(0);
                let day = 86_400_000;
                match self.when {
                    When::Any => true,
                    When::Today => age < day,
                    When::Week => age < 7 * day,
                    When::Month => age < 30 * day,
                }
            })
            .filter(|t| history_matches(t, &words))
            .collect()
    }
}

/// Whether a closed tab matches every word of History's filter. A number matches the tab's
/// number or part of its date (`tab 6`, `2026-10`), not any digit in a timestamp.
fn history_matches(t: &ClosedTab, words: &[String]) -> bool {
    let text = format!("{} {} {} tab", t.name.clone().unwrap_or_default(), t.folder, t.opened_by).to_lowercase();
    let date = t.closed_at.get(..10).unwrap_or("");
    words.iter().all(|w| {
        if w.chars().all(|c| c.is_ascii_digit()) {
            w.parse::<u64>().is_ok_and(|n| n == t.number) || date.split('-').any(|p| p == w)
        } else if w.contains('-') && w.chars().all(|c| c.is_ascii_digit() || c == '-') {
            date.starts_with(w.as_str())
        } else {
            text.contains(w.as_str())
        }
    })
}

/// "12s ago", "3m ago", "2h ago", or a date.
pub fn ago(iso: &str) -> String {
    let Some(ms) = ctx_protocol::time::parse_iso(iso) else { return iso.to_string() };
    let s = ((ctx_protocol::time::now_ms() - ms) / 1000).max(0);
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => iso.get(..10).unwrap_or(iso).to_string(),
    }
}

/// A saved tab's commands and output as terminal rows, coloured as they were.
pub fn record_rows(rec: &CommandOutputs, palette: &[[u8; 3]; 256]) -> Vec<Row> {
    let mut rows = Vec::new();
    let bold = CellStyle { flags: 1, ..Default::default() };
    if rec.commands.is_empty() {
        rows.push(Row {
            runs: vec![StyledRun {
                text: "No commands were saved for this tab.".into(),
                style: CellStyle { flags: 4, ..Default::default() },
                cells: Vec::new(),
            }],
            wraps: false,
            event: false,
            links: Vec::new(),
        });
    }
    for c in &rec.commands {
        let by = if c.ran_by == "you" { String::new() } else { format!("  (ran by {})", c.ran_by) };
        let status = match c.exit_status {
            Some(0) | None => String::new(),
            Some(n) => format!("  [exit {n}]"),
        };
        rows.push(Row {
            runs: vec![StyledRun {
                text: format!("{} {}{by}{status}", c.location, c.command),
                style: bold,
                cells: Vec::new(),
            }],
            wraps: false,
            event: false,
            links: Vec::new(),
        });
        let events: Vec<u64> = c.events.iter().map(|e| e.line).collect();
        for (i, line) in c.output.iter().enumerate() {
            rows.push(Row {
                runs: ctx_protocol::sgr::runs(line, palette),
                wraps: false,
                event: events.contains(&(i as u64)),
                links: Vec::new(),
            });
        }
        rows.push(Row::default());
    }
    rows
}

// ---------------------------------------------------------------------------------------------
// Layout as items
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Font {
    Title,
    Label,
    Bold,
    Small,
}

pub enum Op {
    Fill {
        c: Rgb,
        a: f64,
        radius: f64,
    },
    Text {
        font: Font,
        s: String,
        c: Rgb,
        trunc: Trunc,
    },
    Field,
    Stroke {
        path: Vec<PathOp>,
        w: f64,
        c: Rgb,
    },
    /// Terminal rows (History's viewer, the instructions editor), drawn as the terminal draws
    /// them, with a caret (column, row) when editing.
    Mono {
        rows: Vec<Row>,
        fg: Rgb,
        bg: Rgb,
        cursor: Option<(usize, usize)>,
    },
    Clip(Option<Rect>),
}

pub struct Item {
    pub rect: Rect,
    pub op: Op,
    pub hit: Option<PanelHit>,
}

/// What a panel needs from the app to lay itself out.
pub struct Ctx<'a> {
    pub list: &'a TabList,
    pub activity: &'a VecDeque<ActivityEntry>,
    pub statuses: &'a HashMap<u64, Status>,
    /// A tab's theme background.
    pub tab_bg: &'a dyn Fn(u64) -> Rgb,
    pub label: &'a dyn Fn(&TabInfo) -> (String, String),
    pub fonts: &'a ChromeFonts,
    pub mono: Rc<Fonts>,
    pub col: &'a Colors,
    pub scale: f64,
    pub focused_field: bool,
    pub agent_window: Option<u64>,
    /// What runs in each tab (the Overview's third column).
    pub processes: &'a HashMap<u64, Vec<ProcessInfo>>,
    /// Agents' accounts (the Agents panel) and each one's colour.
    pub agents: &'a [super::agents::Agent],
    pub agent_colour: &'a dyn Fn(&str) -> Rgb,
}

/// The rows a tab takes in the Overview: one per process under its shell (at least one).
fn process_rows(ctx: &Ctx, tab: u64) -> usize {
    ctx.processes.get(&tab).map(|v| v.iter().filter(|p| p.depth > 0).count()).unwrap_or(0).max(1)
}

const PROC_H: f64 = 30.0;
/// How far a child tab's card sits right of its parent's in the Overview.
const TREE_INDENT: f64 = 22.0;

fn fill(items: &mut Vec<Item>, r: Rect, c: Rgb, radius: f64) {
    items.push(Item { rect: r, op: Op::Fill { c, a: 1.0, radius }, hit: None });
}

fn text(items: &mut Vec<Item>, r: Rect, font: Font, s: impl Into<String>, c: Rgb) {
    items.push(Item { rect: r, op: Op::Text { font, s: s.into(), c, trunc: Trunc::Tail }, hit: None });
}

fn hit(items: &mut Vec<Item>, r: Rect, h: PanelHit) {
    items.push(Item { rect: r, op: Op::Clip(None), hit: Some(h) });
}

#[allow(clippy::too_many_arguments)]
fn chip(items: &mut Vec<Item>, ctx: &Ctx, x: f64, y: f64, label: &str, on: bool, hover: bool, h: PanelHit) -> f64 {
    let w = ctx.fonts.small.measure(label) / ctx.scale + 18.0;
    let r = Rect::new(x, y, w, 22.0);
    let bg = if on {
        mix(ctx.col.accent, ctx.col.panel, 0.25)
    } else if hover {
        ctx.col.hover
    } else {
        ctx.col.field
    };
    fill(items, r, bg, 11.0);
    text(
        items,
        Rect::new(x + 9.0, y + 3.0, w - 14.0, 16.0),
        Font::Small,
        label,
        if on { [255, 255, 255] } else { ctx.col.text },
    );
    hit(items, r, h);
    w
}

/// Lay out a panel over `area` (points).
pub fn layout(p: &Panel, area: Rect, ctx: &Ctx) -> Vec<Item> {
    let mut items = Vec::new();
    let col = ctx.col;
    fill(&mut items, area, col.panel, 0.0);
    // Header: title, field, close.
    let hy = area.y + 10.0;
    text(&mut items, Rect::new(area.x + 16.0, hy + 3.0, 200.0, 22.0), Font::Title, p.kind.title(), col.text);
    let close = Rect::new(area.x + area.w - 40.0, hy, 28.0, 28.0);
    if p.hover == Some(PanelHit::Close) {
        fill(&mut items, close, col.hover, 7.0);
    }
    let (cx, cy, a) = (close.x + 14.0, close.y + 14.0, 5.0);
    items.push(Item {
        rect: close,
        op: Op::Stroke {
            path: vec![
                PathOp::Move(cx - a, cy - a),
                PathOp::Line(cx + a, cy + a),
                PathOp::Move(cx + a, cy - a),
                PathOp::Line(cx - a, cy + a),
            ],
            w: 1.5,
            c: col.dim,
        },
        hit: Some(PanelHit::Close),
    });
    let title_w = ctx.fonts.title.measure(p.kind.title()) / ctx.scale;
    let fx = area.x + 16.0 + title_w + 20.0;
    let fw = (close.x - 12.0 - fx).min(460.0);
    if p.kind != Kind::Activity && fw > 80.0 {
        let r = Rect::new(fx, hy, fw, 28.0);
        items.push(Item { rect: r, op: Op::Field, hit: Some(PanelHit::Field) });
    }
    let top = hy + 40.0;
    fill(&mut items, Rect::new(area.x, top, area.w, 1.0), col.line, 0.0);
    let body = Rect::new(area.x, top + 1.0, area.w, (area.y + area.h - top - 1.0).max(0.0));
    match p.kind {
        Kind::History => history(&mut items, p, body, ctx),
        Kind::Activity => activity(&mut items, p, body, ctx),
        Kind::FindAll => find_all(&mut items, p, body, ctx),
        Kind::Overview => overview(&mut items, p, body, ctx),
        Kind::Agents => agents(&mut items, p, body, ctx),
    }
    items
}

/// Agents that pass the field's filter.
pub fn visible_agents<'a>(p: &Panel, ctx: &'a Ctx) -> Vec<(usize, &'a super::agents::Agent)> {
    let f = p.field.text.trim().to_lowercase();
    ctx.agents
        .iter()
        .enumerate()
        .filter(|(_, a)| f.is_empty() || a.name.contains(&f) || a.full_name.to_lowercase().contains(&f))
        .collect()
}

/// The editor's text area within the panel body (for clicks and scrolling).
pub fn editor_area(body: Rect) -> Rect {
    let lw = list_width(body);
    let x = body.x + lw + 1.0;
    Rect::new(x + 8.0, body.y + 52.0, body.w - lw - 17.0, (body.h - 60.0).max(0.0))
}

/// The body under a panel's header.
pub fn body_of(area: Rect) -> Rect {
    let top = area.y + 10.0 + 40.0;
    Rect::new(area.x, top + 1.0, area.w, (area.y + area.h - top - 1.0).max(0.0))
}

/// A button: filled with the accent when `strong`.
#[allow(clippy::too_many_arguments)]
fn button(
    items: &mut Vec<Item>,
    ctx: &Ctx,
    x: f64,
    y: f64,
    label: &str,
    strong: bool,
    hover: bool,
    h: PanelHit,
) -> f64 {
    let w = ctx.fonts.small.measure(label) / ctx.scale + 20.0;
    let r = Rect::new(x, y, w, 24.0);
    let bg = match (strong, hover) {
        (true, false) => ctx.col.accent,
        (true, true) => mix(ctx.col.accent, [255, 255, 255], 0.15),
        (false, true) => ctx.col.hover,
        (false, false) => ctx.col.field,
    };
    fill(items, r, bg, 6.0);
    text(
        items,
        Rect::new(x + 10.0, y + 4.0, w - 14.0, 16.0),
        Font::Small,
        label,
        if strong { [255, 255, 255] } else { ctx.col.text },
    );
    hit(items, r, h);
    w
}

fn agents(items: &mut Vec<Item>, p: &Panel, body: Rect, ctx: &Ctx) {
    let col = ctx.col;
    let lw = list_width(body);
    fill(items, Rect::new(body.x + lw, body.y, 1.0, body.h), col.line, 0.0);
    // The list.
    let list = Rect::new(body.x, body.y, lw, body.h);
    items.push(Item { rect: list, op: Op::Clip(Some(list)), hit: None });
    let shown = visible_agents(p, ctx);
    let row_h = 48.0;
    let mut ry = list.y + 8.0 - p.scroll[0];
    if shown.is_empty() {
        let msg = if ctx.agents.is_empty() {
            "No agents yet. Type a name above and press Return to make one: its own account, with its home in ~/Agents."
        } else {
            "No agent matches. Press Return to make one with this name."
        };
        for (i, line) in ui::wrap(msg, &ctx.fonts.label, (lw - 32.0) * ctx.scale).iter().enumerate() {
            text(
                items,
                Rect::new(list.x + 16.0, ry + 4.0 + i as f64 * 19.0, lw - 32.0, 18.0),
                Font::Label,
                line.clone(),
                col.dim,
            );
        }
    }
    for (i, a) in &shown {
        if ry + row_h >= list.y && ry <= list.y + list.h {
            let r = Rect::new(list.x + 6.0, ry, lw - 12.0, row_h - 4.0);
            if p.agent.as_deref() == Some(a.name.as_str()) {
                fill(items, r, mix(col.accent, col.panel, 0.55), 7.0);
            } else if p.hover == Some(PanelHit::Agent(*i)) {
                fill(items, r, col.hover, 7.0);
            }
            fill(items, Rect::new(r.x + 10.0, r.y + 9.0, 10.0, 10.0), (ctx.agent_colour)(&a.name), 5.0);
            text(items, Rect::new(r.x + 28.0, r.y + 4.0, r.w - 36.0, 18.0), Font::Bold, a.name.clone(), col.text);
            let mut sub = Vec::new();
            if !a.full_name.is_empty() && a.full_name != a.name {
                sub.push(a.full_name.clone());
            }
            sub.push(match a.tabs.len() {
                0 => "no tabs".to_string(),
                1 => "1 tab".to_string(),
                n => format!("{n} tabs"),
            });
            if !a.warnings.is_empty() {
                sub.push("needs attention".into());
            }
            let c = if a.warnings.is_empty() { col.dim } else { col.waiting };
            text(items, Rect::new(r.x + 28.0, r.y + 23.0, r.w - 36.0, 16.0), Font::Small, sub.join(" · "), c);
            hit(items, r, PanelHit::Agent(*i));
        }
        ry += row_h;
    }
    items.push(Item { rect: list, op: Op::Clip(None), hit: None });
    let x0 = body.x + lw + 1.0;
    let pane = Rect::new(x0, body.y, body.w - lw - 1.0, body.h);
    let Some(a) = p.agent.as_ref().and_then(|n| ctx.agents.iter().find(|a| &a.name == n)) else {
        text(
            items,
            Rect::new(pane.x + 16.0, pane.y + 14.0, pane.w - 32.0, 18.0),
            Font::Label,
            "Choose an agent.",
            col.dim,
        );
        return;
    };
    let hov = |h: AgentAct| p.hover == Some(PanelHit::Act(h));
    if let Some(e) = &p.editor {
        // The instructions editor.
        let file = e.path.rsplit('/').next().unwrap_or("");
        let title = format!("{} — {file}{}", a.name, if e.changed { " (edited)" } else { "" });
        text(items, Rect::new(pane.x + 16.0, pane.y + 16.0, pane.w - 220.0, 20.0), Font::Bold, title, col.text);
        let mut bx = pane.x + pane.w - 16.0;
        for (label, act, strong) in [("Close", AgentAct::CloseEditor, false), ("Save", AgentAct::Save, true)] {
            let w = ctx.fonts.small.measure(label) / ctx.scale + 20.0;
            bx -= w;
            button(items, ctx, bx, pane.y + 14.0, label, strong && e.changed, hov(act), PanelHit::Act(act));
            bx -= 8.0;
        }
        let area = editor_area(body);
        let bg = (ctx.tab_bg)(0);
        fill(items, area, bg, 8.0);
        let inner = Rect::new(area.x + 8.0, area.y + 6.0, area.w - 16.0, area.h - 12.0);
        let ch = ctx.mono.cell_h / ctx.scale;
        let fit = (inner.h / ch).floor().max(1.0) as usize;
        let pal = super::editor::Palette {
            text: [222, 222, 222],
            heading: (ctx.agent_colour)(&a.name),
            emphasis: [240, 198, 116],
            code: [138, 190, 183],
            marker: [129, 162, 190],
            quote: [150, 152, 150],
            link: [178, 148, 187],
        };
        let rows = e.rows(fit, &pal);
        let cursor = (e.row >= e.top && e.row < e.top + fit).then_some((e.col, e.row - e.top));
        items.push(Item {
            rect: inner,
            op: Op::Mono { rows, fg: [222, 222, 222], bg, cursor },
            hit: Some(PanelHit::Act(AgentAct::Text)),
        });
        return;
    }
    // Details, scrolled by `scroll[1]`.
    items.push(Item { rect: pane, op: Op::Clip(Some(pane)), hit: None });
    let mut y = pane.y + 14.0 - p.scroll[1];
    let x = pane.x + 16.0;
    let w = pane.w - 32.0;
    fill(items, Rect::new(x, y + 5.0, 12.0, 12.0), (ctx.agent_colour)(&a.name), 6.0);
    let head = if a.full_name.is_empty() || a.full_name == a.name {
        a.name.clone()
    } else {
        format!("{} ({})", a.name, a.full_name)
    };
    text(items, Rect::new(x + 20.0, y, w - 20.0, 22.0), Font::Title, head, col.text);
    y += 28.0;
    text(
        items,
        Rect::new(x, y, w, 16.0),
        Font::Small,
        format!("Account {}, home {}", a.name, super::short_folder(&a.home)),
        col.dim,
    );
    y += 26.0;
    let mut bx = x;
    for (label, act, strong) in [
        ("Open a tab as it", AgentAct::OpenTab, true),
        ("Edit CLAUDE.md", AgentAct::Edit(0), false),
        ("Edit AGENTS.md", AgentAct::Edit(1), false),
        ("Share a folder…", AgentAct::Share, false),
        ("Let an agent administer it…", AgentAct::Administer, false),
        ("Add to a space…", AgentAct::JoinSpace, false),
    ] {
        let bw = ctx.fonts.small.measure(label) / ctx.scale + 20.0;
        if bx + bw > x + w {
            bx = x;
            y += 30.0;
        }
        bx += button(items, ctx, bx, y, label, strong, hov(act), PanelHit::Act(act)) + 8.0;
    }
    y += 40.0;
    let section = |items: &mut Vec<Item>, y: &mut f64, title: &str| {
        text(items, Rect::new(x, *y, w, 18.0), Font::Bold, title.to_string(), col.text);
        *y += 24.0;
    };
    section(items, &mut y, "Who may use its home");
    if a.home_access.is_empty() {
        text(items, Rect::new(x, y, w, 18.0), Font::Label, "Only the agent itself.", col.dim);
        y += 24.0;
    }
    for (i, (who, access)) in a.home_access.iter().enumerate() {
        let what = if access.contains("write") {
            format!("{who} may {access} it: administers it")
        } else {
            format!("{who} may {access} it: sees its tabs")
        };
        text(items, Rect::new(x, y + 3.0, w - 110.0, 18.0), Font::Label, what, col.text);
        if who != "you" {
            button(
                items,
                ctx,
                x + w - 90.0,
                y,
                "Take away",
                false,
                hov(AgentAct::Forbid(i)),
                PanelHit::Act(AgentAct::Forbid(i)),
            );
        }
        y += 30.0;
    }
    y += 6.0;
    section(items, &mut y, "Shared with it");
    if a.grants.is_empty() {
        text(items, Rect::new(x, y, w, 18.0), Font::Label, "Nothing of yours yet.", col.dim);
        y += 24.0;
    }
    for (i, (path, write, holds)) in a.grants.iter().enumerate() {
        let mut what = format!("{} {}", if *write { "reads and writes" } else { "reads" }, super::short_folder(path));
        if !holds {
            what.push_str(" (no longer holds)");
        }
        text(
            items,
            Rect::new(x, y + 3.0, w - 110.0, 18.0),
            Font::Label,
            what,
            if *holds { col.text } else { col.waiting },
        );
        button(
            items,
            ctx,
            x + w - 90.0,
            y,
            "Take back",
            false,
            hov(AgentAct::TakeBack(i)),
            PanelHit::Act(AgentAct::TakeBack(i)),
        );
        y += 30.0;
    }
    y += 6.0;
    section(items, &mut y, "Spaces");
    if a.spaces.is_empty() {
        text(items, Rect::new(x, y, w, 18.0), Font::Label, "In no space: only its home is its own to share.", col.dim);
        y += 24.0;
    }
    for (i, space) in a.spaces.iter().enumerate() {
        text(items, Rect::new(x, y + 3.0, w - 110.0, 18.0), Font::Label, space.clone(), col.text);
        button(
            items,
            ctx,
            x + w - 90.0,
            y,
            "Take out",
            false,
            hov(AgentAct::LeaveSpace(i)),
            PanelHit::Act(AgentAct::LeaveSpace(i)),
        );
        y += 30.0;
    }
    y += 6.0;
    section(items, &mut y, "Limits");
    let (mem, procs, low) = a.limits.unwrap_or_default();
    let mut parts = Vec::new();
    if mem > 0 {
        parts.push(if mem % 1024 == 0 {
            format!("{} GB of memory", mem / 1024)
        } else {
            format!("{mem} MB of memory")
        });
    }
    if procs > 0 {
        parts.push(format!("{procs} processes"));
    }
    if low {
        parts.push("low priority".into());
    }
    text(
        items,
        Rect::new(x, y, w, 18.0),
        Font::Label,
        if parts.is_empty() { "None.".into() } else { parts.join(", ") },
        col.text,
    );
    y += 26.0;
    let mut bx = x;
    for (label, act) in [
        ("Memory…", AgentAct::Memory),
        ("Processes…", AgentAct::Processes),
        (if low { "Low priority ✓" } else { "Low priority" }, AgentAct::LowPriority),
        ("No limits", AgentAct::NoLimits),
    ] {
        bx += button(items, ctx, bx, y, label, false, hov(act), PanelHit::Act(act)) + 8.0;
    }
    y += 40.0;
    for wmsg in &a.warnings {
        for line in ui::wrap(&format!("⚠ {wmsg}"), &ctx.fonts.label, w * ctx.scale) {
            text(items, Rect::new(x, y, w, 18.0), Font::Label, line, col.waiting);
            y += 20.0;
        }
    }
    y += 10.0;
    let mut bx = x;
    for (label, act) in [("Reset its settings", AgentAct::Reset), ("Remove…", AgentAct::Remove)] {
        bx += button(items, ctx, bx, y, label, false, hov(act), PanelHit::Act(act)) + 8.0;
    }
    items.push(Item { rect: pane, op: Op::Clip(None), hit: None });
}

/// How tall an agent's details are (for scrolling): the same steps `agents` lays out, with the
/// buttons taken as two rows.
fn details_height(a: &super::agents::Agent) -> f64 {
    let rows = |n: usize| n.max(1) as f64 * 30.0;
    14.0 + 28.0
        + 26.0
        + 30.0
        + 40.0
        + 24.0
        + rows(a.home_access.len())
        + 6.0
        + 24.0
        + rows(a.grants.len())
        + 6.0
        + 24.0
        + rows(a.spaces.len())
        + 6.0
        + 24.0
        + 26.0
        + 40.0
        + a.warnings.len() as f64 * 40.0
        + 10.0
        + 24.0
        + 24.0
}

/// The scroll region of a panel's main list (for wheel events): index into `scroll`.
pub fn scroll_region(p: &Panel, area: Rect, x: f64) -> usize {
    if matches!(p.kind, Kind::History | Kind::Agents) && x > area.x + list_width(area) { 1 } else { 0 }
}

fn list_width(area: Rect) -> f64 {
    (area.w * 0.38).clamp(240.0, 380.0)
}

fn history(items: &mut Vec<Item>, p: &Panel, body: Rect, ctx: &Ctx) {
    let col = ctx.col;
    let lw = list_width(body);
    // Filter chips.
    let mut x = body.x + 12.0;
    let y = body.y + 8.0;
    for (w, label) in [(Who::Anyone, "Anyone"), (Who::You, "You"), (Who::Agents, "Agents")] {
        x += chip(items, ctx, x, y, label, p.who == w, p.hover == Some(PanelHit::Who(w)), PanelHit::Who(w)) + 4.0;
    }
    x += 10.0;
    for (w, label) in
        [(When::Any, "Any time"), (When::Today, "Today"), (When::Week, "7 days"), (When::Month, "30 days")]
    {
        x += chip(items, ctx, x, y, label, p.when == w, p.hover == Some(PanelHit::When(w)), PanelHit::When(w)) + 4.0;
    }
    let list_top = y + 30.0;
    fill(items, Rect::new(body.x + lw, list_top, 1.0, body.y + body.h - list_top), col.line, 0.0);
    // The list.
    let list = Rect::new(body.x, list_top, lw, body.y + body.h - list_top);
    items.push(Item { rect: list, op: Op::Clip(Some(list)), hit: None });
    let shown = p.visible_closed();
    let row_h = 44.0;
    let mut ry = list.y + 4.0 - p.scroll[0];
    if shown.is_empty() {
        let msg = if p.closed.is_empty() { "No closed tabs are saved." } else { "Nothing matches." };
        text(items, Rect::new(list.x + 16.0, ry + 8.0, lw - 24.0, 18.0), Font::Label, msg, col.dim);
    }
    for t in shown {
        if ry + row_h >= list.y && ry <= list.y + list.h {
            let r = Rect::new(list.x + 6.0, ry, lw - 12.0, row_h - 4.0);
            let sel = p.selected == Some(t.number);
            if sel {
                fill(items, r, mix(col.accent, col.panel, 0.55), 7.0);
            } else if p.hover == Some(PanelHit::Closed(t.number)) {
                fill(items, r, col.hover, 7.0);
            }
            let title = match &t.name {
                Some(n) => n.clone(),
                None => super::short_folder(&t.folder),
            };
            text(items, Rect::new(r.x + 10.0, r.y + 4.0, r.w - 20.0, 18.0), Font::Bold, title, col.text);
            let by =
                if t.opened_by == "you" { String::new() } else { format!(" · {}", super::agent_name(&t.opened_by)) };
            let ended = if t.ended == "interrupted" { " · interrupted" } else { "" };
            let commands = if t.commands == 1 { "1 command".to_string() } else { format!("{} commands", t.commands) };
            let detail = format!(
                "tab {} · {} · {commands}{by}{ended} · {}",
                t.number,
                ago(&t.closed_at),
                super::short_folder(&t.folder)
            );
            text(items, Rect::new(r.x + 10.0, r.y + 22.0, r.w - 20.0, 16.0), Font::Small, detail, col.dim);
            hit(items, r, PanelHit::Closed(t.number));
        }
        ry += row_h;
    }
    items.push(Item { rect: list, op: Op::Clip(None), hit: None });
    // The viewer.
    let vx = body.x + lw + 1.0;
    let viewer = Rect::new(vx, list_top, body.x + body.w - vx, body.y + body.h - list_top);
    let Some(sel) = p.selected else {
        text(
            items,
            Rect::new(vx + 16.0, list_top + 12.0, viewer.w - 32.0, 18.0),
            Font::Label,
            "Choose a closed tab to see its saved commands and output.",
            col.dim,
        );
        return;
    };
    let bg = (ctx.tab_bg)(0);
    let reopen = Rect::new(viewer.x + viewer.w - 104.0, viewer.y + 8.0, 92.0, 26.0);
    fill(
        items,
        reopen,
        if p.hover == Some(PanelHit::Reopen(sel)) { mix(col.accent, [255, 255, 255], 0.15) } else { col.accent },
        7.0,
    );
    text(items, Rect::new(reopen.x + 18.0, reopen.y + 5.0, 70.0, 16.0), Font::Label, "Reopen", [255, 255, 255]);
    hit(items, reopen, PanelHit::Reopen(sel));
    if let Some(t) = p.closed.iter().find(|t| t.number == sel) {
        let title = match &t.name {
            Some(n) => format!("tab {} — {n}", t.number),
            None => format!("tab {}", t.number),
        };
        text(items, Rect::new(vx + 14.0, viewer.y + 12.0, reopen.x - vx - 24.0, 18.0), Font::Bold, title, col.text);
    }
    let out = Rect::new(viewer.x + 8.0, viewer.y + 44.0, viewer.w - 16.0, (viewer.h - 52.0).max(0.0));
    fill(items, out, bg, 8.0);
    if let Some((t, rows)) = &p.records
        && *t == sel
    {
        let ch = ctx.mono.cell_h / ctx.scale;
        let skip = (p.scroll[1] / ch).floor().max(0.0) as usize;
        let fit = (out.h / ch).ceil() as usize;
        let rows: Vec<Row> = rows.iter().skip(skip).take(fit).cloned().collect();
        items.push(Item { rect: out, op: Op::Mono { rows, fg: [230, 230, 230], bg, cursor: None }, hit: None });
    } else {
        text(items, Rect::new(out.x + 12.0, out.y + 10.0, out.w - 24.0, 18.0), Font::Label, "Loading…", col.dim);
    }
}

fn activity(items: &mut Vec<Item>, p: &Panel, body: Rect, ctx: &Ctx) {
    let col = ctx.col;
    let clip = Rect::new(body.x, body.y, body.w, body.h);
    items.push(Item { rect: clip, op: Op::Clip(Some(clip)), hit: None });
    let mut y = body.y + 8.0 - p.scroll[0];
    if ctx.activity.is_empty() {
        text(
            items,
            Rect::new(body.x + 16.0, y + 6.0, body.w - 32.0, 18.0),
            Font::Label,
            "Nothing other than you has touched a tab yet.",
            col.dim,
        );
    }
    let row_h = 42.0;
    for e in ctx.activity.iter().rev() {
        if y + row_h >= body.y && y <= body.y + body.h {
            let r = Rect::new(body.x + 8.0, y, body.w - 16.0, row_h - 4.0);
            if let Some(t) = e.tab
                && p.hover == Some(PanelHit::Tab(t))
            {
                fill(items, r, col.hover, 7.0);
            }
            let who = match &e.declared_name {
                Some(d) => format!("{} (says it's {d})", e.client),
                None => e.client.clone(),
            };
            let what = match (&e.typed, e.tab) {
                (Some(t), Some(tab)) => format!("typed `{t}` in tab {tab}"),
                (None, Some(tab)) => format!("ran `{}` on tab {tab}", e.sentence),
                (_, None) => format!("ran `{}`", e.sentence),
            };
            let typed = e.typed.is_some();
            let dot = Rect::new(r.x + 10.0, r.y + 9.0, 8.0, 8.0);
            fill(items, dot, if typed { col.typed } else { col.read }, 4.0);
            text(items, Rect::new(r.x + 26.0, r.y + 3.0, r.w - 130.0, 18.0), Font::Bold, who, col.text);
            text(items, Rect::new(r.x + 26.0, r.y + 20.0, r.w - 40.0, 16.0), Font::Small, what, col.dim);
            text(items, Rect::new(r.x + r.w - 100.0, r.y + 4.0, 92.0, 16.0), Font::Small, ago(&e.at), col.faint);
            if let Some(t) = e.tab {
                hit(items, r, PanelHit::Tab(t));
            }
        }
        y += row_h;
    }
    items.push(Item { rect: clip, op: Op::Clip(None), hit: None });
}

fn find_all(items: &mut Vec<Item>, p: &Panel, body: Rect, ctx: &Ctx) {
    let col = ctx.col;
    items.push(Item { rect: body, op: Op::Clip(Some(body)), hit: None });
    let mut y = body.y + 8.0 - p.scroll[0];
    match &p.found {
        None => {
            let msg = if p.searching {
                "Searching…"
            } else {
                "Type what to find above and press Return. Every tab is searched, open and closed."
            };
            text(items, Rect::new(body.x + 16.0, y + 6.0, body.w - 32.0, 18.0), Font::Label, msg, col.dim);
        }
        Some(f) if f.hits.is_empty() => {
            text(items, Rect::new(body.x + 16.0, y + 6.0, body.w - 32.0, 18.0), Font::Label, "Nothing found.", col.dim);
        }
        Some(f) => {
            for (i, h) in f.hits.iter().enumerate() {
                let lines = h.before.len() + 1 + h.after.len();
                let rh = 24.0 + lines as f64 * 17.0 + 8.0;
                if y + rh >= body.y && y <= body.y + body.h {
                    let r = Rect::new(body.x + 8.0, y, body.w - 16.0, rh - 4.0);
                    if p.hover == Some(PanelHit::Found(i)) {
                        fill(items, r, col.hover, 7.0);
                    }
                    let name = h.tab_name.as_ref().map(|n| format!(" “{n}”")).unwrap_or_default();
                    let what = match (&h.command_text, h.found_in.as_str()) {
                        (Some(c), "command") => format!("command `{c}`"),
                        (Some(c), _) => format!("output of `{c}`"),
                        (None, w) => w.to_string(),
                    };
                    let head = format!("tab {}{name}", h.tab);
                    let hw = ctx.fonts.label_bold.measure(&head) / ctx.scale;
                    text(items, Rect::new(r.x + 10.0, r.y + 4.0, r.w - 20.0, 18.0), Font::Bold, head, col.accent);
                    text(
                        items,
                        Rect::new(r.x + 18.0 + hw, r.y + 5.0, r.w - hw - 30.0, 16.0),
                        Font::Small,
                        format!("{what} · {}", ago(&h.at)),
                        col.dim,
                    );
                    let mut ly = r.y + 24.0;
                    for (k, l) in h.before.iter().chain(std::iter::once(&h.text)).chain(h.after.iter()).enumerate() {
                        let main = k == h.before.len();
                        text(
                            items,
                            Rect::new(r.x + 18.0, ly, r.w - 30.0, 16.0),
                            if main { Font::Label } else { Font::Small },
                            l.clone(),
                            if main { col.text } else { col.faint },
                        );
                        ly += 17.0;
                    }
                    hit(items, r, PanelHit::Found(i));
                }
                y += rh;
            }
        }
    }
    items.push(Item { rect: body, op: Op::Clip(None), hit: None });
}

/// Where each Overview card goes: window cards in the first column, their tabs in the second,
/// what runs in each tab in the third, joined by lines.
fn overview(items: &mut Vec<Item>, p: &Panel, body: Rect, ctx: &Ctx) {
    let col = ctx.col;
    items.push(Item { rect: body, op: Op::Clip(Some(body)), hit: None });
    let words: Vec<String> = p.field.text.to_lowercase().split_whitespace().map(str::to_string).collect();
    // Three columns, sized to the window: windows, their tabs, what runs in each tab.
    let avail = (body.w - 40.0).max(420.0);
    let gap_x = (avail * 0.04).clamp(18.0, 40.0);
    let ww = (avail * 0.2).clamp(110.0, 190.0);
    let tw = (avail * 0.36).clamp(170.0, 320.0);
    let pw = (avail - ww - tw - 2.0 * gap_x).clamp(130.0, 420.0);
    let (wx, tx) = (body.x + 20.0, body.x + 20.0 + ww + gap_x);
    let px_ = tx + tw + gap_x;
    let card_h = 46.0;
    let gap = 10.0;
    let mut y = body.y + 16.0 - p.scroll[0];
    let line = mix(col.dim, col.panel, 0.3);
    let dragging = p.drag.filter(|d| d.3).map(|d| d.0);
    for w in &ctx.list.windows {
        let tabs: Vec<&TabInfo> = w
            .tabs
            .iter()
            .filter(|t| {
                let (l, f) = (ctx.label)(t);
                let hay = format!("{l} {f} {} {}", t.running.clone().unwrap_or_default(), t.opened_by).to_lowercase();
                words.iter().all(|x| hay.contains(x))
            })
            .collect();
        if tabs.is_empty() && !words.is_empty() {
            continue;
        }
        let heights: Vec<f64> =
            tabs.iter().map(|t| (process_rows(ctx, t.number) as f64 * PROC_H).max(card_h)).collect();
        let group_h = (heights.iter().map(|h| h + gap).sum::<f64>() - gap).max(card_h);
        // Window card, centred on its tabs.
        let wy = y + (group_h - card_h) / 2.0;
        let wr = Rect::new(wx, wy, ww, card_h);
        let drop = dragging.is_some() && p.hover == Some(PanelHit::Window(w.number));
        fill(items, wr, if drop { mix(col.accent, col.panel, 0.5) } else { col.field }, 9.0);
        let wname = match &w.name {
            Some(n) => n.clone(),
            None => format!("Window {}", w.number),
        };
        let agents = Some(w.number) == ctx.agent_window;
        text(items, Rect::new(wr.x + 12.0, wr.y + 6.0, ww - 24.0, 18.0), Font::Bold, wname, col.text);
        let n = w.tabs.len();
        let sub = format!("{n} {}{}", if n == 1 { "tab" } else { "tabs" }, if agents { " · agents" } else { "" });
        text(items, Rect::new(wr.x + 12.0, wr.y + 25.0, ww - 24.0, 16.0), Font::Small, sub, col.dim);
        hit(items, wr, PanelHit::Window(w.number));
        let mut ty = y;
        // Each card drawn so far (by tab number): where it is and how deep in the tab tree.
        let mut drawn: HashMap<u64, (Rect, usize)> = HashMap::new();
        for (ti, t) in tabs.iter().enumerate() {
            let slot = heights[ti];
            // A child tab (a session's terminal, a subagent) hangs under its parent's card, indented;
            // a top-level tab joins the window card.
            let parent = t.parent.and_then(|n| drawn.get(&n).copied());
            let depth = parent.map_or(0, |(_, d)| d + 1);
            let indent = (depth as f64 * TREE_INDENT).min(tw * 0.4);
            let (cx, cw) = (tx + indent, tw - indent);
            let path = match parent {
                Some((pr, _)) => {
                    let vx = pr.x + 10.0;
                    let y1 = ty + card_h / 2.0;
                    vec![PathOp::Move(vx, pr.y + pr.h), PathOp::Line(vx, y1), PathOp::Line(cx, y1)]
                }
                None => {
                    let (x0, y0) = (wr.x + ww, wr.y + card_h / 2.0);
                    let (x1, y1) = (cx, ty + card_h / 2.0);
                    let mx = (x0 + tx) / 2.0;
                    vec![PathOp::Move(x0, y0), PathOp::Line(mx, y0), PathOp::Line(mx, y1), PathOp::Line(x1, y1)]
                }
            };
            items.push(Item { rect: body, op: Op::Stroke { path, w: 1.2, c: line }, hit: None });
            let tr = Rect::new(cx, ty, cw, card_h);
            drawn.insert(t.number, (tr, depth));
            let tw = cw;
            let ghost = dragging == Some(t.number);
            let bg = (ctx.tab_bg)(t.number);
            let hover = p.hover == Some(PanelHit::Card(t.number));
            fill(items, tr, if hover { mix(bg, [255, 255, 255], 0.08) } else { bg }, 9.0);
            if ghost {
                items.push(Item { rect: tr, op: Op::Fill { c: col.panel, a: 0.6, radius: 9.0 }, hit: None });
            }
            let (label, folder) = (ctx.label)(t);
            let status = ctx.statuses.get(&t.number).copied().unwrap_or(Status::Idle);
            let (dot, state) = match status {
                Status::Idle => (col.faint, "idle"),
                Status::Busy => (col.busy, "running"),
                Status::AgentWorking => (col.agent, "agent working"),
                Status::AgentWaiting => (col.waiting, "waiting for you"),
            };
            fill(items, Rect::new(tr.x + 12.0, tr.y + 10.0, 8.0, 8.0), dot, 4.0);
            let meta = format!("tab {} · {state}", t.number);
            let mw = (ctx.fonts.small.measure(&meta) / ctx.scale + 4.0).min(tw * 0.5);
            text(items, Rect::new(tr.x + 28.0, tr.y + 5.0, tw - mw - 40.0, 18.0), Font::Bold, label, [235, 235, 235]);
            text(items, Rect::new(tr.x + tw - mw - 10.0, tr.y + 6.0, mw, 16.0), Font::Small, meta, [190, 190, 190]);
            text(items, Rect::new(tr.x + 28.0, tr.y + 25.0, tw - 40.0, 16.0), Font::Small, folder, [170, 170, 170]);
            hit(items, tr, PanelHit::Card(t.number));
            // What runs in it: the processes under its shell, as a tree.
            let procs: Vec<&ProcessInfo> =
                ctx.processes.get(&t.number).map(|v| v.iter().filter(|p| p.depth > 0).collect()).unwrap_or_default();
            let status = ctx.statuses.get(&t.number).copied().unwrap_or(Status::Idle);
            if procs.is_empty() {
                if let Some(run) = &t.running {
                    let (x0, y0) = (tr.x + tw, tr.y + card_h / 2.0);
                    items.push(Item {
                        rect: body,
                        op: Op::Stroke { path: vec![PathOp::Move(x0, y0), PathOp::Line(px_, y0)], w: 1.2, c: line },
                        hit: None,
                    });
                    let pr = Rect::new(px_, ty + 6.0, pw, PROC_H - 4.0);
                    fill(items, pr, col.field, 7.0);
                    text(
                        items,
                        Rect::new(pr.x + 10.0, pr.y + 5.0, pw - 20.0, 16.0),
                        Font::Label,
                        run.clone(),
                        col.text,
                    );
                    hit(items, pr, PanelHit::Card(t.number));
                }
            } else {
                let (x0, y0) = (tr.x + tw, tr.y + card_h / 2.0);
                let mut prev_y: Vec<f64> = Vec::new();
                for (i, pr_) in procs.iter().enumerate() {
                    let d = (pr_.depth - 1) as f64;
                    let py = ty + i as f64 * PROC_H;
                    let pr = Rect::new(px_ + d * 18.0, py + 2.0, (pw - d * 18.0).max(80.0), PROC_H - 4.0);
                    let mid = pr.y + pr.h / 2.0;
                    // From the tab card to top-level processes; from a parent to its children.
                    let path = if d == 0.0 {
                        let mx = (x0 + px_) / 2.0;
                        vec![PathOp::Move(x0, y0), PathOp::Line(mx, y0), PathOp::Line(mx, mid), PathOp::Line(px_, mid)]
                    } else {
                        let up = prev_y.get(d as usize - 1).copied().unwrap_or(mid);
                        let vx = pr.x - 9.0;
                        vec![PathOp::Move(vx, up), PathOp::Line(vx, mid), PathOp::Line(pr.x, mid)]
                    };
                    items.push(Item { rect: body, op: Op::Stroke { path, w: 1.1, c: line }, hit: None });
                    prev_y.truncate(d as usize);
                    prev_y.push(pr.y + pr.h);
                    let prog = super::program_of(&pr_.command);
                    let agent = super::AGENTS.contains(&prog) || super::AGENTS.contains(&pr_.name.as_str());
                    fill(items, pr, if agent { mix(col.agent, col.field, 0.82) } else { col.field }, 7.0);
                    let nw = ctx.fonts.label_bold.measure(&pr_.name) / ctx.scale;
                    text(
                        items,
                        Rect::new(pr.x + 10.0, pr.y + 5.0, pr.w - 70.0, 16.0),
                        Font::Bold,
                        pr_.name.clone(),
                        col.text,
                    );
                    let mut detail = pr_.command.clone();
                    if agent {
                        let st = match status {
                            Status::AgentWorking => "working",
                            Status::AgentWaiting => "waiting for you",
                            _ => "",
                        };
                        if !st.is_empty() {
                            detail = format!("{st} · {detail}");
                        }
                    }
                    text(
                        items,
                        Rect::new(pr.x + 18.0 + nw, pr.y + 6.0, (pr.w - nw - 88.0).max(20.0), 16.0),
                        Font::Small,
                        detail,
                        if agent { col.agent } else { col.dim },
                    );
                    text(
                        items,
                        Rect::new(pr.x + pr.w - 64.0, pr.y + 6.0, 58.0, 16.0),
                        Font::Small,
                        format!("{}", pr_.pid),
                        col.faint,
                    );
                    hit(items, pr, PanelHit::Card(t.number));
                }
            }
            ty += slot + gap;
        }
        y += group_h + 28.0;
    }
    // Drop here for a new window.
    if dragging.is_some() {
        let r = Rect::new(wx, y, ww, card_h);
        let on = p.hover == Some(PanelHit::NewWindow);
        fill(items, r, if on { mix(col.accent, col.panel, 0.5) } else { col.hover }, 9.0);
        text(items, Rect::new(r.x + 12.0, r.y + 14.0, ww - 24.0, 18.0), Font::Label, "+ New window", col.text);
        hit(items, r, PanelHit::NewWindow);
    }
    // The dragged card follows the pointer.
    if let Some((tab, x, py, true)) = p.drag
        && let Some(t) = ctx.list.windows.iter().flat_map(|w| w.tabs.iter()).find(|t| t.number == tab)
    {
        let r = Rect::new(x - tw / 2.0, py - card_h / 2.0, tw, card_h);
        items.push(Item { rect: r, op: Op::Fill { c: [0, 0, 0], a: 0.3, radius: 10.0 }, hit: None });
        fill(items, Rect::new(r.x, r.y - 2.0, r.w, r.h), (ctx.tab_bg)(t.number), 9.0);
        let (label, folder) = (ctx.label)(t);
        text(items, Rect::new(r.x + 14.0, r.y + 3.0, tw - 28.0, 18.0), Font::Bold, label, [240, 240, 240]);
        text(items, Rect::new(r.x + 14.0, r.y + 22.0, tw - 28.0, 16.0), Font::Small, folder, [180, 180, 180]);
    }
    items.push(Item { rect: body, op: Op::Clip(None), hit: None });
}

/// How tall a panel's main list is, for clamping its scroll.
pub fn content_height(p: &Panel, ctx: &Ctx) -> [f64; 2] {
    let main = match p.kind {
        Kind::History => p.visible_closed().len() as f64 * 44.0 + 40.0,
        Kind::Agents => visible_agents(p, ctx).len() as f64 * 48.0 + 40.0,
        Kind::Activity => ctx.activity.len() as f64 * 42.0 + 16.0,
        Kind::FindAll => {
            p.found
                .as_ref()
                .map(|f| f.hits.iter().map(|h| 32.0 + (h.before.len() + 1 + h.after.len()) as f64 * 17.0).sum())
                .unwrap_or(0.0)
                + 16.0
        }
        Kind::Overview => {
            ctx.list
                .windows
                .iter()
                .map(|w| {
                    w.tabs.iter().map(|t| (process_rows(ctx, t.number) as f64 * PROC_H).max(46.0) + 10.0).sum::<f64>()
                        + 28.0
                })
                .sum::<f64>()
                + 80.0
        }
    };
    let viewer = match p.kind {
        Kind::Agents => p
            .agent
            .as_ref()
            .and_then(|n| ctx.agents.iter().find(|a| &a.name == n))
            .filter(|_| p.editor.is_none())
            .map(details_height)
            .unwrap_or(0.0),
        _ => p.records.as_ref().map(|(_, r)| r.len() as f64 * ctx.mono.cell_h / ctx.scale + 40.0).unwrap_or(0.0),
    };
    [main, viewer]
}

/// Draw laid-out items (points → pixels at scale `s`).
pub fn draw<C: Canvas>(c: &mut C, p: &Panel, items: &[Item], ctx: &Ctx, caret_on: bool) {
    let s = ctx.scale;
    let px = |r: Rect| Rect::new(r.x * s, r.y * s, r.w * s, r.h * s);
    for it in items {
        let r = px(it.rect);
        match &it.op {
            Op::Fill { c: col, a, radius } => {
                if *radius > 0.0 {
                    c.fill_rounded(*col, *a, r.x, r.y, r.w, r.h, [radius * s; 4]);
                } else {
                    c.fill(*col, *a, r.x, r.y, r.w, r.h);
                }
            }
            Op::Text { font, s: t, c: col, trunc } => {
                let f = match font {
                    Font::Title => &ctx.fonts.title,
                    Font::Label => &ctx.fonts.label,
                    Font::Bold => &ctx.fonts.label_bold,
                    Font::Small => &ctx.fonts.small,
                };
                c.text(f, t, r.x, r.y, r.w, *col, *trunc);
            }
            // The editor, when open, has the keys rather than the field.
            Op::Field => ui::draw_field(
                c,
                &p.field,
                r,
                &ctx.fonts.label,
                ctx.col,
                ctx.focused_field && p.editor.is_none(),
                s,
                caret_on,
            ),
            Op::Stroke { path, w, c: col } => {
                let path: Vec<PathOp> = path
                    .iter()
                    .map(|op| match *op {
                        PathOp::Move(x, y) => PathOp::Move(x * s, y * s),
                        PathOp::Line(x, y) => PathOp::Line(x * s, y * s),
                        PathOp::ArcTo { x1, y1, x2, y2, r } => {
                            PathOp::ArcTo { x1: x1 * s, y1: y1 * s, x2: x2 * s, y2: y2 * s, r: r * s }
                        }
                    })
                    .collect();
                c.stroke(&path, w * s, *col, 1.0);
            }
            Op::Mono { rows, fg, bg, cursor } => {
                let tile = TileFrame {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                    fonts: ctx.mono.clone(),
                    rows: rows.iter().map(|row| (row, true)).collect(),
                    foreground: *fg,
                    background: *bg,
                    selection_color: ctx.col.selected,
                    cursor: cursor.filter(|_| caret_on || !ctx.focused_field).map(|(column, row)| {
                        crate::render::CursorFrame {
                            column,
                            row,
                            shape: CursorShape::Bar,
                            focused: ctx.focused_field,
                            color: ctx.col.accent,
                        }
                    }),
                    selection: Vec::new(),
                    matches: Vec::new(),
                    link: None,
                    marked: None,
                    scrolled: None,
                };
                crate::render::draw_tiles(
                    c,
                    (r.x, r.y, r.w, r.h),
                    std::slice::from_ref(&tile),
                    &crate::render::Damage::All,
                    *bg,
                );
            }
            Op::Clip(rect) => {
                if it.hit.is_none() {
                    c.clip(rect.map(|r| {
                        let r = px(r);
                        (r.x, r.y, r.w, r.h)
                    }));
                }
            }
        }
    }
    c.clip(None);
}

/// What's under a point (points), topmost first.
pub fn hit_test(items: &[Item], x: f64, y: f64) -> Option<PanelHit> {
    items.iter().rev().find(|it| it.hit.is_some() && it.rect.contains(x, y)).and_then(|it| it.hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closed(n: u64, name: &str, by: &str, closed_at: &str) -> ClosedTab {
        ClosedTab {
            number: n,
            name: Some(name.into()),
            folder: "/code/site".into(),
            opened_by: by.into(),
            opened_at: closed_at.into(),
            closed_at: closed_at.into(),
            ended: "closed".into(),
            commands: 3,
        }
    }

    #[test]
    fn history_filters() {
        let mut p = Panel::new(Kind::History);
        let now = ctx_protocol::time::now_ms();
        let iso = |ms: i64| ctx_protocol::time::iso_utc(ms);
        p.closed = vec![
            closed(1, "deploy", "you", &iso(now - 3_600_000)),
            closed(2, "auth refactor", "claude (pid 9)", &iso(now - 3 * 86_400_000)),
            closed(3, "old", "you", &iso(now - 40 * 86_400_000)),
        ];
        assert_eq!(p.visible_closed().len(), 3);
        p.who = Who::Agents;
        assert_eq!(p.visible_closed().iter().map(|t| t.number).collect::<Vec<_>>(), vec![2]);
        p.who = Who::Anyone;
        p.when = When::Week;
        assert_eq!(p.visible_closed().len(), 2);
        p.when = When::Today;
        assert_eq!(p.visible_closed().iter().map(|t| t.number).collect::<Vec<_>>(), vec![1]);
        p.when = When::Any;
        p.field.set("site dep");
        assert_eq!(p.visible_closed().iter().map(|t| t.number).collect::<Vec<_>>(), vec![1]);
        // A number is a tab number, not any digit in a date.
        p.field.set("tab 2");
        assert_eq!(p.visible_closed().iter().map(|t| t.number).collect::<Vec<_>>(), vec![2]);
    }
}
