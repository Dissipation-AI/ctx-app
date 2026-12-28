//! Agents in the app: the list (from `ctx-fence list agents as json`), their colours, and running
//! `ctx-fence` sentences about them. The app never changes accounts or permissions itself: every
//! change is a sentence run as you, so ctx-fence is the one place the rules live.

use super::{App, plat, with_app};
use crate::render::Rgb;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Agent {
    pub name: String,
    pub full_name: String,
    pub home: String,
    pub locked: bool,
    /// The colour in ctx-fence's record, if set.
    pub colour: Option<String>,
    /// Other agents that see its tabs.
    pub watchers: Vec<Watcher>,
    /// Paths of yours it was given: (path, it may write, the OS still has it so).
    pub grants: Vec<(String, bool, bool)>,
    pub warnings: Vec<String>,
    /// As ctx-fence spells it: `8G`.
    pub memory: Option<String>,
    pub processes: Option<u64>,
    /// The spaces it's in, and whether it may write there.
    pub spaces: Vec<(String, bool)>,
}

/// An agent that may see another's tabs.
#[derive(Clone, Debug, PartialEq)]
pub struct Watcher {
    pub name: String,
    /// It may write the other's home, so it also drives its tabs.
    pub administers: bool,
}

#[derive(Default)]
pub struct Agents {
    pub list: Vec<Agent>,
    pub at: Option<Instant>,
    pub loading: bool,
    /// Why the last listing failed.
    pub error: Option<String>,
}

/// Parse `ctx-fence list agents as json`.
pub fn parse(json: &str) -> Vec<Agent> {
    #[derive(serde::Deserialize)]
    struct List {
        agents: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        name: String,
        kind: String,
        full_name: String,
        home: String,
        state: String,
        colour: Option<String>,
        limits: Limits,
        grants: Vec<Grant>,
        spaces: BTreeMap<String, String>,
        observers: Vec<String>,
        warnings: Vec<String>,
    }
    #[derive(serde::Deserialize)]
    struct Limits {
        memory: Option<String>,
        processes: Option<u64>,
    }
    #[derive(serde::Deserialize)]
    struct Grant {
        path: String,
        write: bool,
        holds: bool,
    }
    let Ok(l) = serde_json::from_str::<List>(json) else { return Vec::new() };
    let agents: Vec<&Entry> = l.agents.iter().filter(|a| a.kind == "agent").collect();
    agents
        .iter()
        .map(|a| {
            let writes_home = |o: &&&Entry| o.name != a.name && o.grants.iter().any(|g| g.write && g.path == a.home);
            let administers =
                agents.iter().filter(writes_home).map(|o| Watcher { name: o.name.clone(), administers: true });
            let mut watchers: Vec<Watcher> = administers.collect();
            for o in &a.observers {
                if !watchers.iter().any(|w| w.name == *o) {
                    watchers.push(Watcher { name: o.clone(), administers: false });
                }
            }
            Agent {
                name: a.name.clone(),
                full_name: a.full_name.clone(),
                home: a.home.clone(),
                locked: a.state == "locked",
                colour: a.colour.clone(),
                watchers,
                grants: a.grants.iter().map(|g| (g.path.clone(), g.write, g.holds)).collect(),
                warnings: a.warnings.clone(),
                memory: a.limits.memory.clone(),
                processes: a.limits.processes,
                spaces: a.spaces.iter().map(|(s, access)| (s.clone(), access == "write")).collect(),
            }
        })
        .collect()
}

/// An agent's colour: its own (a name or `#rrggbb`), else one picked from its name, so the same
/// agent always has the same colour.
pub fn colour(name: &str, own: Option<&str>) -> Rgb {
    if let Some(c) = own.and_then(named_or_hex) {
        return c;
    }
    const PALETTE: [&str; 8] = ["teal", "orange", "violet", "green", "pink", "blue", "amber", "red"];
    let h = name.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    named_or_hex(PALETTE[(h % PALETTE.len() as u64) as usize]).unwrap_or([0x2a, 0xa1, 0x98])
}

fn named_or_hex(s: &str) -> Option<Rgb> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#')
        && hex.len() == 6
    {
        let n = u32::from_str_radix(hex, 16).ok()?;
        return Some([(n >> 16) as u8, (n >> 8) as u8, n as u8]);
    }
    Some(match s.to_ascii_lowercase().as_str() {
        "teal" => [0x2a, 0xa1, 0x98],
        "orange" => [0xe0, 0x7b, 0x39],
        "violet" | "purple" => [0x8e, 0x6c, 0xd8],
        "green" => [0x4c, 0xa8, 0x5a],
        "pink" => [0xd6, 0x5d, 0x9e],
        "blue" => [0x3d, 0x8b, 0xd9],
        "amber" | "yellow" => [0xc9, 0x9a, 0x2e],
        "red" => [0xd0, 0x4a, 0x4a],
        _ => return None,
    })
}

fn program(name: &str) -> Option<std::path::PathBuf> {
    if name == "ctx" {
        return plat::install::ctx_program();
    }
    // A build of ctx being tested (`CTX_BIN`) comes with its own ctx-fence.
    let tested = std::env::var_os("CTX_BIN").and_then(|p| Some(std::path::Path::new(&p).parent()?.to_path_buf()));
    tested
        .into_iter()
        .chain(["/usr/local/bin", "/usr/bin"].map(Into::into))
        .map(|d: std::path::PathBuf| d.join(name))
        .find(|p| p.exists())
}

/// Run a sentence of `ctx` or `ctx-fence` as you, off the main thread; `then` gets (succeeded,
/// stdout, stderr).
pub fn run(
    name: &'static str,
    args: Vec<String>,
    env: Option<(String, String)>,
    then: impl FnOnce(&mut App, bool, String, String) + 'static,
) {
    let then = SendBox(Box::new(then));
    std::thread::spawn(move || {
        let r = match program(name) {
            Some(p) => std::process::Command::new(p)
                .args(&args)
                .envs(env)
                .stdin(std::process::Stdio::null())
                .output()
                .map(|o| {
                    (
                        o.status.success(),
                        String::from_utf8_lossy(&o.stdout).into_owned(),
                        String::from_utf8_lossy(&o.stderr).into_owned(),
                    )
                })
                .unwrap_or_else(|e| (false, String::new(), format!("couldn't run {name}: {e}"))),
            None => (false, String::new(), format!("{name} isn't installed (ctx's scripts/install.sh does it).")),
        };
        plat::post_from_any_thread(Box::new(move || {
            let then = then;
            with_app(move |app| (then.0)(app, r.0, r.1, r.2));
        }));
    });
}

type Then = Box<dyn FnOnce(&mut App, bool, String, String)>;
struct SendBox(Then);
// SAFETY: the closure is only called on the main thread, where it was made.
unsafe impl Send for SendBox {}

impl App {
    /// Refresh the agents list unless it's fresh; `force` refreshes now.
    pub fn refresh_agents(&mut self, force: bool) {
        if self.agents.loading || (!force && self.agents.at.is_some_and(|t| t.elapsed() < Duration::from_secs(5))) {
            return;
        }
        self.agents.loading = true;
        run("ctx-fence", words(&["list", "agents", "as", "json"]), None, |app, ok, out, err| {
            app.agents.loading = false;
            app.agents.at = Some(Instant::now());
            app.agents.error = (!ok).then(|| err.trim().to_string());
            if ok {
                let mut list = parse(&out);
                for a in &mut list {
                    a.warnings.extend(app.servers.trouble.get(&a.name).map(|(_, why)| why.clone()));
                }
                if list != app.agents.list {
                    app.agents.list = list;
                    for w in app.wins.values_mut() {
                        w.dirty = Some(super::Dirty::All);
                    }
                    app.redraw_dirty();
                }
            }
            app.refresh_open_menus();
        });
    }

    /// The colour of agent `name`'s tabs.
    pub fn agent_colour(&self, name: &str) -> Rgb {
        colour(name, self.agents.list.iter().find(|a| a.name == name).and_then(|a| a.colour.as_deref()))
    }

    /// Run a sentence about agents and show what it says; then refresh the list.
    pub fn agent_sentence(&mut self, args: Vec<String>) {
        run("ctx-fence", args, None, |app, ok, out, err| {
            if !ok {
                app.error(err.trim());
            } else if !out.trim().is_empty() {
                app.alert("ctx-fence", out.trim());
            }
            app.refresh_agents(true);
        });
    }

    /// Add `agent` to `space`, making the space first if there isn't one (making one that
    /// exists fails harmlessly; if making it failed for another reason, adding says so).
    pub fn join_space(&mut self, agent: String, space: String) {
        run("ctx-fence", words(&["make", "space", &space]), None, move |_, _, _, made_err| {
            let made_err = made_err.trim().to_string();
            let join = words(&["allow", "agent", &agent, "to", "write", "space", &space]);
            run("ctx-fence", join, None, move |app, ok, out, err| {
                if !ok {
                    let mut msg = err.trim().to_string();
                    if !made_err.is_empty() {
                        msg = format!("{msg}\n{made_err}");
                    }
                    app.error(&msg);
                } else if !out.trim().is_empty() {
                    app.alert("ctx-fence", out.trim());
                }
                app.refresh_agents(true);
            });
        });
    }
}

/// Words for a sentence, without the program name.
fn words(s: &[&str]) -> Vec<String> {
    s.iter().map(|w| w.to_string()).collect()
}

impl App {
    /// The agent the Agents panel in window `w` shows.
    fn panel_agent(&self, w: u64) -> Option<Agent> {
        let name = self.wins.get(&w)?.panel.as_ref()?.agent.clone()?;
        self.agents.list.iter().find(|a| a.name == name).cloned()
    }

    /// Lines the editor shows in window `w`.
    pub fn editor_rows(&mut self, w: u64) -> usize {
        let Some(area) = self.panel_area(w) else { return 1 };
        let inner = super::panels::editor_area(super::panels::body_of(area));
        self.with_panel_ctx(w, |_, ctx| ((inner.h - 12.0) / (ctx.mono.cell_h / ctx.scale)).floor().max(1.0) as usize)
            .unwrap_or(1)
    }

    /// A click in the editor: put the caret there.
    pub fn editor_click(&mut self, w: u64, x: f64, y: f64) {
        let Some(area) = self.panel_area(w) else { return };
        let inner = super::panels::editor_area(super::panels::body_of(area));
        let Some((cw, ch)) =
            self.with_panel_ctx(w, |_, ctx| (ctx.mono.cell_w / ctx.scale, ctx.mono.cell_h / ctx.scale))
        else {
            return;
        };
        let col = ((x - inner.x - 8.0) / cw).round().max(0.0) as usize;
        let row = ((y - inner.y - 6.0) / ch).floor().max(0.0) as usize;
        if let Some(win) = self.wins.get_mut(&w)
            && let Some(e) = win.panel.as_mut().and_then(|p| p.editor.as_mut())
        {
            e.click(row, col);
            win.focus = super::Focus::Panel;
            win.dirty = Some(super::Dirty::All);
        }
        self.redraw_dirty();
    }

    fn set_editor(&mut self, w: u64, e: Option<super::editor::Editor>) {
        if let Some(win) = self.wins.get_mut(&w)
            && let Some(p) = win.panel.as_mut()
        {
            p.editor = e;
            win.focus = super::Focus::Panel;
            win.dirty = Some(super::Dirty::All);
        }
        self.redraw_dirty();
    }

    fn save_editor(&mut self, w: u64) -> bool {
        let Some(e) = self.wins.get_mut(&w).and_then(|x| x.panel.as_mut()).and_then(|p| p.editor.as_mut()) else {
            return true;
        };
        match std::fs::write(&e.path, e.text()) {
            Ok(()) => {
                e.changed = false;
                if let Some(win) = self.wins.get_mut(&w) {
                    win.dirty = Some(super::Dirty::All);
                }
                self.redraw_dirty();
                true
            }
            Err(err) => {
                let path = e.path.clone();
                self.error(&format!("Couldn't save {path}: {err}"));
                false
            }
        }
    }

    /// A button in the Agents panel.
    pub fn agent_act(&mut self, w: u64, act: super::panels::AgentAct) {
        use super::panels::AgentAct as A;
        let Some(a) = self.panel_agent(w) else { return };
        let name = a.name.clone();
        match act {
            A::OpenTab => self.new_tab_as(w, name),
            A::Edit(n) => {
                let file = if n == 0 { "CLAUDE.md" } else { "AGENTS.md" };
                let path = format!("{}/{file}", a.home);
                let text = match std::fs::read_to_string(&path) {
                    Ok(t) => t,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                    Err(e) => return self.error(&format!("Couldn't read {path}: {e}")),
                };
                self.set_editor(w, Some(super::editor::Editor::new(&name, &path, &text)));
            }
            A::Save => {
                self.save_editor(w);
            }
            A::CloseEditor => {
                let changed = self
                    .wins
                    .get(&w)
                    .and_then(|x| x.panel.as_ref())
                    .and_then(|p| p.editor.as_ref())
                    .is_some_and(|e| e.changed);
                if !changed {
                    return self.set_editor(w, None);
                }
                self.ask(
                    "Save the changes?",
                    "The instructions were edited.",
                    "Save",
                    "Don't Save",
                    move |app, save| {
                        if !save || app.save_editor(w) {
                            app.set_editor(w, None);
                        }
                    },
                );
            }
            A::Text => {}
            A::Share => {
                let buttons = vec!["Read".to_string(), "Read and write".to_string(), "Cancel".to_string()];
                let text = format!(
                    "A file or folder of yours for {name} (e.g. ~/Context/career). It may read it, or also write it."
                );
                self.ask_with(
                    &format!("Share with {name}"),
                    &text,
                    buttons,
                    Some(String::new()),
                    move |app, b, path| {
                        let path = path.trim().to_string();
                        if path.is_empty() || !matches!(b, Some(0 | 1)) {
                            return;
                        }
                        let how = if b == Some(1) { "write" } else { "read" };
                        let path = match path.strip_prefix('~') {
                            Some(rest) => crate::client::home() + rest,
                            None => path,
                        };
                        app.agent_sentence(words(&["allow", "agent", &name, "to", how, &path]));
                    },
                );
            }
            A::Administer => {
                let others: Vec<String> =
                    self.agents.list.iter().filter(|x| x.name != name).map(|x| x.name.clone()).collect();
                let text = format!(
                    "Which agent? ({}). An observer sees {name}'s tabs. An administrator also drives them, and may read and change everything in {name}'s home.",
                    if others.is_empty() { "there are no others yet".to_string() } else { others.join(", ") }
                );
                let buttons = vec!["Administer".to_string(), "Only see its tabs".to_string(), "Cancel".to_string()];
                self.ask_with(
                    &format!("Let an agent look after {name}"),
                    &text,
                    buttons,
                    Some(String::new()),
                    move |app, b, who| {
                        let who = who.trim().to_string();
                        if who.is_empty() || !matches!(b, Some(0 | 1)) {
                            return;
                        }
                        let sentence = if b == Some(0) {
                            words(&["allow", "agent", &who, "to", "write", &a.home])
                        } else {
                            words(&["allow", "agent", &who, "to", "observe", "agent", &name])
                        };
                        app.agent_sentence(sentence);
                    },
                );
            }
            A::Memory => self.prompt(
                &format!("Memory for {name}"),
                "Across everything it runs, e.g. 8G or 512M.",
                a.memory.as_deref().unwrap_or_default(),
                move |app, v| {
                    // (A person may well write "8 GB".)
                    let size = v.unwrap_or_default().to_uppercase().replace([' ', 'B'], "");
                    if !size.is_empty() {
                        app.limit(&name, Some(size), a.processes);
                    }
                },
            ),
            A::Processes => self.prompt(
                &format!("Processes for {name}"),
                "How many it may run at once, e.g. 200.",
                &a.processes.map(|n| n.to_string()).unwrap_or_default(),
                move |app, v| match v.map(|v| v.trim().parse::<u64>()) {
                    Some(Ok(n)) => app.limit(&name, a.memory, Some(n)),
                    Some(Err(_)) => app.error("That isn't a number of processes."),
                    None => {}
                },
            ),
            A::NoLimits => self.agent_sentence(words(&["limit", "agent", &name, "to", "nothing"])),
            A::Lock if a.locked => self.agent_sentence(words(&["unlock", "agent", &name])),
            A::Lock => self.ask(
                &format!("Lock {name}?"),
                "Everything it runs stops, and nothing starts as it until you unlock it. Its files stay.",
                "Lock",
                "Cancel",
                move |app, yes| {
                    if yes {
                        app.agent_sentence(words(&["lock", "agent", &name]));
                    }
                },
            ),
            A::Remove => {
                let text = format!("This deletes the account {name}. Its home ({}) is archived.", a.home);
                self.ask(&format!("Remove {name}?"), &text, "Remove", "Cancel", move |app, yes| {
                    if yes {
                        app.agent_sentence(words(&["remove", "agent", &name]));
                    }
                });
            }
            A::Forbid(i) => {
                let Some(who) = a.watchers.get(i).cloned() else { return };
                let w = if who.administers {
                    words(&["forbid", "agent", &who.name, "to", "read", &a.home])
                } else {
                    words(&["forbid", "agent", &who.name, "to", "observe", "agent", &name])
                };
                self.agent_sentence(w);
            }
            A::TakeBack(i) => {
                let Some((path, _, _)) = a.grants.get(i).cloned() else { return };
                self.agent_sentence(words(&["forbid", "agent", &name, "to", "read", &path]));
            }
            A::JoinSpace => {
                let text = format!(
                    "The space's name. {name} and the other agents in it share its folder; a space that doesn't exist yet is made. Tabs {name} opens after this can use it."
                );
                self.ask_with(
                    &format!("Add {name} to a space"),
                    &text,
                    vec!["Add".to_string(), "Cancel".to_string()],
                    Some(String::new()),
                    move |app, b, space| {
                        let space = space.trim().to_string();
                        if space.is_empty() || b != Some(0) {
                            return;
                        }
                        app.join_space(name.clone(), space);
                    },
                );
            }
            A::LeaveSpace(i) => {
                let Some((space, _)) = a.spaces.get(i).cloned() else { return };
                self.agent_sentence(words(&["forbid", "agent", &name, "to", "read", "space", &space]));
            }
        }
    }

    /// Set both limits: a `ctx-fence limit` sentence replaces all of an agent's.
    fn limit(&mut self, name: &str, memory: Option<String>, processes: Option<u64>) {
        let parts = [memory.map(|m| format!("{m} of memory")), processes.map(|n| format!("{n} processes"))];
        let limits = parts.into_iter().flatten().collect::<Vec<_>>().join(" and ");
        let mut w = words(&["limit", "agent", name, "to"]);
        w.extend(limits.split(' ').map(str::to_string));
        self.agent_sentence(w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ctx_fences_list() {
        let agent = |name: &str, more: &str| {
            format!(
                r#"{{"name":"{name}","kind":"agent","full_name":"","uid":601,"home":"/Users/{name}","state":"active","colour":null,"limits":{{"memory":"8G","swap":null,"disk":null,"processes":50,"cpu_weight":null}},"spaces":{{"research":"write"}},"projects":{{}},"manages":[],"warnings":[],{more}}}"#
            )
        };
        let mail = agent(
            "mail",
            r##""observers":["boss","eye"],"grants":[{"path":"/Users/c/x","write":false,"holds":true}]"##,
        );
        let boss = agent("boss", r#""observers":[],"grants":[{"path":"/Users/mail","write":true,"holds":true}]"#);
        let you = agent("c", r#""observers":[],"grants":[]"#).replace(r#""kind":"agent""#, r#""kind":"human""#);
        let a = parse(&format!(r#"{{"schema":1,"agents":[{mail},{boss},{you}]}}"#));
        assert_eq!(a.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["mail", "boss"], "people aren't agents");
        assert_eq!((a[0].memory.as_deref(), a[0].processes), (Some("8G"), Some(50)));
        let w = |name: &str, administers| Watcher { name: name.into(), administers };
        assert_eq!(a[0].watchers, [w("boss", true), w("eye", false)]);
        assert_eq!(a[0].grants, [("/Users/c/x".to_string(), false, true)]);
        assert_eq!(a[0].spaces, [("research".to_string(), true)]);
    }

    #[test]
    fn colours_are_stable_and_own_colours_win() {
        assert_eq!(colour("mail", None), colour("mail", None));
        assert_eq!(colour("mail", Some("#102030")), [0x10, 0x20, 0x30]);
        assert_eq!(colour("mail", Some("teal")), [0x2a, 0xa1, 0x98]);
    }
}
