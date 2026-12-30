//! A `ctx view as json`, the program that shows one account's tabs: yours, or an agent's
//! (ctx's docs/view.md). Requests and input go to it a line each; a reader thread takes what comes
//! back (screens, tab lists, replies) and wakes the main thread. Replies are matched to requests
//! by id. ctx speaks to its server, and checks what another account's server says.

use crate::format::{Account, Asked, FORMAT, Line, News, Output, Request, Response};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Something for the main thread.
#[derive(Debug)]
pub enum Event {
    News(News),
    /// The reply to a request sent with [`Client::send`], by its id.
    Reply(u64, Response),
    Disconnected(String),
}

enum Waiter {
    Wait(Sender<Response>),
    Id(u64),
}

type Pending = Arc<Mutex<HashMap<u64, (Asked, Waiter)>>>;

/// Lines waiting to be read by ctx, or events by the main thread. ctx reads at once and sends a
/// tab's newest screen, so more than this means something is stuck.
const MOST_WAITING: usize = 1024;

pub struct Client {
    to: SyncSender<Vec<u8>>,
    child: Arc<Mutex<Child>>,
    /// How long an answer may take that this waits for.
    patience: Duration,
    pending: Pending,
    next_id: u64,
}

pub fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/".into())
}

/// Whether this is a trial or a test: everything is then under `CTX_HOME`.
pub fn is_trial() -> bool {
    std::env::var_os("CTX_HOME").is_some_and(|h| !h.is_empty())
}

/// The folder for this app's own files, beside ctx's.
pub fn data() -> PathBuf {
    match std::env::var_os("CTX_HOME").filter(|h| !h.is_empty()) {
        Some(h) => PathBuf::from(h).join("data"),
        None => PathBuf::from(home()).join("Library/Application Support/ctx"),
    }
}

const UPDATE: &str = "Put them on versions that work together, in a terminal: sudo ctx update";

/// The `ctx` to run, or that there's none.
pub fn ctx() -> Result<PathBuf, String> {
    crate::app::plat::install::ctx_program()
        .ok_or("CTX needs the ctx command, and there's none on this computer. Get it from https://github.com/Dissipation-AI/ctx".into())
}

/// What `ctx` answers to a question asked with `as json`.
pub fn answer(words: &[&str]) -> Result<Value, String> {
    let ctx = ctx()?;
    let o = Command::new(&ctx).args(words).stdin(Stdio::null()).output().map_err(|e| no_ctx(&ctx, &e))?;
    serde_json::from_slice(&o.stdout).map_err(|_| {
        let said = String::from_utf8_lossy(&o.stderr);
        format!("ctx {}: {}", words.join(" "), said.trim())
    })
}

fn no_ctx(program: &Path, e: &io::Error) -> String {
    format!("CTX needs ctx, and couldn't run {}: {e}", program.display())
}

/// What `ctx --version` says.
pub fn ctx_version() -> Option<String> {
    let o = Command::new(ctx().ok()?).arg("--version").stdin(Stdio::null()).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Why there's no view of an account's tabs.
#[derive(Debug, Clone, PartialEq)]
pub enum NoView {
    /// No server runs for the account.
    NotRunning(String),
    /// The operating system said no.
    Denied,
    /// The server is of an older version and busy, so it didn't restart by itself.
    OlderServer(String),
    Failed(String),
}

impl NoView {
    fn ended(reason: &str, message: String) -> NoView {
        match reason {
            "not_running" => NoView::NotRunning(message),
            "denied" => NoView::Denied,
            "older_server" => NoView::OlderServer(message),
            _ => NoView::Failed(message),
        }
    }
}

impl Client {
    /// A view of your own tabs (`None`) or of an agent's, once it's there. Never starts a server.
    /// `wake` is called (from the reader thread) whenever an event is queued.
    pub fn open(of: Option<&Account>, wake: impl Fn() + Send + 'static) -> Result<(Client, Receiver<Event>), NoView> {
        let ctx = ctx().map_err(NoView::Failed)?;
        let mut command = Command::new(&ctx);
        command.arg("view");
        if let Some(a) = of {
            command.args(["of", "agent", &a.name]);
        }
        command.args(["without", "starting", "as", "json"]);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| NoView::Failed(no_ctx(&ctx, &e)))?;
        let (Some(mut to), Some(from)) = (child.stdin.take(), child.stdout.take()) else {
            unreachable!("both are piped")
        };
        let child = Arc::new(Mutex::new(child));
        let mut from = BufReader::with_capacity(64 * 1024, from);
        if let Err(why) = greeting(&mut from) {
            drop(to);
            end(&child);
            return Err(why);
        }

        let (tx, events) = mpsc::sync_channel(MOST_WAITING);
        let (lines, waiting) = mpsc::sync_channel::<Vec<u8>>(MOST_WAITING);
        let pending = Pending::default();
        let reader = {
            let (pending, child) = (pending.clone(), child.clone());
            move || read_loop(from, pending, child, tx, wake)
        };
        // Writing on a thread of its own: a ctx that's slow to read never stops the window.
        let writer = move || {
            for line in waiting {
                if to.write_all(&line).is_err() {
                    return;
                }
            }
        };
        let thread = |name: &str| std::thread::Builder::new().name(name.into());
        let started = thread("ctx-view-reader").spawn(reader).and_then(|_| thread("ctx-view-writer").spawn(writer));
        if let Err(e) = started {
            end(&child);
            return Err(NoView::Failed(e.to_string()));
        }
        let patience = Duration::from_secs(if of.is_some() { 1 } else { 5 });
        Ok((Client { to: lines, child, patience, pending, next_id: 1 }, events))
    }

    /// Your own tabs, waiting for the server to answer (it's starting, or starting again).
    pub fn open_within(
        limit: Duration,
        wake: impl Fn() + Clone + Send + 'static,
    ) -> Result<(Client, Receiver<Event>), NoView> {
        let start = Instant::now();
        loop {
            match Client::open(None, wake.clone()) {
                Err(NoView::NotRunning(_)) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(100)),
                r => return r,
            }
        }
    }

    /// Send a request, registering how its reply is handled first.
    fn send_with(&mut self, request: &Request, waiter: Option<Waiter>) -> Option<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = request.line();
        if let Some(w) = waiter {
            line["id"] = id.into();
            self.pending.lock().unwrap().insert(id, (request.asked(), w));
        }
        if std::env::var_os("CTX_APP_TRACE").is_some() {
            eprintln!("-> {line}");
        }
        if self.to.try_send(format!("{line}\n").into_bytes()).is_err() {
            // It's gone, or reads nothing any more. (The reader thread says so.)
            self.pending.lock().unwrap().remove(&id);
            self.cut();
            return None;
        }
        Some(id)
    }

    /// End it now; the reader thread notices, and says that it's gone.
    fn cut(&self) {
        let _ = self.child.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }

    /// Send a request; its reply arrives as [`Event::Reply`] with the returned id.
    pub fn send(&mut self, request: &Request) -> u64 {
        let id = self.next_id;
        self.send_with(request, Some(Waiter::Id(id))).unwrap_or(id)
    }

    /// Send a request whose reply doesn't matter (input, sizes, which tabs to watch).
    pub fn tell(&mut self, request: &Request) {
        self.send_with(request, None);
    }

    /// Send a request and wait for its reply (scrollback lines, searches: a millisecond or so).
    pub fn ask(&mut self, request: &Request) -> Option<Response> {
        let (tx, rx) = mpsc::channel();
        self.send_with(request, Some(Waiter::Wait(tx)))?;
        let r = rx.recv_timeout(self.patience).ok();
        if r.is_none() && self.patience < Duration::from_secs(5) {
            // Another account's server that doesn't answer: not again for every line drawn.
            self.cut();
        }
        r
    }
}

/// The other accounts whose tabs you may use.
pub fn accounts(answer: Response) -> Vec<Account> {
    match answer {
        Response::Ok(Output::Accounts(a)) => a,
        _ => Vec::new(),
    }
}

fn end(child: &Mutex<Child>) {
    let mut c = child.lock().unwrap_or_else(|e| e.into_inner());
    let _ = c.kill();
    let _ = c.wait();
}

/// The next line; `None` when there are no more.
fn next(from: &mut BufReader<ChildStdout>, text: &mut Vec<u8>) -> io::Result<Option<Line>> {
    text.clear();
    if from.read_until(b'\n', text)? == 0 {
        return Ok(None);
    }
    serde_json::from_slice(text).map(Some).map_err(io::Error::from)
}

/// The first line: a hello in the format this reads, or why there's none.
fn greeting(from: &mut BufReader<ChildStdout>) -> Result<(), NoView> {
    match next(from, &mut Vec::new()) {
        Ok(Some(Line { hello: Some(h), .. })) if h.format == FORMAT => Ok(()),
        Ok(Some(Line { hello: Some(h), .. })) => Err(NoView::Failed(format!(
            "This ctx writes format {} for viewers, and CTX reads {FORMAT}. {UPDATE}",
            h.format
        ))),
        Ok(Some(Line { ended: Some(e), .. })) => Err(NoView::ended(&e.reason, e.message)),
        _ => Err(NoView::Failed(format!("The ctx command is too old for this CTX. {UPDATE}"))),
    }
}

fn read_loop(
    mut from: BufReader<ChildStdout>,
    pending: Pending,
    child: Arc<Mutex<Child>>,
    emit: SyncSender<Event>,
    wake: impl Fn(),
) {
    let trace = std::env::var_os("CTX_APP_TRACE").is_some();
    let mut text = Vec::new();
    let why = loop {
        let line = match next(&mut from, &mut text) {
            Ok(Some(l)) => l,
            Ok(None) => break "ctx view ended.".to_string(),
            Err(e) => break format!("Lost the connection: {e}"),
        };
        if trace {
            eprintln!("<- {}", String::from_utf8_lossy(&text).chars().take(120).collect::<String>());
        }
        let event = match line {
            Line { ended: Some(e), .. } => break e.message,
            Line { reply: Some(r), .. } => match r.id.and_then(|id| pending.lock().unwrap().remove(&id)) {
                Some((asked, Waiter::Wait(s))) => {
                    let _ = s.send(r.read(asked));
                    continue;
                }
                Some((asked, Waiter::Id(id))) => Event::Reply(id, r.read(asked)),
                None => continue,
            },
            other => match other.news() {
                Some(n) => Event::News(n),
                None => continue,
            },
        };
        if emit.send(event).is_err() {
            break String::new();
        }
        wake();
    };
    end(&child);
    // Whoever waits for an answer needn't any more.
    pending.lock().unwrap().clear();
    if emit.send(Event::Disconnected(why)).is_ok() {
        wake();
    }
}

/// Restart a server of another version, whatever runs in its tabs; every tab comes back.
pub fn restart_server() -> Result<(), String> {
    let ctx = ctx()?;
    let o = Command::new(&ctx)
        .args(["restart", "server", "without", "asking"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| no_ctx(&ctx, &e))?;
    if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) }
}

/// Whether a server of yours runs, of any version.
pub fn server_answers() -> bool {
    !matches!(Client::open(None, || {}), Err(NoView::NotRunning(_)))
}
