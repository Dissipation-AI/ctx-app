//! Several servers, one set of windows (SPEC). Your own server keeps the windows and your tabs;
//! each agent's account runs its own server with its own tabs, and this connects to every one the
//! operating system lets it. Agents' tabs carry place ids ([`peer::place`]: the account and the
//! number) everywhere in the app, so a request finds its server by the tab it names.
//!
//! Which account a server belongs to comes from the kernel. What it sends doesn't: see `client`.

use super::{App, plat, with_app};
use crate::client::{Client, Event};
use ctx_protocol::peer::{self, Account, NoLink};
use ctx_protocol::*;
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// The state of a tab whose server is gone.
pub const ENDED: &str = "ended";

/// How often to look for agents' servers that have started.
const LOOK_EVERY_MS: u64 = 5000;

/// An agent's server.
struct Server {
    name: String,
    /// `None` once it's gone; its tabs then show that they ended.
    client: Option<Client>,
    events: Receiver<Event>,
    /// Its tabs, by place id. `None` until its first list arrives.
    tabs: Option<Vec<TabInfo>>,
    subscribed: Vec<u64>,
}

#[derive(Default)]
pub struct Servers {
    all: BTreeMap<u32, Server>,
    /// Your own server's list as it came: its tabs, and the places of agents' tabs.
    own: Option<TabList>,
    /// The places last asked for and dropped at your server, so each is asked once.
    asked: (Vec<u64>, Vec<u64>),
    scanning: bool,
    /// Look again when the scan that's running is done.
    again: bool,
    /// The first look at who's there is over, so the first list can be shown whole.
    looked: bool,
    waiting: bool,
    ticking: bool,
    /// Servers that couldn't be used, when, and why.
    pub trouble: HashMap<String, (Instant, String)>,
    /// Tabs to show once they're listed, and whether to bring the window forward.
    show: Vec<(u64, bool, Instant)>,
}

/// The server a request goes to (`None`: your own), by the tab it names; the tab's id then becomes
/// the number that server knows it by.
fn route(r: &mut Request) -> Option<(u32, u64)> {
    let n = match r {
        Request::CloseTab { tab: TabRef::Number(n), .. }
        | Request::RenameTab { tab: TabRef::Number(n), .. }
        | Request::Clear { tab: TabRef::Number(n) }
        | Request::Type { tab: TabRef::Number(n), .. }
        | Request::Processes { tab: TabRef::Number(n) }
        | Request::SavedTab { tab: n }
        | Request::History { tab: n, .. }
        | Request::SearchTab { tab: n, .. }
        | Request::Input { tab: n, .. }
        | Request::SetLook { tab: n, .. }
        | Request::Reopen { tab: n } => n,
        _ => return None,
    };
    let id = *n;
    let (uid, number) = peer::split(id);
    *n = number;
    uid.map(|u| (u, id))
}

/// What an agent's server answered, with its tabs by place id.
fn ours(uid: u32, name: &str, r: Response) -> Response {
    let place = |n: u64| peer::place(uid, n).unwrap_or(0);
    let Response::Ok(mut o) = r else { return r };
    match &mut o {
        Output::Opened(x) => x.tab = x.tab.map(place),
        Output::ClosedTabs(c) => c.tabs.iter_mut().for_each(|t| t.number = place(t.number)),
        Output::Found(f) => f.hits.iter_mut().for_each(|h| {
            h.tab = place(h.tab);
            h.owner = Some(name.to_string());
        }),
        Output::Activity(a) => a.entries.iter_mut().for_each(|e| theirs(uid, name, e)),
        _ => {}
    }
    Response::Ok(o)
}

/// An entry of an agent's activity log: which tab, and that it's that agent's word.
fn theirs(uid: u32, name: &str, e: &mut ActivityEntry) {
    e.tab = e.tab.and_then(|t| peer::place(uid, t));
    e.client = format!("{name}: {}", e.client);
}

/// `tab 4`, or `tab 4 of email-agent`.
pub fn tab_words(id: u64) -> String {
    thread_local! {
        // Drawing asks for each row; the directory service is slow.
        static NAMES: std::cell::RefCell<HashMap<u32, String>> = Default::default();
    }
    match peer::split(id) {
        (None, n) => format!("tab {n}"),
        (Some(uid), n) => NAMES.with_borrow_mut(|names| {
            let name = names
                .entry(uid)
                .or_insert_with(|| peer::account_of(uid).map_or_else(|| format!("account {uid}"), |a| a.name));
            format!("tab {n} of {name}")
        }),
    }
}

/// A server's list as the app keeps it: every tab by place id, owned by the server's account.
fn listed(uid: u32, name: &str, l: &TabList) -> Vec<TabInfo> {
    let l = peer::cleaned(l).unwrap_or(TabList { windows: Vec::new(), unanswered: Vec::new() });
    let short = |s: &mut String, n: usize| {
        if let Some((i, _)) = s.char_indices().nth(n) {
            s.truncate(i);
        }
    };
    l.windows
        .into_iter()
        .flat_map(|w| w.tabs)
        .filter_map(|mut t| {
            // (A child opens after its parent; anything else could make a circle.)
            t.parent = t.parent.filter(|p| *p < t.number).and_then(|p| peer::place(uid, p));
            t.number = peer::place(uid, t.number)?;
            t.owner = Some(name.to_string());
            short(&mut t.folder, 1000);
            for s in [&mut t.name, &mut t.title, &mut t.running, &mut t.remote_host, &mut t.remote_command] {
                s.iter_mut().for_each(|s| short(s, 300));
            }
            Some(t)
        })
        .collect()
}

/// Your windows with every agent's tab in its place; and which tabs have no place yet, and which
/// places have no tab any more.
fn merged(mut own: TabList, theirs: &BTreeMap<u32, &Vec<TabInfo>>) -> (TabList, Vec<u64>, Vec<u64>) {
    let find = |p: u64| theirs.get(&peer::split(p).0?)?.iter().find(|t| t.number == p);
    let placed: Vec<u64> = own.windows.iter().flat_map(|w| &w.places).copied().collect();
    let new = theirs.values().flat_map(|v| v.iter()).map(|t| t.number).filter(|n| !placed.contains(n)).collect();
    let gone = placed
        .iter()
        .copied()
        .filter(|p| peer::split(*p).0.is_some_and(|u| theirs.contains_key(&u)) && find(*p).is_none())
        .collect();
    for w in &mut own.windows {
        let mine = std::mem::take(&mut w.tabs);
        for p in &w.places {
            if let Some(t) = mine.iter().find(|t| t.number == *p) {
                w.tabs.push(t.clone());
            } else if let Some(t) = find(*p) {
                w.tabs.push(TabInfo { window: w.number, ..t.clone() });
            }
        }
    }
    own.windows.retain(|w| !w.tabs.is_empty());
    (own, new, gone)
}

impl App {
    // -----------------------------------------------------------------------------------------
    // Asking the right server
    // -----------------------------------------------------------------------------------------

    pub fn tell(&mut self, mut r: Request) {
        let c = match route(&mut r) {
            None => self.client.as_mut(),
            Some((uid, _)) => self.servers.all.get_mut(&uid).and_then(|s| s.client.as_mut()),
        };
        if let Some(c) = c {
            c.tell(r);
        }
    }

    pub fn input(&mut self, tab: u64, i: AppInput) {
        self.tell(Request::Input { tab, input: i });
    }

    /// Send a request and handle its reply later, without waiting for it.
    pub fn request(&mut self, sentence: &str, mut r: Request, then: impl FnOnce(&mut App, Response) + 'static) {
        let to = route(&mut r);
        // In a server's log its own tabs go by their numbers, and others' by agent too.
        let sentence = match (&to, &r) {
            (Some((_, id)), _) => sentence.replace(&id.to_string(), &peer::split(*id).1.to_string()),
            (None, Request::Move { tab: TabRef::Number(id), .. }) => {
                sentence.replace(&format!("tab {id}"), &tab_words(*id))
            }
            _ => sentence.to_string(),
        };
        self.send_to(to.map_or(0, |t| t.0), &sentence, r, then);
    }

    fn send_to(&mut self, uid: u32, sentence: &str, r: Request, then: impl FnOnce(&mut App, Response) + 'static) {
        let c = match uid {
            0 => self.client.as_mut(),
            uid => self.servers.all.get_mut(&uid).and_then(|s| s.client.as_mut()),
        };
        if let Some(c) = c {
            let id = c.send(sentence, r);
            self.callbacks.insert((uid, id), Box::new(then));
        }
    }

    /// Ask your server and every agent's: `then` gets each answer as it comes.
    pub fn request_all(&mut self, sentence: &str, r: Request, then: impl Fn(&mut App, Response) + Clone + 'static) {
        let running = self.servers.all.iter().filter(|(_, s)| s.client.is_some()).map(|(u, _)| *u);
        for uid in std::iter::once(0).chain(running).collect::<Vec<u32>>() {
            self.send_to(uid, sentence, r.clone(), then.clone());
        }
    }

    /// Send a request and wait for its reply (scrollback lines while scrolling: well under a
    /// millisecond on a local socket, and capped).
    pub fn ask_server(&mut self, sentence: &str, mut r: Request) -> Option<Response> {
        match route(&mut r) {
            None => self.client.as_mut()?.ask(sentence, r),
            Some((uid, _)) => self.servers.all.get_mut(&uid)?.client.as_mut()?.ask(sentence, r),
        }
    }

    /// Subscribe each agent's server to those of its tabs that are on screen.
    pub(super) fn subscribe_servers(&mut self, tabs: &[u64]) {
        for (uid, s) in &mut self.servers.all {
            let want: Vec<u64> =
                tabs.iter().map(|t| peer::split(*t)).filter(|(u, _)| *u == Some(*uid)).map(|(_, n)| n).collect();
            if want != s.subscribed
                && let Some(c) = s.client.as_mut()
            {
                c.tell(Request::Subscribe { tabs: want.clone() });
                s.subscribed = want;
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Finding them
    // -----------------------------------------------------------------------------------------

    /// Connect to the servers this account may use and isn't connected to, off the main thread.
    pub fn scan_servers(&mut self) {
        if self.servers.scanning {
            self.servers.again = true;
            return;
        }
        self.servers.scanning = true;
        if !std::mem::replace(&mut self.servers.ticking, true) {
            look_again_later();
        }
        self.servers.trouble.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(60));
        let skip: Vec<u32> = self.servers.all.iter().filter(|(_, s)| s.client.is_some()).map(|(u, _)| *u).collect();
        let troubled: Vec<String> = self.servers.trouble.keys().cloned().collect();
        std::thread::spawn(move || {
            let accounts = peer::reachable();
            // Each on its own thread: one that doesn't answer keeps only itself waiting.
            std::thread::scope(|scope| {
                for a in accounts.into_iter().filter(|a| !skip.contains(&a.uid) && !troubled.contains(&a.name)) {
                    scope.spawn(move || {
                        let r = Client::connect_to(&a, plat::wake);
                        plat::post_from_any_thread(Box::new(move || {
                            with_app(|app| app.server_found(a, r));
                        }));
                    });
                }
            });
            plat::post_from_any_thread(Box::new(|| {
                with_app(|app| {
                    app.servers.scanning = false;
                    app.servers.looked = true;
                    if std::mem::take(&mut app.servers.again) {
                        app.scan_servers();
                    }
                    app.merge_tabs();
                });
            }));
        });
    }

    fn server_found(&mut self, a: Account, r: Result<(Client, Receiver<Event>), NoLink>) {
        match r {
            Ok((mut client, events)) => {
                // Subscribing with nothing still sends the tab list.
                client.tell(Request::Subscribe { tabs: Vec::new() });
                // Whatever this shows of its tabs from before is asked for again.
                for (_, v) in self.views.iter_mut().filter(|(t, _)| peer::split(**t).0 == Some(a.uid)) {
                    v.asked_size = None;
                    v.look = None;
                    v.drawn.clear();
                }
                // A server that comes back takes the place of the one that ended.
                let tabs = self.servers.all.remove(&a.uid).and_then(|s| s.tabs);
                let s = Server { name: a.name, client: Some(client), events, tabs, subscribed: Vec::new() };
                self.servers.all.insert(a.uid, s);
            }
            Err(NoLink::NotRunning | NoLink::Denied) => {}
            Err(NoLink::Wrong(why)) => {
                eprintln!("CTX: the ctx server of {}: {why}", a.name);
                let why = format!("Its tabs can't be shown: {why}.");
                self.servers.trouble.insert(a.name, (Instant::now(), why));
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // What they send
    // -----------------------------------------------------------------------------------------

    /// Everything agents' servers sent since the last time.
    pub(super) fn drain_servers(&mut self) {
        let mut events = Vec::new();
        for (uid, s) in &self.servers.all {
            events.extend(s.events.try_iter().take(1024).map(|e| (*uid, s.name.clone(), e)));
        }
        let mut lists = false;
        for (uid, name, e) in events {
            let place = |n: u64| peer::place(uid, n);
            match e {
                Event::Stream(StreamOut::TabsChanged(l)) => {
                    let first = self.servers.all.get(&uid).is_some_and(|s| s.tabs.is_none());
                    let tabs = listed(uid, &name, &l);
                    if first {
                        // They were open before this looked: not new tabs to dress up.
                        self.known_tabs.extend(tabs.iter().map(|t| t.number));
                    }
                    if let Some(s) = self.servers.all.get_mut(&uid) {
                        s.tabs = Some(tabs);
                    }
                    lists = true;
                }
                Event::Stream(StreamOut::Screen(mut u)) => {
                    if let Some(p) = place(u.tab) {
                        u.tab = p;
                        self.on_stream(StreamOut::Screen(u));
                    }
                }
                Event::Stream(StreamOut::Show { tab }) => {
                    if let Some(p) = place(tab) {
                        self.show_when_listed(p, false);
                    }
                }
                Event::Stream(StreamOut::Activity(mut e)) => {
                    theirs(uid, &name, &mut e);
                    self.on_stream(StreamOut::Activity(e));
                }
                Event::Stream(s @ StreamOut::Clipboard { .. }) => self.on_stream(s),
                Event::Stream(_) => {}
                Event::Hand(id, what, file) => {
                    if let Some(c) = self.servers.all.get(&uid).and_then(|s| s.client.as_ref()) {
                        c.take(name, id, what, file);
                    }
                }
                Event::Reply(id, r) => {
                    if let Some(cb) = self.callbacks.remove(&(uid, id)) {
                        cb(self, ours(uid, &name, r));
                    }
                }
                Event::Disconnected(why) => {
                    eprintln!("CTX: the ctx server of {name}: {why}");
                    self.callbacks.retain(|(u, _), _| *u != uid);
                    if let Some(s) = self.servers.all.get_mut(&uid) {
                        s.client = None;
                        s.subscribed.clear();
                        for t in s.tabs.iter_mut().flatten() {
                            t.state = ENDED.into();
                            t.running = None;
                            t.pid = None;
                        }
                    }
                    lists = true;
                }
            }
        }
        if lists {
            self.merge_tabs();
        }
    }

    /// Your own server's list came.
    pub(super) fn own_tabs(&mut self, list: TabList) {
        let unknown = |p: &u64| peer::split(*p).0.is_some_and(|u| !self.servers.all.contains_key(&u));
        let look = !self.servers.looked || list.windows.iter().flat_map(|w| &w.places).any(unknown);
        self.servers.own = Some(list);
        if look {
            self.scan_servers();
        }
        self.merge_tabs();
    }

    /// Show your windows with agents' tabs in them, and keep their places at your server right.
    fn merge_tabs(&mut self) {
        let Some(own) = self.servers.own.clone() else { return };
        // At launch the first list waits a moment for agents' tabs, so a window comes back with the
        // tab it showed and its tiles.
        let answered = |s: &Server| s.client.is_none() || s.tabs.is_some();
        if self.first_list && !(self.servers.looked && self.servers.all.values().all(answered)) {
            if !std::mem::replace(&mut self.servers.waiting, true) {
                plat::after(
                    1000,
                    Box::new(|| {
                        with_app(|app| {
                            app.servers.waiting = false;
                            app.servers.looked = true;
                            app.servers.all.values_mut().for_each(|s| {
                                s.tabs.get_or_insert_default();
                            });
                            app.merge_tabs();
                        });
                    }),
                );
            }
            return;
        }
        let theirs = self.servers.all.iter().filter_map(|(u, s)| Some((*u, s.tabs.as_ref()?))).collect();
        let (list, new, gone) = merged(own, &theirs);
        if (!new.is_empty() || !gone.is_empty()) && self.servers.asked != (new.clone(), gone.clone()) {
            self.servers.asked = (new.clone(), gone.clone());
            let r = Request::Place { tabs: new, after: None, gone, show: false };
            self.send_to(0, "CTX (placing agents' tabs)", r, |_, _| {});
        }
        self.on_tabs(list);
        for (tab, activate, at) in std::mem::take(&mut self.servers.show) {
            if self.tab_info(tab).is_some() {
                self.show_tab(tab, activate);
            } else if at.elapsed() < Duration::from_secs(15) {
                self.servers.show.push((tab, activate, at));
            }
        }
    }

    /// Show a tab now, or once its server has listed it.
    pub(super) fn show_when_listed(&mut self, tab: u64, activate: bool) {
        if self.tab_info(tab).is_some() {
            return self.show_tab(tab, activate);
        }
        self.servers.show.push((tab, activate, Instant::now()));
        if peer::split(tab).0.is_some_and(|u| self.servers.all.get(&u).is_none_or(|s| s.client.is_none())) {
            self.scan_servers();
        }
    }

    /// Close a tab whose server is gone: only its place is left.
    pub(super) fn forget_ended(&mut self, tab: u64) {
        if let Some(s) = peer::split(tab).0.and_then(|u| self.servers.all.get_mut(&u)) {
            s.tabs.iter_mut().for_each(|v| v.retain(|t| t.number != tab));
        }
        self.merge_tabs();
    }
}

fn look_again_later() {
    plat::after(
        LOOK_EVERY_MS,
        Box::new(|| {
            with_app(|app| app.scan_servers());
            look_again_later();
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(n: u64, window: u64) -> TabInfo {
        TabInfo { parent: None, window, ..super::super::tests::info(n) }
    }

    fn own() -> TabList {
        let p = |n| peer::place(616, n).unwrap();
        let w = |number, tabs: &[u64], places: Vec<u64>| WindowInfo {
            number,
            name: None,
            tabs: tabs.iter().map(|n| tab(*n, number)).collect(),
            places,
        };
        TabList { windows: vec![w(1, &[4, 5], vec![4, p(4), 5]), w(2, &[], vec![p(9)])], unanswered: Vec::new() }
    }

    #[test]
    fn agents_tabs_take_their_places() {
        let of = |n: &[u64]| {
            let w = WindowInfo { number: 7, name: None, tabs: n.iter().map(|n| tab(*n, 7)).collect(), places: vec![] };
            listed(616, "b", &TabList { windows: vec![w], unanswered: vec![] })
        };
        let p = |n| peer::place(616, n).unwrap();
        // The same number in two servers is two tabs.
        let tabs = of(&[4, 6]);
        let (list, new, gone) = merged(own(), &[(616, &tabs)].into());
        assert_eq!(list.windows.len(), 1, "a window with nothing to show isn't shown");
        let w = &list.windows[0];
        assert_eq!(w.tabs.iter().map(|t| t.number).collect::<Vec<_>>(), [4, p(4), 5]);
        assert_eq!(w.tabs.iter().map(|t| t.owner.as_deref()).collect::<Vec<_>>(), [None, Some("b"), None]);
        assert!(w.tabs.iter().all(|t| t.window == 1));
        assert_eq!((new, gone), (vec![p(6)], vec![p(9)]));
        // An account that isn't connected keeps its places.
        let (list, new, gone) = merged(own(), &BTreeMap::new());
        assert_eq!(list.windows[0].tabs.len(), 2);
        assert!(new.is_empty() && gone.is_empty());
    }

    #[test]
    fn a_list_from_an_agent_is_cut_to_size() {
        let mut t = tab(4, 1);
        t.name = Some("x\u{202e}\x1b]0;".repeat(1000));
        t.owner = Some("you".into());
        t.parent = Some(4);
        let w = WindowInfo { number: 1, name: None, tabs: vec![t], places: vec![4] };
        let l = listed(616, "b", &TabList { windows: vec![w], unanswered: vec![] });
        let n = l[0].name.as_deref().unwrap();
        assert!(n.chars().count() <= 300 && !n.contains(['\u{202e}', '\x1b']), "{n}");
        assert_eq!(l[0].owner.as_deref(), Some("b"));
        assert_eq!(l[0].parent, None, "its own parent");
    }

    #[test]
    fn requests_go_to_the_tabs_server() {
        let p = peer::place(616, 4).unwrap();
        let mut r = Request::CloseTab { tab: TabRef::Number(p), without_asking: false };
        assert_eq!(route(&mut r), Some((616, p)));
        assert!(matches!(r, Request::CloseTab { tab: TabRef::Number(4), .. }));
        let mut r = Request::History { tab: 4, from: None, count: 1 };
        assert_eq!(route(&mut r), None);
        // Windows are your server's, whoever's tabs are in them.
        let mut r = Request::Move { tab: TabRef::Number(p), to: WindowRef::Number(1), position: None };
        assert_eq!(route(&mut r), None);
        assert!(matches!(r, Request::Move { tab: TabRef::Number(n), .. } if n == p));
    }
}
