use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio_util::io::SyncIoBridge;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub kind: String,
    pub columns: u16,
    pub rows: u16,
}

impl Terminal {
    /// `ssh -tt` without a real terminal announces a size of zero, which crashes some shells.
    fn size(&self) -> PtySize {
        let known = |size: u16, default| if size == 0 { default } else { size };
        PtySize {
            rows: known(self.rows, 24),
            cols: known(self.columns, 80),
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Request {
    /// None opens an interactive shell.
    pub command: Option<String>,
    pub terminal: Option<Terminal>,
}

pub struct Running {
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
    /// A terminal mixes both outputs, as any terminal does.
    pub stderr: Option<Box<dyn AsyncRead + Send + Unpin>>,
    pub exit: oneshot::Receiver<i32>,
    pub control: Control,
}

type Master = Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>;

#[derive(Clone)]
pub struct Control {
    tree: Arc<tree::Tree>,
    master: Option<Master>,
}

impl Control {
    /// Stops the command and everything it started, even once the command itself is over.
    pub fn kill(&self) {
        self.tree.kill();
    }

    /// Whether it left programs running.
    pub fn survives(&self) -> bool {
        self.tree.survives()
    }

    pub fn resize(&self, columns: u16, rows: u16) {
        let Some(master) = &self.master else { return };
        if let Some(master) = master.lock().unwrap().as_ref() {
            let terminal = Terminal {
                kind: String::new(),
                columns,
                rows,
            };
            let _ = master.resize(terminal.size());
        }
    }
}

pub fn spawn(request: Request) -> Result<Running> {
    match request.terminal {
        Some(terminal) => spawn_terminal(request.command, terminal),
        None => spawn_piped(request.command),
    }
}

/// What an AppImage sets for itself, and that commands must not see.
const APPIMAGE_VARS: [&str; 4] = ["APPIMAGE", "APPDIR", "ARGV0", "OWD"];

#[cfg(unix)]
pub(super) use tree::{kill_marked, marks};

fn home() -> Option<PathBuf> {
    dirs::home_dir().filter(|dir| dir.is_dir())
}

fn spawn_piped(command: Option<String>) -> Result<Running> {
    let (program, args) = shell::command_line(command.as_deref());
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for var in APPIMAGE_VARS {
        cmd.env_remove(var);
    }
    if let Some(home) = home() {
        cmd.current_dir(home);
    }
    #[cfg(unix)]
    let mark = tree::Mark::new();
    #[cfg(unix)]
    cmd.process_group(0).env(tree::MARK, &mark.0);
    #[cfg(windows)]
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);

    let mut child = cmd.spawn()?;
    let tree = Arc::new(tree::Tree::of_child(
        &child,
        #[cfg(unix)]
        mark,
    )?);
    let (done, exit) = oneshot::channel();
    let running = Running {
        stdin: Box::new(child.stdin.take().context("stdin")?),
        stdout: Box::new(child.stdout.take().context("stdout")?),
        stderr: Some(Box::new(child.stderr.take().context("stderr")?)),
        exit,
        control: Control {
            tree: tree.clone(),
            master: None,
        },
    };
    tokio::spawn(async move {
        let status = child.wait().await;
        tree.ended();
        let _ = done.send(status.map_or(-1, exit_code));
    });
    Ok(running)
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(-1)
}

fn spawn_terminal(command: Option<String>, terminal: Terminal) -> Result<Running> {
    if !shell::has_terminal() {
        bail!("this version of Windows cannot open an interactive terminal: run commands instead");
    }
    let (program, args) = match &command {
        Some(command) => shell::command_line(Some(command)),
        None => shell::interactive(),
    };
    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    for var in APPIMAGE_VARS {
        cmd.env_remove(var);
    }
    #[cfg(unix)]
    let mark = tree::Mark::new();
    #[cfg(unix)]
    {
        cmd.env("TERM", &terminal.kind);
        cmd.env(tree::MARK, &mark.0);
    }
    if let Some(home) = home() {
        cmd.cwd(home);
    }
    let pair = native_pty_system().openpty(terminal.size())?;
    let mut child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    let tree = Arc::new(tree::Tree::of_terminal(
        child.as_ref(),
        #[cfg(unix)]
        mark,
    )?);
    let output = pair.master.try_clone_reader()?;
    let input = pair.master.take_writer()?;
    #[cfg(windows)]
    let (input, output) = cursor::answered(input, output);
    let (mut input, mut output) = (input, output);
    let master: Master = Arc::new(Mutex::new(Some(pair.master)));

    let (stdin, typed) = tokio::io::duplex(64 * 1024);
    let (stdout, shown) = tokio::io::duplex(64 * 1024);
    let (mut typed, mut shown) = (SyncIoBridge::new(typed), SyncIoBridge::new(shown));
    std::thread::spawn(move || io::copy(&mut typed, &mut input));
    std::thread::spawn(move || io::copy(&mut output, &mut shown));

    let (done, exit) = oneshot::channel();
    let control = Control {
        tree: tree.clone(),
        master: Some(master.clone()),
    };
    std::thread::spawn(move || {
        let status = child.wait();
        tree.ended();
        // On Windows the output only ends once the terminal itself is closed.
        std::thread::sleep(Duration::from_millis(50));
        drop(master.lock().unwrap().take());
        let _ = done.send(status.map_or(-1, |status| status.exit_code() as i32));
    });
    Ok(Running {
        stdin: Box::new(stdin),
        stdout: Box::new(stdout),
        stderr: None,
        exit,
        control,
    })
}

/// A Windows terminal first asks where the cursor is, and shows nothing until it is told. A real
/// screen replies; `ssh -tt` run by a program does not, so Varco replies in its place.
#[cfg(any(windows, test))]
mod cursor {
    use std::io::{Read, Result, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const PATIENCE: Duration = Duration::from_secs(1);

    struct Input<W> {
        inner: Arc<Mutex<W>>,
        replied: Arc<AtomicBool>,
        seen: Vec<u8>,
    }

    struct Output<R> {
        inner: R,
        seen: Vec<u8>,
        asked: Option<Box<dyn FnOnce() + Send>>,
    }

    pub fn answered<W, R>(input: W, output: R) -> (impl Write + Send, impl Read + Send)
    where
        W: Write + Send + 'static,
        R: Read + Send,
    {
        let inner = Arc::new(Mutex::new(input));
        let replied = Arc::new(AtomicBool::new(false));
        // Weak: the terminal's input must still close with the client's.
        let (writer, known) = (Arc::downgrade(&inner), replied.clone());
        let asked = move || {
            std::thread::spawn(move || {
                std::thread::sleep(PATIENCE);
                if let Some(writer) = writer.upgrade()
                    && !known.load(Ordering::Relaxed)
                {
                    let mut writer = writer.lock().unwrap();
                    let _ = writer.write_all(b"\x1b[1;1R").and_then(|()| writer.flush());
                }
            });
        };
        let input = Input {
            inner,
            replied,
            seen: Vec::new(),
        };
        let output = Output {
            inner: output,
            seen: Vec::new(),
            asked: Some(Box::new(asked)),
        };
        (input, output)
    }

    impl<W: Write> Write for Input<W> {
        fn write(&mut self, data: &[u8]) -> Result<usize> {
            if !self.replied.load(Ordering::Relaxed) && found(&mut self.seen, data, is_position) {
                self.replied.store(true, Ordering::Relaxed);
            }
            self.inner.lock().unwrap().write(data)
        }

        fn flush(&mut self) -> Result<()> {
            self.inner.lock().unwrap().flush()
        }
    }

    impl<R: Read> Read for Output<R> {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
            let size = self.inner.read(buf)?;
            if self.asked.is_some()
                && found(&mut self.seen, &buf[..size], |rest| rest.starts_with(b"6n"))
                && let Some(asked) = self.asked.take()
            {
                asked();
            }
            Ok(size)
        }
    }

    /// Whether a sequence that `is` the one looked for has passed, even cut between two reads.
    fn found(seen: &mut Vec<u8>, data: &[u8], is: impl Fn(&[u8]) -> bool) -> bool {
        seen.extend_from_slice(data);
        let found = (0..seen.len()).any(|i| seen[i..].starts_with(b"\x1b[") && is(&seen[i + 2..]));
        seen.drain(..seen.len().saturating_sub(16));
        found
    }

    /// `row;columnR`, what follows `ESC [` in a screen's reply.
    fn is_position(rest: &[u8]) -> bool {
        let Some(end) = rest.iter().position(|b| *b == b'R') else {
            return false;
        };
        let mut numbers = rest[..end].split(|b| *b == b';');
        let mut number = || {
            numbers
                .next()
                .is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
        };
        number() && number() && numbers.next().is_none()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[derive(Clone, Default)]
        struct Typed(Arc<Mutex<Vec<u8>>>);

        impl Write for Typed {
            fn write(&mut self, data: &[u8]) -> Result<usize> {
                self.0.lock().unwrap().write(data)
            }

            fn flush(&mut self) -> Result<()> {
                Ok(())
            }
        }

        fn typed_after(shown: &[u8], replies: &[&[u8]]) -> Vec<u8> {
            let typed = Typed::default();
            let (mut input, mut output) = answered(typed.clone(), shown);
            let mut one = [0];
            while output.read(&mut one).unwrap() > 0 {}
            for reply in replies {
                input.write_all(reply).unwrap();
            }
            std::thread::sleep(PATIENCE + Duration::from_millis(500));
            typed.0.lock().unwrap().clone()
        }

        #[test]
        fn a_silent_client_is_replaced() {
            let typed = typed_after(b"\x1b[?9001h\x1b[6n", &[b"dir\r"]);
            assert_eq!(typed, b"dir\r\x1b[1;1R");
        }

        #[test]
        fn a_real_screen_replies_alone() {
            let typed = typed_after(b"\x1b[6n", &[b"\x1b[12", b";40R"]);
            assert_eq!(typed, b"\x1b[12;40R");
        }

        #[test]
        fn nothing_is_typed_unasked() {
            assert_eq!(typed_after(b"C:\\> \x1b[0m", &[b"dir\r"]), b"dir\r");
        }
    }
}

#[cfg(unix)]
pub mod shell {
    pub fn name() -> String {
        std::env::var("SHELL")
            .ok()
            .filter(|shell| std::path::Path::new(shell).is_file())
            .unwrap_or_else(|| "/bin/sh".into())
    }

    pub fn command_line(command: Option<&str>) -> (String, Vec<String>) {
        let mut args = Vec::new();
        // Apps opened from the Finder get a bare PATH; a login shell restores the user's.
        if cfg!(target_os = "macos") {
            args.push("-l".into());
        }
        if let Some(command) = command {
            args.extend(["-c".into(), command.into()]);
        }
        (name(), args)
    }

    pub fn interactive() -> (String, Vec<String>) {
        (name(), vec!["-l".into()])
    }

    pub fn has_terminal() -> bool {
        true
    }
}

#[cfg(windows)]
pub mod shell {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    const UTF8: &str = "$OutputEncoding = [Console]::InputEncoding = [Console]::OutputEncoding = \
                        New-Object System.Text.UTF8Encoding $false; $ProgressPreference = 'SilentlyContinue'";
    /// PowerShell alone turns every failure into 1.
    const EXIT: &str = "if (-not $?) { if ($LASTEXITCODE) { exit $LASTEXITCODE } else { exit 1 } }";

    pub fn name() -> String {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe")
    }

    pub fn command_line(command: Option<&str>) -> (String, Vec<String>) {
        let mut args: Vec<String> = ["-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass"]
            .map(Into::into)
            .into();
        match command {
            Some(command) => args.extend([
                "-NonInteractive".into(),
                "-Command".into(),
                format!("{UTF8}\n{command}\n{EXIT}"),
            ]),
            None => args.extend(["-Command".into(), "-".into()]),
        }
        (name(), args)
    }

    pub fn interactive() -> (String, Vec<String>) {
        let args = ["-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass"];
        (name(), args.map(Into::into).into())
    }

    /// Windows has pseudo-terminals since Windows 10 1809 and Server 2019.
    pub fn has_terminal() -> bool {
        // SAFETY: kernel32 is always loaded; both names are NUL-terminated.
        unsafe {
            let kernel = GetModuleHandleA(c"kernel32.dll".as_ptr().cast());
            GetProcAddress(kernel, c"CreatePseudoConsole".as_ptr().cast()).is_some()
        }
    }
}

#[cfg(unix)]
mod tree {
    use std::io;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    use super::super::guard;

    /// Set for each command and inherited by what it starts: on Linux, this finds the programs
    /// that left its group of processes.
    pub const MARK: &str = "VARCO_COMMAND";

    pub struct Mark(pub String);

    impl Mark {
        pub fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            Self(format!("{}{number}.", marks()))
        }
    }

    /// How the marks of all the commands of this Varco begin.
    pub fn marks() -> &'static str {
        static MARKS: LazyLock<String> = LazyLock::new(|| {
            let start = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
            format!("{}.{}.", std::process::id(), start.as_nanos())
        });
        &MARKS
    }

    #[cfg(target_os = "linux")]
    fn marked(beginning: &str) -> Vec<i32> {
        let wanted = format!("{MARK}={beginning}").into_bytes();
        let has_mark = |pid: &i32| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|vars| vars.split(|b| *b == 0).any(|var| var.starts_with(&wanted)))
        };
        let Ok(processes) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        processes
            .flatten()
            .filter_map(|process| process.file_name().to_str()?.parse().ok())
            .filter(has_mark)
            .collect()
    }

    /// macOS keeps the variables of other programs to itself.
    #[cfg(not(target_os = "linux"))]
    fn marked(_beginning: &str) -> Vec<i32> {
        Vec::new()
    }

    pub fn kill_marked(beginning: &str) {
        // Again, for what was being started meanwhile.
        for _ in 0..20 {
            let found = marked(beginning);
            if found.is_empty() {
                return;
            }
            for pid in found {
                // SAFETY: plain system call on a process that was just seen with our mark.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub struct Tree {
        group: i32,
        alive: AtomicBool,
        /// The command is over, but not all of its group. While that lasts, the number of the
        /// group cannot go to another program.
        left: AtomicBool,
        terminal: bool,
        mark: Mark,
    }

    impl Tree {
        fn new(pid: Option<u32>, terminal: bool, mark: Mark) -> io::Result<Self> {
            let pid = pid.ok_or_else(|| io::Error::other("already ended"))?;
            guard::watch(pid as i32);
            Ok(Self {
                group: pid as i32,
                alive: AtomicBool::new(true),
                left: AtomicBool::new(false),
                terminal,
                mark,
            })
        }

        pub fn of_child(child: &tokio::process::Child, mark: Mark) -> io::Result<Self> {
            Self::new(child.id(), false, mark)
        }

        pub fn of_terminal(child: &dyn portable_pty::Child, mark: Mark) -> io::Result<Self> {
            Self::new(child.process_id(), true, mark)
        }

        pub fn ended(&self) {
            self.left.store(self.signal(0), Ordering::SeqCst);
            self.alive.store(false, Ordering::SeqCst);
        }

        fn group_survives(&self) -> bool {
            let left = self.left.load(Ordering::SeqCst) && self.signal(0);
            self.left.store(left, Ordering::SeqCst);
            left
        }

        pub fn survives(&self) -> bool {
            self.group_survives() || !marked(&self.mark.0).is_empty()
        }

        pub fn kill(&self) {
            if self.terminal && self.alive.load(Ordering::SeqCst) {
                // An interactive shell passes the hang-up on to its jobs, each in its own group.
                self.signal(libc::SIGHUP);
                self.signal(libc::SIGCONT);
                std::thread::sleep(Duration::from_millis(200));
            }
            if self.alive.load(Ordering::SeqCst) || self.group_survives() {
                self.signal(libc::SIGKILL);
            }
            kill_marked(&self.mark.0);
        }

        fn signal(&self, signal: i32) -> bool {
            // SAFETY: plain system call on a process group this program created.
            unsafe { libc::killpg(self.group, signal) == 0 }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            guard::forget(self.group);
        }
    }
}

#[cfg(windows)]
mod tree {
    use std::io;
    use std::os::windows::io::RawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };

    /// A job object: Windows keeps in it every process the command starts, and stops them all
    /// when the last handle goes, even if this program is killed.
    pub struct Tree(HANDLE);

    // SAFETY: a job handle may be used from any thread.
    unsafe impl Send for Tree {}
    unsafe impl Sync for Tree {}

    impl Tree {
        fn new(process: Option<RawHandle>) -> io::Result<Self> {
            let process = process.ok_or_else(|| io::Error::other("already ended"))?;
            // SAFETY: the process handle is valid, its owner outlives this call.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let job = Self(job);
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let size = std::mem::size_of_val(&limits) as u32;
                let kind = JobObjectExtendedLimitInformation;
                if SetInformationJobObject(job.0, kind, (&raw const limits).cast(), size) == 0 {
                    return Err(io::Error::last_os_error());
                }
                // Fails only when the command is already over.
                AssignProcessToJobObject(job.0, process as HANDLE);
                Ok(job)
            }
        }

        pub fn of_child(child: &tokio::process::Child) -> io::Result<Self> {
            Self::new(child.raw_handle())
        }

        pub fn of_terminal(child: &dyn portable_pty::Child) -> io::Result<Self> {
            Self::new(child.as_raw_handle())
        }

        pub fn ended(&self) {}

        pub fn survives(&self) -> bool {
            // SAFETY: a plain structure of numbers, whose size is given.
            unsafe {
                let mut count: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
                let size = std::mem::size_of_val(&count) as u32;
                let kind = JobObjectBasicAccountingInformation;
                let into = (&raw mut count).cast();
                QueryInformationJobObject(self.0, kind, into, size, std::ptr::null_mut()) != 0
                    && count.ActiveProcesses > 0
            }
        }

        pub fn kill(&self) {
            // SAFETY: the job handle is open until drop.
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // SAFETY: owned handle, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Runs the command of the current system, gives its outputs and its exit code.
    async fn run(unix: &str, windows: &str, input: &str) -> (String, String, i32) {
        let command = if cfg!(windows) { windows } else { unix };
        let mut running = spawn(Request {
            command: Some(command.into()),
            terminal: None,
        })
        .unwrap();
        running.stdin.write_all(input.as_bytes()).await.unwrap();
        drop(running.stdin);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut stderr = running.stderr.take().unwrap();
        let (a, b) = tokio::join!(
            running.stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err)
        );
        a.unwrap();
        b.unwrap();
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
            running.exit.await.unwrap(),
        )
    }

    #[tokio::test]
    async fn exit_codes_are_kept() {
        assert_eq!(run("exit 7", "exit 7", "").await.2, 7);
        assert_eq!(run("sh -c 'exit 9'", "cmd /c exit 9", "").await.2, 9);
        assert_eq!(run("true", "$null", "").await.2, 0);
        assert!(!(run("ls /nowhere", "Get-Item C:\\nowhere", "").await.2 == 0));
        assert_eq!(run("true # done", "'ok' # done", "").await.2, 0);
    }

    #[tokio::test]
    async fn outputs_are_kept_apart() {
        let (out, err, _) = run(
            "echo out; echo err >&2",
            "'out'; [Console]::Error.WriteLine('err')",
            "",
        )
        .await;
        assert_eq!((out.trim(), err.trim()), ("out", "err"));
    }

    #[tokio::test]
    async fn large_outputs_are_complete() {
        let (out, _, _) = run(
            "head -c 5000000 /dev/zero | tr '\\0' x",
            "[Console]::Out.Write('x' * 5000000)",
            "",
        )
        .await;
        assert_eq!(out.len(), 5_000_000);
    }

    #[tokio::test]
    async fn accents_and_quotes_pass_both_ways() {
        let text = r#"printf '%s' "Été « l'œuf » \"ok\"""#;
        let windows = r#"[Console]::Out.Write("Été « l'œuf » `"ok`"")"#;
        assert_eq!(run(text, windows, "").await.0, "Été « l'œuf » \"ok\"");
    }

    #[tokio::test]
    async fn the_environment_is_the_user_s() {
        let (out, _, _) = run(
            "echo \"$HOME|$PATH|$(pwd)\"",
            "\"$env:USERPROFILE|$env:TEMP|$env:PATHEXT|$env:APPDATA\"",
            "",
        )
        .await;
        assert!(out.trim().split('|').all(|part| !part.is_empty()), "{out}");
    }

    #[tokio::test]
    async fn input_reaches_the_command() {
        let (out, _, _) = run("cat", "[Console]::In.ReadToEnd()", "é\nline 2").await;
        assert_eq!(out.trim().replace("\r\n", "\n"), "é\nline 2");
    }

    #[tokio::test]
    async fn an_open_input_does_not_hold_the_command() {
        let running = spawn(Request {
            command: Some("echo hi".into()),
            terminal: None,
        })
        .unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(20), running.exit).await;
        assert_eq!(exit.unwrap().unwrap(), 0);
    }

    #[tokio::test]
    async fn killing_stops_what_the_command_started() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("mark");
        let mark_text = mark.display();
        let command = if cfg!(windows) {
            format!(
                "powershell -NoProfile -Command \"'started'; Start-Sleep 3; Set-Content '{mark_text}' x\""
            )
        } else {
            format!("sh -c 'echo started; sleep 3; echo x > {mark_text}'; true")
        };
        let mut running = spawn(Request {
            command: Some(command),
            terminal: None,
        })
        .unwrap();
        let mut started = [0; 7];
        running.stdout.read_exact(&mut started).await.unwrap();
        running.control.kill();
        assert_ne!(running.exit.await.unwrap(), 0);
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!mark.exists());
    }

    #[tokio::test]
    async fn a_terminal_runs_what_is_typed() {
        let mut running = spawn(Request {
            command: None,
            terminal: Some(Terminal {
                kind: "xterm".into(),
                columns: 100,
                rows: 30,
            }),
        })
        .unwrap();
        running.control.resize(90, 20);
        running
            .stdin
            .write_all(b"echo $(6*7) $((6*7))\r\nexit\r\n")
            .await
            .unwrap();
        let mut out = Vec::new();
        let read = running.stdout.read_to_end(&mut out);
        let closed = tokio::time::timeout(Duration::from_secs(20), read)
            .await
            .is_ok();
        let out = String::from_utf8_lossy(&out);
        assert!(closed, "the terminal stays open: {out:?}");
        assert!(out.contains("42"), "{out}");
        tokio::time::timeout(Duration::from_secs(5), running.exit)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn killing_a_terminal_ends_it() {
        let running = spawn(Request {
            command: None,
            terminal: Some(Terminal {
                kind: "xterm".into(),
                columns: 80,
                rows: 24,
            }),
        })
        .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        running.control.kill();
        tokio::time::timeout(Duration::from_secs(5), running.exit)
            .await
            .unwrap()
            .unwrap();
    }
}
