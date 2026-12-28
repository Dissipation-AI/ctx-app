//! A connection to a `ctx` server: yours, or an agent's. One socket each: requests and input go
//! out from the main thread; a reader thread decodes what comes back (screen updates, tab list
//! changes, replies) and wakes the main thread. Replies are matched to requests by id.
//!
//! An agent's server is the agent's to control, so nothing it sends is trusted: a message that
//! can't be right ends that connection, and one that stops reading or answering loses it.

use ctx_protocol::config::Paths;
use ctx_protocol::peer::{self, Account, NoLink};
use ctx_protocol::*;
use std::collections::HashMap;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const RESTART_MAGIC: &[u8] = b"ctx: restart the server";

/// Something from the server for the main thread.
#[derive(Debug)]
pub enum Event {
    Stream(StreamOut),
    /// Another account's tab hands this something to open or copy, a file as an open descriptor.
    Hand(u64, Handed, Option<OwnedFd>),
    /// The reply to a request sent with [`Client::send`], by its id.
    Reply(u64, Response),
    Disconnected(String),
}

enum Waiter {
    Wait(Sender<Response>),
    Id(u64),
    Ignore,
}

pub struct Client {
    /// Also written by the threads that answer [`Event::Hand`].
    writer: Arc<Mutex<UnixStream>>,
    /// How long an answer may take that this waits for.
    patience: Duration,
    pending: Arc<Mutex<HashMap<u64, Waiter>>>,
    next_id: u64,
}

/// Where the server's socket lives: the same folder the server picks (see ctx's `sys.rs`).
#[cfg(not(target_os = "macos"))]
pub fn user_temp_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => std::env::temp_dir(),
    }
}

#[cfg(target_os = "macos")]
pub fn user_temp_dir() -> PathBuf {
    let mut buf = vec![0u8; 1024];
    // SAFETY: buf is valid for its length; confstr writes at most that many bytes.
    let n = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    if n > 0 && n <= buf.len() {
        buf.truncate(n - 1);
        return PathBuf::from(String::from_utf8_lossy(&buf).into_owned());
    }
    std::env::temp_dir()
}

pub fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/".into())
}

pub fn paths() -> Paths {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    Paths::resolve(user_temp_dir(), uid, &home())
}

fn hello() -> Hello {
    Hello {
        protocol: PROTOCOL_VERSION,
        client_version: env!("CARGO_PKG_VERSION").into(),
        kind: ClientKind::App,
        folder: home(),
        in_tab: None,
        declared_name: None,
        interactive: true,
    }
}

/// Why connecting failed, in words for the person.
#[derive(Debug, Clone, PartialEq)]
pub enum ConnectError {
    /// No server answers on the socket.
    NoServer(String),
    /// The server speaks another protocol version and is busy, so it can't restart by itself.
    Mismatch(String),
}

impl Client {
    /// Connect and start the reader thread. `wake` is called (from the reader thread) whenever an
    /// event is queued.
    pub fn connect(wake: impl Fn() + Send + 'static) -> Result<(Client, Receiver<Event>), ConnectError> {
        let socket = paths().socket();
        let mut restarted = false;
        loop {
            let mut stream = UnixStream::connect(&socket)
                .map_err(|e| ConnectError::NoServer(format!("No ctx server at {}: {e}", socket.display())))?;
            write_message(&mut stream, &hello()).map_err(|e| ConnectError::NoServer(e.to_string()))?;
            match read_message::<Welcome>(&mut stream).map_err(|e| ConnectError::NoServer(e.to_string()))? {
                Some(Welcome::Accepted { .. }) => {
                    let (tx, rx) = mpsc::channel();
                    let client = Client::over(stream, false, move |e| tx.send(e).is_ok(), wake)
                        .map_err(|e| ConnectError::NoServer(e.to_string()))?;
                    return Ok((client, rx));
                }
                Some(Welcome::VersionMismatch { busy_tabs, server_protocol, .. }) => {
                    // (A newer server would come back as the same newer server.)
                    if busy_tabs.is_empty() && !restarted && server_protocol < PROTOCOL_VERSION {
                        let mut frame = (RESTART_MAGIC.len() as u32).to_le_bytes().to_vec();
                        frame.extend_from_slice(RESTART_MAGIC);
                        let _ = stream.write_all(&frame);
                        drop(stream);
                        restarted = true;
                        wait_for_server(Duration::from_secs(5));
                        continue;
                    }
                    return Err(ConnectError::Mismatch(mismatch_message(server_protocol, &busy_tabs)));
                }
                None => return Err(ConnectError::NoServer("The ctx server closed the connection.".into())),
            }
        }
    }

    /// Connect to the running server of another account, off the main thread. An older server with
    /// nothing running in it starts again as this version.
    pub fn connect_to(a: &Account, wake: impl Fn() + Send + 'static) -> Result<(Client, Receiver<Event>), NoLink> {
        let wrong = |e: io::Error| NoLink::Wrong(e.to_string());
        let mut restarted = false;
        loop {
            let (mut stream, _) = peer::connect(a)?;
            stream.set_read_timeout(Some(peer::ANSWER_WITHIN)).map_err(wrong)?;
            // One that doesn't read must not stop this from writing to the others.
            stream.set_write_timeout(Some(Duration::from_secs(1))).map_err(wrong)?;
            write_message(&mut stream, &hello()).map_err(wrong)?;
            match read_message::<Welcome>(&mut stream).map_err(wrong)? {
                Some(Welcome::Accepted { .. }) => {
                    stream.set_read_timeout(None).map_err(wrong)?;
                    // A bounded queue: a server that floods waits instead of filling memory.
                    let (tx, rx): (SyncSender<Event>, _) = mpsc::sync_channel(1024);
                    let client = Client::over(stream, true, move |e| tx.send(e).is_ok(), wake).map_err(wrong)?;
                    return Ok((client, rx));
                }
                Some(Welcome::VersionMismatch { busy_tabs, server_protocol, .. }) => {
                    if !busy_tabs.is_empty() || restarted || server_protocol >= PROTOCOL_VERSION {
                        return Err(NoLink::Wrong(format!(
                            "it's another version (protocol {server_protocol}; CTX speaks {PROTOCOL_VERSION})"
                        )));
                    }
                    let mut frame = (RESTART_MAGIC.len() as u32).to_le_bytes().to_vec();
                    frame.extend_from_slice(RESTART_MAGIC);
                    let _ = stream.write_all(&frame);
                    restarted = true;
                    std::thread::sleep(Duration::from_secs(1));
                }
                None => return Err(NoLink::Wrong("it closed the connection".into())),
            }
        }
    }

    fn over(
        stream: UnixStream,
        theirs: bool,
        emit: impl Fn(Event) -> bool + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Client> {
        let reader = stream.try_clone()?;
        let pending: Arc<Mutex<HashMap<u64, Waiter>>> = Arc::default();
        let p = pending.clone();
        std::thread::Builder::new()
            .name("ctx-server-reader".into())
            .spawn(move || read_loop(reader, theirs, p, emit, wake))?;
        let patience = Duration::from_secs(if theirs { 1 } else { 5 });
        Ok(Client { writer: Arc::new(Mutex::new(stream)), patience, pending, next_id: 1 })
    }

    fn write(&mut self, msg: &StreamIn) -> io::Result<()> {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let r = write_message(&mut *w, msg);
        if r.is_err() {
            // Perhaps half a message went out: nothing after it would be understood. (The reader
            // thread notices, and says the server is gone.)
            let _ = w.shutdown(std::net::Shutdown::Both);
        }
        r
    }

    /// Do what another account's tab hands over, on a thread (opening something can take a while),
    /// and tell its server how it went.
    pub fn take(&self, from: String, id: u64, what: Handed, file: Option<OwnedFd>) {
        let to = self.writer.clone();
        std::thread::spawn(move || {
            let result = viewer::take(&what, file, &from, &paths().runtime);
            let _ = write_message(&mut *to.lock().unwrap_or_else(|e| e.into_inner()), &StreamIn::Handed { id, result });
        });
    }

    /// Send a request under a fresh id, registering how its reply is handled first.
    fn send_with(&mut self, sentence: &str, request: Request, waiter: Waiter) -> Option<u64> {
        if std::env::var_os("CTX_APP_TRACE").is_some() {
            eprintln!("-> {request:?}");
        }
        let id = self.next_id;
        self.next_id += 1;
        self.pending.lock().unwrap().insert(id, waiter);
        let msg = StreamIn::Request { id, envelope: Envelope { sentence: sentence.to_string(), request } };
        if self.write(&msg).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return None;
        }
        Some(id)
    }

    /// Send a request; its reply arrives as [`Event::Reply`] with the returned id.
    pub fn send(&mut self, sentence: &str, request: Request) -> u64 {
        let id = self.next_id;
        self.send_with(sentence, request, Waiter::Id(id)).unwrap_or(id)
    }

    /// Send a request whose reply doesn't matter (input, resize, subscriptions).
    pub fn tell(&mut self, request: Request) {
        self.send_with("", request, Waiter::Ignore);
    }

    /// Send a request and wait for its reply (scrollback lines, searches: well under a
    /// millisecond on a local socket).
    pub fn ask(&mut self, sentence: &str, request: Request) -> Option<Response> {
        let (tx, rx) = mpsc::channel();
        self.send_with(sentence, request, Waiter::Wait(tx))?;
        let r = rx.recv_timeout(self.patience).ok();
        if r.is_none() && self.patience < Duration::from_secs(5) {
            // Another account's server that doesn't answer: not again for every line drawn.
            let _ = self.writer.lock().unwrap_or_else(|e| e.into_inner()).shutdown(std::net::Shutdown::Both);
        }
        r
    }

    pub fn input(&mut self, tab: u64, input: AppInput) {
        self.tell(Request::Input { tab, input });
    }
}

fn read_loop(
    stream: UnixStream,
    theirs: bool,
    pending: Arc<Mutex<HashMap<u64, Waiter>>>,
    emit: impl Fn(Event) -> bool,
    wake: impl Fn(),
) {
    let end = stream.try_clone();
    let mut reader = peer::Reader::new(stream);
    let why = loop {
        let event = match reader.message::<StreamOut>() {
            Ok(Some(m)) if theirs && wrong_with(&m).is_some() => {
                break format!("It sent {}.", wrong_with(&m).unwrap_or_default());
            }
            Ok(Some(StreamOut::Reply { id, response })) => {
                if std::env::var_os("CTX_APP_TRACE").is_some() {
                    eprintln!("<- {id} {}", format!("{response:?}").chars().take(120).collect::<String>());
                }
                match pending.lock().unwrap().remove(&id) {
                    Some(Waiter::Wait(s)) => {
                        let _ = s.send(response);
                        continue;
                    }
                    Some(Waiter::Id(id)) => Event::Reply(id, response),
                    Some(Waiter::Ignore) | None => continue,
                }
            }
            Ok(Some(StreamOut::Hand { id, what })) => {
                let file = matches!(what, Handed::File { .. }).then(|| reader.take_fd()).flatten();
                Event::Hand(id, what, file)
            }
            Ok(Some(other)) => Event::Stream(other),
            Ok(None) => break "The ctx server closed the connection.".to_string(),
            Err(e) => break format!("Lost the connection: {e}"),
        };
        if !emit(event) {
            return;
        }
        wake();
    };
    if let Ok(s) = end {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
    // Whoever waits for an answer needn't any more.
    pending.lock().unwrap().clear();
    emit(Event::Disconnected(why));
    wake();
}

/// The largest terminal another account's server may claim.
const MOST_COLUMNS: u16 = 2000;
const MOST_ROWS: u16 = 1000;

/// What can't be right in a message from another account's server: drawing it would take the app
/// down, or endless memory.
fn wrong_with(m: &StreamOut) -> Option<&'static str> {
    match m {
        StreamOut::Screen(u) => {
            let sized = (1..=MOST_COLUMNS).contains(&u.columns) && (1..=MOST_ROWS).contains(&u.rows);
            let inside = u.cursor.is_none_or(|[x, y]| x <= u.columns && y < u.rows);
            let rows = u.changed.len() <= u.rows as usize
                && u.changed
                    .iter()
                    .all(|r| r.row < u.rows && runs_fit(&r.runs) && r.links.iter().all(|l| l.start <= l.end));
            (!sized || !inside || !rows || u.history_first > u.history_end || u.history_end > 1 << 40)
                .then_some("a screen that can't be")
        }
        StreamOut::TabsChanged(l) => (l.windows.iter().map(|w| w.tabs.len()).sum::<usize>() > 2000
            || l.windows.iter().flat_map(|w| &w.tabs).any(|t| peer::place(1, t.number).is_none()))
        .then_some("a list of tabs that can't be"),
        StreamOut::Reply { response: Response::Ok(Output::History(h)), .. } => {
            let fits = h.first <= h.end && h.end <= 1 << 40 && h.from <= h.end && h.lines.len() <= 100_000;
            (!fits || !h.lines.iter().all(|l| runs_fit(&l.runs))).then_some("lines that can't be")
        }
        StreamOut::Reply { response: Response::Ok(Output::TabMatches(m)), .. } => {
            m.matches.iter().any(|m| m.start > m.end).then_some("matches that can't be")
        }
        _ => None,
    }
}

/// Whether every cell of the runs starts inside its text, in order, at a character.
fn runs_fit(runs: &[StyledRun]) -> bool {
    runs.iter().all(|r| {
        let mut last = 0;
        r.cells.iter().all(|[at, width]| {
            let at = *at as usize;
            let fine = at >= last && r.text.is_char_boundary(at) && *width <= MOST_COLUMNS;
            last = at;
            fine
        })
    })
}

/// The running server speaks another protocol and has busy tabs, so it didn't restart by itself.
fn mismatch_message(server_protocol: u32, busy: &[u64]) -> String {
    if server_protocol > PROTOCOL_VERSION {
        return format!(
            "CTX is older than the running ctx server (protocol {PROTOCOL_VERSION}, the server {server_protocol}). Put them on one version, in a terminal: sudo ctx update"
        );
    }
    let tabs: Vec<String> = busy.iter().map(|t| t.to_string()).collect();
    let tabs = match tabs.len() {
        1 => format!("tab {}", tabs[0]),
        n => format!("tabs {} and {}", tabs[..n - 1].join(", "), tabs[n - 1]),
    };
    format!(
        "The running ctx server is another version (protocol {server_protocol}; CTX speaks {PROTOCOL_VERSION}). Restarting it stops what's running in {tabs}; every tab comes back."
    )
}

/// Restart a server that speaks another protocol, as `ctx restart server without asking` does:
/// the restart request any version reads (servers since it reopen every tab), else, for a server
/// from before it, through launchd (its tabs end; the app offers to reopen them).
pub fn restart_mismatched() -> Result<(), String> {
    let socket = paths().socket();
    let mut stream = UnixStream::connect(&socket).map_err(|e| format!("No ctx server at {}: {e}", socket.display()))?;
    write_message(&mut stream, &hello()).map_err(|e| e.to_string())?;
    if let Ok(Some(Welcome::Accepted { .. })) = read_message::<Welcome>(&mut stream) {
        return Ok(());
    }
    // ctx_server::server::RESTART_ANYWAY_MAGIC.
    let magic: &[u8] = b"ctx: restart the server, stopping what runs";
    let mut frame = (magic.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(magic);
    let _ = stream.write_all(&frame);
    drop(stream);
    if wait_for_server(Duration::from_secs(5)) {
        return Ok(());
    }
    if cfg!(target_os = "macos") && !Paths::is_custom() {
        // SAFETY: getuid can't fail.
        let job = format!("gui/{}/com.ctx.server", unsafe { libc::getuid() });
        let k = std::process::Command::new("/bin/launchctl").args(["kickstart", "-k", &job]).output();
        match k {
            Ok(o) if !o.status.success() => {
                return Err(format!("launchd couldn't restart it: {}", String::from_utf8_lossy(&o.stderr).trim()));
            }
            Err(e) => return Err(format!("couldn't run launchctl: {e}")),
            Ok(_) => {}
        }
        if wait_for_server(Duration::from_secs(10)) {
            return Ok(());
        }
    }
    Err("it didn't come back. `ctx status` says more.".into())
}

pub fn wait_for_server(limit: Duration) -> bool {
    let socket = paths().socket();
    let start = Instant::now();
    while start.elapsed() < limit {
        if let Ok(mut s) = UnixStream::connect(&socket)
            && write_message(&mut s, &hello()).is_ok()
            && let Ok(Some(Welcome::Accepted { .. })) = read_message::<Welcome>(&mut s)
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use ctx_protocol::{TabList, encode};

    /// What the app hears when another account's server sends these bytes and then stays connected.
    fn hears(bytes: &[u8]) -> Event {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::channel();
        let _client = Client::over(ours, true, move |e| tx.send(e).is_ok(), || {}).unwrap();
        let _ = theirs.write_all(bytes);
        rx.recv_timeout(Duration::from_secs(5)).expect("the app heard something")
    }

    #[test]
    fn a_malformed_message_ends_only_that_servers_connection() {
        let list = |number: u64| -> Vec<u8> {
            let l: TabList = serde_json::from_value(serde_json::json!({
                "windows": [{ "number": 1, "name": null, "places": [], "tabs": [{
                    "number": number, "name": null, "folder": "/", "window": 1, "opened_by": "x", "owner": null,
                    "title": null, "state": "idle", "running": null, "pid": null, "started": null,
                    "unread_lines": 0, "columns": 80, "rows": 24, "shell_integration": true,
                    "permissions_of": null, "remote_host": null, "remote_command": null, "remote_name": null,
                    "parent": null }] }],
                "unanswered": [],
            }))
            .unwrap();
            encode(&StreamOut::TabsChanged(l)).unwrap()
        };
        assert!(matches!(hears(&list(1)), Event::Stream(StreamOut::TabsChanged(_))), "a good one is heard");
        // A number that would be another account's tab, noise in a frame, and a frame of 4 GB.
        let noise = [&32u32.to_le_bytes()[..], &[0xc1; 32]].concat();
        for bytes in [list(616 << 32 | 1), noise, vec![0xff; 64]] {
            assert!(matches!(hears(&bytes), Event::Disconnected(_)), "{bytes:?}");
        }
    }
}
