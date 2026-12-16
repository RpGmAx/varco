//! Linux: the window stays with the user, and a second Varco started as root does the sharing.
//! They talk through its pipes, one JSON value per line; it stops when its input closes, so
//! it cannot outlive the window.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::share::{self, ShareCommand, ShareEvent, ShareOptions, StopReason};

pub const ARGUMENT: &str = "--helper";

/// Sent by the helper once it runs: until then, the password may still be refused.
const HELLO: &str = "varco-helper";

#[derive(Serialize, Deserialize)]
pub enum ToHelper {
    Start(ShareOptions),
    Command(ShareCommand),
}

#[derive(Debug, PartialEq, Eq)]
pub enum HelperEvent {
    Ready,
    /// The person closed the password window.
    Declined,
    Failed(String),
    Share(ShareEvent),
}

/// The helper itself. Returns once sharing has stopped.
pub fn serve() -> anyhow::Result<()> {
    #[cfg(unix)]
    use_own_shell();
    let runtime = tokio::runtime::Runtime::new()?;
    let mut lines = std::io::stdin().lock().lines();
    say(HELLO);
    let Some(Ok(first)) = lines.next() else {
        return Ok(());
    };
    let ToHelper::Start(options) = serde_json::from_str(&first)? else {
        anyhow::bail!("unexpected first line");
    };
    let (stopped, end) = channel();
    let commands = share::start(runtime.handle(), options, move |event| {
        say(&serde_json::to_string(&event).expect("an event encodes"));
        if matches!(event, ShareEvent::Stopped(_)) {
            let _ = stopped.send(());
        }
    });
    drop(lines);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if let Ok(ToHelper::Command(command)) = serde_json::from_str(&line) {
                let _ = commands.send(command);
            }
        }
        let _ = commands.send(ShareCommand::Stop);
    });
    let _ = end.recv();
    Ok(())
}

/// The window may be gone: `println!` would panic, and leave commands running.
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// `pkexec` keeps the caller's `SHELL`; root may have another one.
#[cfg(unix)]
fn use_own_shell() {
    // SAFETY: called before any other thread exists; the entry is copied at once.
    unsafe {
        let user = libc::getpwuid(libc::geteuid());
        if !user.is_null() && !(*user).pw_shell.is_null() {
            let shell = std::ffi::CStr::from_ptr((*user).pw_shell);
            if !shell.is_empty() {
                let shell = std::ffi::OsString::from(shell.to_string_lossy().into_owned());
                std::env::set_var("SHELL", shell);
            }
        }
    }
}

/// Runs `program`, expected to end up in [`serve`], and relays both ways.
pub fn start(
    mut program: Command,
    on_event: impl Fn(HelperEvent) + Send + 'static,
) -> UnboundedSender<ToHelper> {
    let (sender, mut orders) = unbounded_channel::<ToHelper>();
    std::thread::spawn(move || {
        program
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match program.spawn() {
            Ok(child) => child,
            Err(e) => return on_event(HelperEvent::Failed(e.to_string())),
        };
        let mut input = child.stdin.take().expect("piped");
        std::thread::spawn(move || {
            while let Some(order) = orders.blocking_recv() {
                let line = serde_json::to_string(&order).expect("an order encodes");
                if writeln!(input, "{line}").is_err() {
                    break;
                }
            }
        });
        let output = BufReader::new(child.stdout.take().expect("piped"));
        let mut ready = false;
        let mut stopped = false;
        for line in output.lines().map_while(Result::ok) {
            if line == HELLO {
                ready = true;
                on_event(HelperEvent::Ready);
            } else if let Ok(event) = serde_json::from_str(&line) {
                stopped |= matches!(event, ShareEvent::Stopped(_));
                on_event(HelperEvent::Share(event));
            }
        }
        if !stopped {
            on_event(ending(child, ready));
        }
    });
    sender
}

fn ending(child: Child, ready: bool) -> HelperEvent {
    let (code, error) = match child.wait_with_output() {
        Ok(out) => (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ),
        Err(e) => (None, e.to_string()),
    };
    let error = match error.is_empty() {
        true => "the helper ended unexpectedly".to_owned(),
        false => error,
    };
    match (ready, code) {
        (true, _) => HelperEvent::Share(ShareEvent::Stopped(StopReason::Failed(error))),
        // What pkexec answers when its window is dismissed.
        (false, Some(126)) => HelperEvent::Declined,
        (false, _) => HelperEvent::Failed(error),
    }
}
