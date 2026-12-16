//! Linux and macOS: a tiny second Varco that stops the commands if the first one is killed.
//! It learns which groups of processes are running through a pipe, whose end it cannot miss.
//! On Windows the job objects do this by themselves.

use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{LazyLock, Mutex, OnceLock};

pub const ARGUMENT: &str = "--guard";

static PROGRAM: OnceLock<std::path::PathBuf> = OnceLock::new();

static GUARD: LazyLock<Option<Mutex<ChildStdin>>> = LazyLock::new(|| {
    let mut guard = Command::new(PROGRAM.get()?);
    guard
        .args([ARGUMENT, super::exec::marks()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    guard.spawn().ok()?.stdin.take().map(Mutex::new)
});

/// `program` is called with [`ARGUMENT`], and must then go to [`serve`].
pub fn enable(program: std::path::PathBuf) {
    let _ = PROGRAM.set(program);
}

pub(super) fn watch(group: i32) {
    tell('+', group);
}

pub(super) fn forget(group: i32) {
    tell('-', group);
}

fn tell(sign: char, group: i32) {
    if let Some(guard) = &*GUARD {
        let _ = writeln!(guard.lock().unwrap(), "{sign}{group}");
    }
}

/// The guard itself. Returns once the first Varco is gone.
pub fn serve(marks: &str) {
    // SAFETY: plain system calls.
    unsafe {
        for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
            libc::signal(signal, libc::SIG_IGN);
        }
    }
    let mut groups = HashSet::new();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        match line.split_at_checked(1) {
            Some(("+", group)) => groups.insert(group.to_owned()),
            Some((_, group)) => groups.remove(group),
            None => false,
        };
    }
    for group in groups.iter().filter_map(|group| group.parse().ok()) {
        // SAFETY: a group the first Varco created and had not finished with.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }
    super::exec::kill_marked(marks);
}
