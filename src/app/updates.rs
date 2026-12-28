//! Looking for updates in the background: at launch and once a day, CTX.app has its own `ctx`
//! build the newest set (`ctx update`, which changes nothing installed), at background priority.
//! When one is ready a banner says so. Installing needs an administrator, so it's never done from
//! here: nothing in the background may wait for a password.

use super::{plat, with_app};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

/// After launch, so it doesn't compete with opening your windows.
const FIRST: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const COMMAND: &str = "sudo ctx update";

pub fn start() {
    // Only the installed app, not a development build, a trial server or a test.
    if plat::install::bundle().is_none() || ctx_protocol::config::Paths::is_custom() {
        return;
    }
    let _ = std::thread::Builder::new().name("updates".into()).spawn(|| {
        std::thread::sleep(FIRST);
        loop {
            let last = SystemTime::now();
            if ready() {
                plat::post_from_any_thread(Box::new(tell));
            }
            // By the clock on the wall: a sleeping Mac's threads don't count the hours.
            while last.elapsed().is_ok_and(|e| e < EVERY) {
                std::thread::sleep(Duration::from_secs(600));
            }
        }
    });
}

/// Whether a newer set is built and waiting. Building takes a few minutes when there is one.
fn ready() -> bool {
    let Some(ctx) = plat::install::ctx_program() else { return false };
    let out = Command::new("/usr/sbin/taskpolicy")
        .arg("-b")
        .arg(ctx)
        .args(["update", "as", "json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    out.is_ok_and(|o| says_ready(&o.stdout))
}

fn says_ready(answer: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(answer).is_ok_and(|v| v["state"] == "ready")
}

fn tell() {
    with_app(|app| {
        app.banner(
            format!("An update to ctx is ready. Install it in a tab with: {COMMAND}"),
            &["Copy Command"],
            false,
            |_, b| {
                if b == Some(0) {
                    plat::set_clipboard(COMMAND);
                }
            },
        )
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_ready_set_is_news() {
        assert!(super::says_ready(br#"{"schema": 1, "state": "ready", "run": "sudo ctx update"}"#));
        assert!(!super::says_ready(br#"{"schema": 1, "state": "up_to_date", "run": null}"#));
        assert!(!super::says_ready(br#"{"schema": 1, "message": "Nothing was changed: no network"}"#));
        assert!(!super::says_ready(b""));
    }
}
