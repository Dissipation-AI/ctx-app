//! The lines of `ctx view as json`, as this app reads and writes them. What they mean is in ctx's
//! docs/view.md; nothing here comes from ctx's code. Fields and kinds of line that aren't named
//! here are passed over, so ctx can add to them.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use serde_json::{Value, json};

/// The version of the format this reads.
pub const FORMAT: u32 = 1;

// ---------------------------------------------------------------------------------------------
// Places: tabs of several accounts in one set of windows
// ---------------------------------------------------------------------------------------------

/// The id of an account's tab among yours: the account's uid above 32 bits of tab number. Your own
/// tabs keep their numbers. `None` for a number no server gives.
pub fn place(uid: u32, tab: u64) -> Option<u64> {
    (uid != 0 && tab != 0 && tab <= u32::MAX as u64).then_some((uid as u64) << 32 | tab)
}

/// The account (`None`: your own) and the tab number a place id stands for.
pub fn split(place: u64) -> (Option<u32>, u64) {
    match (place >> 32) as u32 {
        0 => (None, place),
        uid => (Some(uid), place & u32::MAX as u64),
    }
}

// ---------------------------------------------------------------------------------------------
// Lines from ctx
// ---------------------------------------------------------------------------------------------

/// A line has one of these.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Line {
    pub hello: Option<Hello>,
    pub ended: Option<Ended>,
    pub reply: Option<Reply>,
    screen: Option<ScreenUpdate>,
    tabs: Option<TabList>,
    show: Option<Shown>,
    clipboard: Option<Clipboard>,
    activity: Option<ActivityEntry>,
}

/// What happens in the tabs.
#[derive(Debug, Clone, PartialEq)]
pub enum News {
    Screen(ScreenUpdate),
    TabsChanged(TabList),
    /// Bring this tab to the front (`ctx show`).
    Show {
        tab: u64,
    },
    /// A program wrote to the clipboard (OSC 52).
    Clipboard {
        text: String,
    },
    /// Another program typed into or read a tab.
    Activity(ActivityEntry),
}

impl Line {
    pub fn news(self) -> Option<News> {
        self.screen
            .map(News::Screen)
            .or_else(|| self.tabs.map(News::TabsChanged))
            .or_else(|| self.show.map(|s| News::Show { tab: s.tab }))
            .or_else(|| self.clipboard.map(|c| News::Clipboard { text: c.text }))
            .or_else(|| self.activity.map(News::Activity))
    }
}

#[derive(Deserialize)]
pub struct Hello {
    pub format: u32,
}

#[derive(Deserialize)]
pub struct Ended {
    pub reason: String,
    pub message: String,
}

#[derive(Deserialize)]
struct Shown {
    tab: u64,
}

#[derive(Deserialize)]
struct Clipboard {
    text: String,
}

/// An answer: read once it's known what was asked.
#[derive(Deserialize)]
pub struct Reply {
    pub id: Option<u64>,
    #[serde(default)]
    ok: Option<Box<RawValue>>,
    #[serde(default)]
    error: Option<ErrorReply>,
}

impl Reply {
    pub fn read(self, asked: Asked) -> Response {
        match (self.ok, self.error) {
            (Some(ok), _) => match (asked.0)(ok.get()) {
                Ok(o) => Response::Ok(o),
                Err(e) => Response::Error(ErrorReply::failed(format!("ctx's answer can't be read: {e}"))),
            },
            (None, Some(e)) => Response::Error(e),
            (None, None) => Response::Error(ErrorReply::failed("ctx answered nothing.")),
        }
    }
}

/// How the answer to a request is read.
#[derive(Clone, Copy)]
pub struct Asked(fn(&str) -> serde_json::Result<Output>);

fn read<T: DeserializeOwned>(text: &str, as_output: fn(T) -> Output) -> serde_json::Result<Output> {
    serde_json::from_str(text).map(as_output)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    Ok(Output),
    Error(ErrorReply),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    ClosedTabs(ClosedTabList),
    Activity(ActivityList),
    Found(FindResults),
    Opened(Opened),
    Records(CommandOutputs),
    History(HistoryLines),
    TabMatches(TabMatches),
    Starters(StarterList),
    Processes(ProcessList),
    Accounts(Vec<Account>),
    /// Anything else that went well.
    Done(Done),
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct ErrorReply {
    pub error: ErrorKind,
    /// An English sentence saying what went wrong and what to do instead.
    pub message: String,
}

impl ErrorReply {
    fn failed(message: impl Into<String>) -> ErrorReply {
        ErrorReply { error: ErrorKind::Other, message: message.into() }
    }
}

/// The kinds of refusal the app acts on.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    NoSuchWindow,
    /// It would end running programs: ask the person, then send it `without_asking`.
    NeedsConfirmation,
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct Done {
    #[serde(default)]
    pub message: String,
}

/// Another account whose tabs you may use.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub running: bool,
}

#[derive(Deserialize)]
struct Accounts {
    accounts: Vec<Account>,
}

/// The processes in a tab, in tree order: the shell first, then what it runs.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct ProcessList {
    pub processes: Vec<ProcessInfo>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct ProcessInfo {
    pub pid: i32,
    pub name: String,
    /// The command line, shortened.
    pub command: String,
    /// How far below the shell (the shell is 0).
    pub depth: u32,
}

/// Commands you usually start a tab with, most used first.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct StarterList {
    pub starters: Vec<StarterInfo>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct StarterInfo {
    pub folder: String,
    pub command: String,
    /// How many tabs started this way.
    pub count: u64,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct TabList {
    pub windows: Vec<WindowInfo>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub number: u64,
    pub name: Option<String>,
    pub tabs: Vec<TabInfo>,
    /// Every place in the window in order: your tabs by number, others' by [`place`].
    #[serde(default)]
    pub places: Vec<u64>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct TabInfo {
    pub number: u64,
    pub name: Option<String>,
    pub folder: String,
    pub window: u64,
    /// `you`, or an agent such as `claude (pid 5512)`.
    pub opened_by: String,
    /// The account whose tab it is; `None`: your own.
    pub owner: Option<String>,
    /// The title a program set (OSC 0/2), shown second to the name.
    pub title: Option<String>,
    /// `idle`, `busy` or `typing` (someone has typed at the prompt without pressing Enter).
    pub state: String,
    /// The command running now, if any.
    pub running: Option<String>,
    /// Process id of the foreground process.
    pub pid: Option<i32>,
    pub unread_lines: u64,
    pub columns: u16,
    pub rows: u16,
    /// Whether the shell tells ctx about its prompts.
    pub shell_integration: bool,
    /// Name of the program whose macOS permissions the foreground process runs with, when that
    /// isn't the tab's own shell (a scoped launcher).
    pub permissions_of: Option<String>,
    /// Remote host when the tab is inside ssh (the target as typed).
    pub remote_host: Option<String>,
    /// The remote command running now, when the remote shell says.
    pub remote_command: Option<String>,
    /// The remote machine's own name.
    pub remote_name: Option<String>,
    /// The tab this one is a child of (`open tab under`), while that tab is open.
    pub parent: Option<u64>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct ClosedTabList {
    pub tabs: Vec<ClosedTab>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct ClosedTab {
    pub number: u64,
    pub name: Option<String>,
    pub folder: String,
    pub opened_by: String,
    pub closed_at: String,
    /// `closed`, or `interrupted` when it ended with a reboot or server crash.
    pub ended: String,
    pub commands: u64,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct ActivityList {
    pub entries: Vec<ActivityEntry>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct ActivityEntry {
    pub at: String,
    /// Readable identity: `claude (pid 5512) in tab 2`.
    pub client: String,
    /// Process name of the nearest recognisable program.
    pub program: String,
    pub pid: i32,
    /// A name the client declared with `CTX_AGENT_NAME` (claimed, not verified).
    pub declared_name: Option<String>,
    /// The request, as a sentence.
    pub sentence: String,
    pub tab: Option<u64>,
    /// Text typed into a tab, in full.
    pub typed: Option<String>,
}

/// A closed tab's commands and what they printed.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct CommandOutputs {
    pub commands: Vec<CommandRecord>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct CommandRecord {
    pub command: String,
    /// `user@host:folder` where it ran.
    #[serde(rename = "where")]
    pub location: String,
    pub ran_by: String,
    pub exit_status: Option<i32>,
    pub output: Vec<String>,
    /// Which of `output` are lines written by ctx, not by a program.
    pub events: Vec<EventLine>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct EventLine {
    pub line: u64,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct FindResults {
    pub text: String,
    pub hits: Vec<FindHit>,
    /// Hits found before the cap.
    pub total: u64,
    pub note: Option<String>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct FindHit {
    /// The account whose tab it is; `None`: your own.
    pub owner: Option<String>,
    pub tab: u64,
    pub tab_name: Option<String>,
    /// `name`, `command` or `output`.
    pub found_in: String,
    pub command_text: Option<String>,
    pub ran_by: Option<String>,
    pub at: String,
    pub text: String,
    pub before: Vec<String>,
    pub after: Vec<String>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct Opened {
    pub tab: Option<u64>,
    pub window: u64,
}

/// What changed on a tab's screen.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct ScreenUpdate {
    pub tab: u64,
    pub columns: u16,
    pub rows: u16,
    /// Rows that changed (all rows on the first update).
    pub changed: Vec<RowUpdate>,
    pub cursor: Option<[u16; 2]>,
    pub cursor_visible: bool,
    pub title: Option<String>,
    /// Whether a program uses the alternate (full-screen) buffer.
    pub full_screen: bool,
    #[serde(rename = "foreground")]
    pub default_foreground: [u8; 3],
    #[serde(rename = "background")]
    pub default_background: [u8; 3],
    pub cursor_shape: CursorShape,
    pub cursor_blink: bool,
    /// A program asked for mouse reports (the app sends [`AppInput::Mouse`] instead of selecting).
    pub mouse_tracking: bool,
    /// The shell is showing its prompt (no command running): multi-line paste gets a preview.
    pub at_prompt: bool,
    /// The program in front is reading a password (echo off): CTX.app turns on Secure Keyboard
    /// Entry while this tab has focus.
    pub password_input: bool,
    /// Scrollback above the screen: lines numbered `history_first .. history_end`.
    pub history_first: u64,
    pub history_end: u64,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum CursorShape {
    #[default]
    Block,
    Bar,
    Underline,
    /// Drawn as an outline (the terminal isn't focused).
    Hollow,
}

impl CursorShape {
    fn word(self) -> &'static str {
        match self {
            CursorShape::Block => "block",
            CursorShape::Bar => "bar",
            CursorShape::Underline => "underline",
            CursorShape::Hollow => "hollow",
        }
    }
}

/// Scrollback lines, soft wraps joined; the app wraps them to its width. Numbers count every line
/// the tab ever had, so they stay valid as lines are added.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct HistoryLines {
    /// Oldest line still held.
    pub first: u64,
    /// One past the newest line.
    pub end: u64,
    /// Number of `lines[0]`.
    pub from: u64,
    pub lines: Vec<HistoryLine>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct HistoryLine {
    pub runs: Vec<StyledRun>,
    pub event: bool,
}

/// Matches of a search inside one tab.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct TabMatches {
    pub matches: Vec<TabMatch>,
    /// More matches exist than were returned.
    pub more: bool,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct TabMatch {
    /// Where: a scrollback line number, or a screen row.
    #[serde(flatten)]
    pub place: MatchPlace,
    /// Start and end, in characters of the line or row.
    pub start: u32,
    pub end: u32,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchPlace {
    #[serde(rename = "line")]
    History(u64),
    #[serde(rename = "row")]
    Screen(u16),
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct RowUpdate {
    pub row: u16,
    pub runs: Vec<StyledRun>,
    /// A line written by ctx, not by a program.
    #[serde(default)]
    pub event: bool,
    /// The row soft-wraps into the next one (copying joins them).
    #[serde(default)]
    pub wraps: bool,
    /// Hyperlinks a program made (OSC 8) on this row.
    #[serde(default)]
    pub links: Vec<LinkSpan>,
}

/// An OSC 8 hyperlink: columns `start..end` of a row open `uri`.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct LinkSpan {
    pub start: u16,
    pub end: u16,
    pub uri: String,
}

#[derive(Deserialize, Debug, Clone, PartialEq, Default)]
#[serde(from = "Run")]
pub struct StyledRun {
    pub text: String,
    pub style: CellStyle,
    /// For each cell, where its text starts (a byte offset into `text`) and how many columns it
    /// takes. Empty when every character is one cell of width 1 (or 2 when `style` is wide).
    /// Text is placed by this, never by a Unicode width table of the app's own.
    pub cells: Vec<[u16; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellStyle {
    pub foreground: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
    /// Bit flags: 1 bold, 2 italic, 4 faint, 8 underline, 16 inverse, 32 strikethrough,
    /// 64 invisible, 128 blink, 256 wide (each character takes two cells).
    pub flags: u16,
}

/// A run as it's written: the style's words are there when true.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Run {
    text: String,
    foreground: Option<[u8; 3]>,
    background: Option<[u8; 3]>,
    bold: bool,
    italic: bool,
    faint: bool,
    underline: bool,
    inverse: bool,
    strikethrough: bool,
    invisible: bool,
    blink: bool,
    wide: bool,
    cells: Vec<[u16; 2]>,
}

impl From<Run> for StyledRun {
    fn from(r: Run) -> StyledRun {
        let bits = [r.bold, r.italic, r.faint, r.underline, r.inverse, r.strikethrough, r.invisible, r.blink, r.wide];
        let flags = bits.iter().enumerate().fold(0, |f, (i, on)| f | (*on as u16) << i);
        let style = CellStyle { foreground: r.foreground, background: r.background, flags };
        StyledRun { text: r.text, style, cells: r.cells }
    }
}

// ---------------------------------------------------------------------------------------------
// Lines to ctx
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum WindowRef {
    Number(u64),
    Name(String),
    /// A window made for this request.
    New,
}

/// What the app asks. Tabs of other accounts have their [`place`] as number until the request is
/// sent to that account's server.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Send the screens of these tabs, and no others.
    Watch {
        tabs: Vec<u64>,
    },
    Input {
        tab: u64,
        input: AppInput,
    },
    /// The colours of the window showing this tab.
    SetLook {
        tab: u64,
        look: Look,
    },
    /// Scrollback lines. `from` is a line number; `None` means the last `count` lines.
    History {
        tab: u64,
        from: Option<u64>,
        count: u32,
    },
    /// Find text in one tab (scrollback and screen), in capitals or not.
    SearchTab {
        tab: u64,
        text: String,
        limit: u32,
    },
    /// A closed tab's saved commands and output, with colours.
    SavedTab {
        tab: u64,
    },
    /// The processes running in a tab.
    Processes {
        tab: u64,
    },
    /// What you usually start tabs with.
    Starters {
        limit: u32,
    },
    Accounts,
    /// Give other accounts' tabs a place in your windows, and drop the places of `gone`.
    Place {
        tabs: Vec<u64>,
        gone: Vec<u64>,
    },
    // The rest are `ctx` sentences.
    ListClosedTabs {
        limit: u32,
    },
    ListActivity {
        limit: u32,
    },
    Find {
        text: String,
        limit: u32,
    },
    OpenWindow {
        folder: Option<String>,
    },
    OpenTab {
        window: u64,
        folder: Option<String>,
    },
    CloseTab {
        tab: u64,
        without_asking: bool,
    },
    CloseWindow {
        window: u64,
        without_asking: bool,
    },
    RenameTab {
        tab: u64,
        to: String,
    },
    Move {
        tab: u64,
        to: WindowRef,
        position: Option<u32>,
    },
    Reopen {
        tab: u64,
    },
    ReopenLastSession,
    Type {
        tab: u64,
        text: String,
    },
    Clear {
        tab: u64,
    },
}

/// The colours a tab is drawn with.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    /// 16 ANSI colours (the rest of the 256-colour palette is the standard cube and greys).
    pub palette: Vec<[u8; 3]>,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u8; 3],
    /// Dark appearance (answered to programs that ask for the colour scheme).
    pub dark: bool,
    /// The cursor to use until a program asks for another (DECSCUSR).
    pub cursor_shape: CursorShape,
    pub cursor_blink: bool,
}

/// What the person does in a tab.
#[derive(Debug, Clone, PartialEq)]
pub enum AppInput {
    /// A key with modifiers, named the way `ctx press` names keys (`enter`, `ctrl-c`, `a`).
    Key {
        key: String,
        text: Option<String>,
    },
    Text(String),
    Paste(String),
    Resize {
        columns: u16,
        rows: u16,
    },
    Focus(bool),
    /// A mouse event for a program that asked for mouse reports.
    Mouse(MouseInput),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseInput {
    pub action: MouseAction,
    /// 1 left, 2 right, 3 middle, 4 wheel up, 5 wheel down; 0 for motion with nothing pressed.
    pub button: u8,
    /// Cell position (0-based).
    pub column: u16,
    pub row: u16,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// A sentence: its words, and `{text}` for what the person or a program wrote.
macro_rules! sentence {
    ($($part:expr),*) => { json!({ "sentence": [$($part),*] }) };
}

fn text(t: &str) -> Value {
    json!({ "text": t })
}

impl Request {
    /// The request as a line's object.
    pub fn line(&self) -> Value {
        match self {
            Request::Watch { tabs } => json!({ "watch": { "tabs": tabs } }),
            Request::Input { tab, input } => input.line(*tab),
            Request::SetLook { tab, look: l } => json!({ "look": {
                "tab": tab, "palette": l.palette, "foreground": l.foreground, "background": l.background,
                "cursor": l.cursor, "dark": l.dark, "cursor_shape": l.cursor_shape.word(),
                "cursor_blink": l.cursor_blink,
            } }),
            Request::History { tab, from, count } => {
                json!({ "history": { "tab": tab, "from": from, "count": count } })
            }
            Request::SearchTab { tab, text, limit } => {
                json!({ "search": { "tab": tab, "text": text, "limit": limit } })
            }
            Request::SavedTab { tab } => json!({ "saved": { "tab": tab } }),
            Request::Processes { tab } => json!({ "processes": { "tab": tab } }),
            Request::Starters { limit } => json!({ "starters": { "limit": limit } }),
            Request::Accounts => json!({ "accounts": {} }),
            Request::Place { tabs, gone } => json!({ "place": { "tabs": tabs, "gone": gone } }),
            Request::ListClosedTabs { limit } => sentence!["list", "closed", "tabs", "up", "to", limit.to_string()],
            Request::ListActivity { limit } => sentence!["list", "activity", "up", "to", limit.to_string()],
            Request::Find { text: t, limit } => sentence!["find", text(t), "up", "to", limit.to_string()],
            Request::OpenWindow { folder } => at(vec![json!("open"), json!("window")], folder),
            Request::OpenTab { window, folder } => {
                let window = window.to_string();
                at(["open", "tab", "in", "window", &window].map(Value::from).into(), folder)
            }
            Request::CloseTab { tab, without_asking } => close("tab", *tab, *without_asking),
            Request::CloseWindow { window, without_asking } => close("window", *window, *without_asking),
            Request::RenameTab { tab, to } => sentence!["rename", "tab", tab.to_string(), "to", text(to)],
            Request::Move { tab, to, position } => {
                let mut words = vec![json!("move"), json!("tab"), json!(tab.to_string()), json!("to")];
                match to {
                    WindowRef::Number(n) => words.extend([json!("window"), json!(n.to_string())]),
                    WindowRef::Name(n) => words.extend([json!("window"), text(n)]),
                    WindowRef::New => words.extend([json!("new"), json!("window")]),
                }
                if let Some(p) = position {
                    words.extend([json!("position"), json!(p.to_string())]);
                }
                json!({ "sentence": words })
            }
            Request::Reopen { tab } => sentence!["reopen", "tab", tab.to_string()],
            Request::ReopenLastSession => sentence!["reopen", "tabs", "from", "last", "session"],
            Request::Type { tab, text: t } => sentence!["type", text(t), "into", "tab", tab.to_string()],
            Request::Clear { tab } => sentence!["clear", "tab", tab.to_string()],
        }
    }

    /// How its answer is read.
    pub fn asked(&self) -> Asked {
        Asked(match self {
            Request::History { .. } => |t| read(t, Output::History),
            Request::SearchTab { .. } => |t| read(t, Output::TabMatches),
            Request::SavedTab { .. } => |t| read(t, Output::Records),
            Request::Processes { .. } => |t| read(t, Output::Processes),
            Request::Starters { .. } => |t| read(t, Output::Starters),
            Request::Accounts => |t| read(t, |a: Accounts| Output::Accounts(a.accounts)),
            Request::ListClosedTabs { .. } => |t| read(t, Output::ClosedTabs),
            Request::ListActivity { .. } => |t| read(t, Output::Activity),
            Request::Find { .. } => |t| read(t, Output::Found),
            Request::OpenWindow { .. } | Request::OpenTab { .. } | Request::Reopen { .. } => {
                |t| read(t, Output::Opened)
            }
            _ => |t| read(t, Output::Done),
        })
    }
}

fn at(mut words: Vec<Value>, folder: &Option<String>) -> Value {
    if let Some(f) = folder {
        words.extend([json!("at"), text(f)]);
    }
    json!({ "sentence": words })
}

fn close(what: &str, number: u64, without_asking: bool) -> Value {
    let number = number.to_string();
    if without_asking {
        return sentence!["close", what, number, "without", "asking"];
    }
    sentence!["close", what, number]
}

impl AppInput {
    fn line(&self, tab: u64) -> Value {
        match self {
            AppInput::Key { key, text } => json!({ "key": { "tab": tab, "key": key, "text": text } }),
            AppInput::Text(text) => json!({ "text": { "tab": tab, "text": text } }),
            AppInput::Paste(text) => json!({ "paste": { "tab": tab, "text": text } }),
            AppInput::Resize { columns, rows } => json!({ "size": { "tab": tab, "columns": columns, "rows": rows } }),
            AppInput::Focus(on) => json!({ "focus": { "tab": tab, "focused": on } }),
            AppInput::Mouse(m) => {
                let action = match m.action {
                    MouseAction::Press => "press",
                    MouseAction::Release => "release",
                    MouseAction::Motion => "motion",
                };
                json!({ "mouse": {
                    "tab": tab, "action": action, "button": m.button, "column": m.column, "row": m.row,
                    "shift": m.shift, "alt": m.alt, "ctrl": m.ctrl,
                } })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(s: &str) -> Line {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn a_screen_is_read_as_ctx_documents_it() {
        let Some(News::Screen(u)) = line(
            r#"{"screen": {"tab": 3, "columns": 80, "rows": 24, "changed": [{"row": 0, "runs": [
                {"text": "é", "foreground": [205, 49, 49], "bold": true, "wide": true, "cells": [[0, 1]]},
                {"text": "x"}], "links": [{"start": 4, "end": 9, "uri": "https://a"}]}],
                "cursor": [2, 0], "cursor_visible": true, "cursor_shape": "bar", "cursor_blink": false,
                "title": null, "full_screen": false, "foreground": [0, 0, 0], "background": [255, 255, 255],
                "mouse_tracking": false, "at_prompt": true, "password_input": false, "history_first": 0,
                "history_end": 120, "something_new": 1}}"#,
        )
        .news() else {
            panic!()
        };
        let row = &u.changed[0];
        assert_eq!(row.runs[0].style, CellStyle { foreground: Some([205, 49, 49]), background: None, flags: 257 });
        assert_eq!((row.runs[0].cells.len(), &row.runs[1].style), (1, &CellStyle::default()));
        assert_eq!((row.links.len(), row.wraps, u.cursor_shape), (1, false, CursorShape::Bar));
        assert_eq!(u.default_background, [255; 3]);
        assert!(line(r#"{"weather": {"sunny": true}}"#).news().is_none());
    }

    #[test]
    fn answers_are_read_by_what_was_asked() {
        let r = Request::SearchTab { tab: 1, text: "x".into(), limit: 9 };
        let ok = line(
            r#"{"reply": {"id": 4, "ok": {"tab": 1, "more": false, "matches": [
                {"line": 7, "start": 1, "end": 2}, {"row": 3, "start": 0, "end": 1}]}}}"#,
        );
        let Response::Ok(Output::TabMatches(m)) = ok.reply.unwrap().read(r.asked()) else { panic!() };
        assert_eq!([m.matches[0].place, m.matches[1].place], [MatchPlace::History(7), MatchPlace::Screen(3)]);
        for (error, kind) in [("needs_confirmation", ErrorKind::NeedsConfirmation), ("new_one", ErrorKind::Other)] {
            let no = line(&format!(r#"{{"reply": {{"id": 4, "error": {{"error": "{error}", "message": "no"}}}}}}"#));
            let want = Response::Error(ErrorReply { error: kind, message: "no".into() });
            assert_eq!(no.reply.unwrap().read(r.asked()), want);
        }
    }

    #[test]
    fn what_a_person_wrote_is_never_a_word_of_the_sentence() {
        let r = Request::RenameTab { tab: 3, to: "to window 2".into() };
        assert_eq!(r.line(), json!({ "sentence": ["rename", "tab", "3", "to", { "text": "to window 2" }] }));
        let r = Request::Move { tab: 3, to: WindowRef::New, position: None };
        assert_eq!(r.line(), json!({ "sentence": ["move", "tab", "3", "to", "new", "window"] }));
        let r = Request::CloseWindow { window: 2, without_asking: true };
        assert_eq!(r.line(), json!({ "sentence": ["close", "window", "2", "without", "asking"] }));
    }
}
