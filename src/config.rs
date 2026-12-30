//! The settings the app needs, which it asks ctx for (`ctx list settings as json`). Its own are the
//! `[app]` section of ctx's `config.toml`; what's in there is checked here.

use crate::format::CursorShape;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub font: String,
    pub font_size: f64,
    /// The default theme for tabs: a built-in (`ghostty`, the default), `system` (Terminal.app's
    /// Basic, following macOS light/dark) or a theme file name. Each tab can choose its own.
    pub theme: String,
    /// The theme each new window starts with: a theme name, `random` (the default: a different one
    /// for each window, from `random_themes`), or empty for `theme`.
    pub new_window_theme: String,
    /// The theme each new tab (or pane) starts with, as `new_window_theme`. It's the tab's own, so
    /// it wins over its window's.
    pub new_tab_theme: String,
    /// What `random` chooses from (empty: the dark built-in themes).
    pub random_themes: Vec<String>,
    pub left_option_is_meta: bool,
    pub right_option_is_meta: bool,
    pub confirm_multiline_paste: bool,
    /// `block`, `bar` or `underline`.
    pub cursor: String,
    pub cursor_blink: bool,
    /// macOS: tabs share the title bar with the window's buttons (off: a normal title bar, the
    /// tabs under it).
    pub tabs_in_titlebar: bool,
    /// Each tab shows "name — folder" on one line, in a tab bar as short as macOS's own title bar
    /// (off: the name over the folder, in a taller bar).
    pub one_line_tabs: bool,
    /// What a click on the tab bar's + does: `menu` (the menu of choices), or one of its choices
    /// at once: `new_tab`, `new_window`, `reopen_tab`, or `top_starter` (the first "Start a tab
    /// with…" choice, else a new tab). A right-click always shows the menu.
    pub plus_button: String,
    /// Show each tab's close button all the time, not only under the pointer, so the title
    /// doesn't move when it appears.
    pub always_show_tab_close: bool,
    /// Shortcut overrides: action name → keys, e.g. `new_tab = "cmd-t"`.
    pub keys: BTreeMap<String, String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            font: "SF Mono".into(),
            font_size: 13.0,
            theme: "ghostty".into(),
            new_window_theme: "random".into(),
            new_tab_theme: String::new(),
            random_themes: Vec::new(),
            left_option_is_meta: true,
            right_option_is_meta: false,
            confirm_multiline_paste: true,
            cursor: "block".into(),
            cursor_blink: false,
            tabs_in_titlebar: true,
            one_line_tabs: false,
            plus_button: "menu".into(),
            always_show_tab_close: false,
            keys: BTreeMap::new(),
        }
    }
}

/// Everything the app wants to know of the settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    /// The file they're in; themes are beside it.
    pub file: PathBuf,
    pub app: AppConfig,
    pub keep_tabs_when_app_quits: bool,
    pub reopen_on_launch: String,
    pub agent_window_name: String,
    /// A problem with the file, shown once; defaults are used meanwhile.
    pub problem: Option<String>,
}

/// What `plus_button` can be.
pub const PLUS_BUTTON: &[&str] = &["menu", "new_tab", "new_window", "reopen_tab", "top_starter"];

impl AppConfig {
    pub fn read(app: &Value) -> Result<AppConfig, String> {
        let c = AppConfig::deserialize(app).map_err(|e| format!("[app] {e}"))?;
        if !["block", "bar", "underline"].contains(&c.cursor.as_str()) {
            return Err("[app] cursor must be \"block\", \"bar\" or \"underline\"".into());
        }
        if !PLUS_BUTTON.contains(&c.plus_button.as_str()) {
            return Err(format!("[app] plus_button must be one of {}", PLUS_BUTTON.join(", ")));
        }
        if !(6.0..=72.0).contains(&c.font_size) {
            return Err("[app] font_size must be between 6 and 72".into());
        }
        Ok(c)
    }

    /// What `random` picks from.
    pub fn random_pool(&self) -> Vec<String> {
        if self.random_themes.is_empty() {
            crate::theme::RANDOM_POOL.iter().map(|s| s.to_string()).collect()
        } else {
            self.random_themes.clone()
        }
    }

    pub fn cursor_shape(&self) -> CursorShape {
        match self.cursor.as_str() {
            "bar" => CursorShape::Bar,
            "underline" => CursorShape::Underline,
            _ => CursorShape::Block,
        }
    }
}

/// What `ctx list settings as json` answers. Settings it doesn't name are as ctx has them when
/// nobody chose.
#[derive(Deserialize)]
struct Answer {
    file: PathBuf,
    /// What's wrong with the file; the settings are then the defaults.
    problem: Option<String>,
    settings: Settings,
}

#[derive(Deserialize)]
struct Settings {
    keep_tabs_when_app_quits: bool,
    reopen_on_launch: String,
    agent_window_name: String,
    #[serde(default)]
    app: Value,
}

fn read(answer: Value) -> Result<Loaded, serde_json::Error> {
    let Answer { file, problem, settings: s } = serde_json::from_value(answer)?;
    let (app, wrong) = match &s.app {
        Value::Null => (AppConfig::default(), None),
        app => match AppConfig::read(app) {
            Ok(a) => (a, None),
            Err(e) => (AppConfig::default(), Some(format!("{}: {e}", file.display()))),
        },
    };
    Ok(Loaded {
        file,
        app,
        keep_tabs_when_app_quits: s.keep_tabs_when_app_quits,
        reopen_on_launch: s.reopen_on_launch,
        agent_window_name: s.agent_window_name,
        problem: problem.or(wrong),
    })
}

/// What ctx says the settings are.
pub fn ask() -> Result<Loaded, String> {
    crate::client::answer(&["list", "settings", "as", "json"]).and_then(|v| read(v).map_err(|e| e.to_string()))
}

/// When the file last changed (`None`: there is none).
pub fn changed(file: &Path) -> Option<SystemTime> {
    std::fs::metadata(file).and_then(|m| m.modified()).ok()
}

/// Ask ctx. Without one the app has its defaults (and says elsewhere that there's no ctx).
pub fn load() -> Loaded {
    ask().unwrap_or_else(|why| {
        eprintln!("CTX: no settings: {why}");
        Loaded {
            file: PathBuf::from(crate::client::home()).join(".config/ctx/config.toml"),
            app: AppConfig::default(),
            keep_tabs_when_app_quits: true,
            reopen_on_launch: "ask".into(),
            agent_window_name: "Agents".into(),
            problem: None,
        }
    })
}

/// The spec's example `[app]` section, written when ⌘, opens a config file that doesn't exist.
pub const EXAMPLE: &str = r#"[app]
font = "SF Mono"
font_size = 13
theme = "ghostty"           # ghostty, jet, midnight, forest, plum, ember, ocean, graphite, basic, basic-dark,
                            # system (Basic, following macOS light/dark), or a theme file name
new_window_theme = "random" # each new window's theme: a name, "random" (a different one each time), or "" for theme
new_tab_theme = ""          # the same for each new tab or pane (a tab's theme wins over its window's)
random_themes = []          # what "random" picks from; [] for the dark built-ins
left_option_is_meta = true
right_option_is_meta = false
confirm_multiline_paste = true
cursor = "block"            # block | bar | underline
cursor_blink = false
tabs_in_titlebar = true     # macOS: tabs share the title bar with the window's buttons
one_line_tabs = false       # true: "name — folder" on one line, in a bar as short as a title bar
plus_button = "menu"        # the + in the tab bar: menu, new_tab, new_window, reopen_tab or top_starter
always_show_tab_close = false   # true: every tab shows its close button, so titles don't shift on hover

# [app.keys]
# new_tab = "cmd-t"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings as ctx gives them when its file has this `[app]` section.
    fn parse(text: &str) -> Loaded {
        let mut app: Value = toml::from_str(text).unwrap();
        read(serde_json::json!({ "schema": 1, "file": "/c/config.toml", "problem": null, "settings": {
            "keep_tabs_when_app_quits": true, "reopen_on_launch": "ask", "agent_window_name": "Agents",
            "something_new": 1, "app": app["app"].take(),
        } }))
        .unwrap()
    }

    #[test]
    fn spec_example_parses() {
        let l = parse(EXAMPLE);
        assert_eq!(l.problem, None);
        assert_eq!(l.app, AppConfig::default());
        assert_eq!(l.reopen_on_launch, "ask");
    }

    #[test]
    fn values_and_errors() {
        let l = parse("[app]\nfont_size = 15\ncursor = \"bar\"\n[app.keys]\nnew_tab = \"cmd-shift-t\"\n");
        assert_eq!(l.problem, None);
        assert!(l.keep_tabs_when_app_quits && l.file.ends_with("config.toml"));
        assert_eq!(l.app.font_size, 15.0);
        assert_eq!(l.app.cursor_shape(), CursorShape::Bar);
        assert_eq!(l.app.keys.get("new_tab").map(String::as_str), Some("cmd-shift-t"));
        assert!(parse("[app]\ncursor = \"triangle\"").problem.is_some());
        assert!(parse("[app]\none_line_tabs = true").app.one_line_tabs);
        let l = parse("[app]\nnew_window_theme = \"random\"\nrandom_themes = [\"jet\", \"plum\"]\n");
        assert_eq!(l.problem, None);
        assert_eq!(l.app.new_window_theme, "random");
        assert_eq!(l.app.random_themes, vec!["jet".to_string(), "plum".to_string()]);
        let l = parse("[app]\nplus_button = \"new_window\"\nalways_show_tab_close = true\n");
        assert_eq!(l.problem, None);
        assert_eq!(l.app.plus_button, "new_window");
        assert!(l.app.always_show_tab_close);
        assert!(parse("[app]\nplus_button = \"dance\"").problem.is_some());
        assert!(parse("[app]\nfontsize = 3").problem.is_some());
        // A broken file still gives usable defaults.
        assert_eq!(parse("[app]\nfont_size = 400").app, AppConfig::default());
    }
}
