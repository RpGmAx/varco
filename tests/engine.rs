//! Both ends on this machine, without Internet, driven by the real `ssh`.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use tokio::runtime::Runtime;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use varco::code::Code;
use varco::engine::Network;
use varco::engine::connect::{self, ConnectEvent, ConnectOptions, EndReason};
use varco::engine::info::PcInfo;
use varco::engine::share::{self, ShareCommand, ShareEvent, ShareOptions, StopReason};
use varco::key::{AllowedPc, PcKey};

/// The command of the current system.
fn pick<'a>(unix: &'a str, windows: &'a str) -> &'a str {
    if cfg!(windows) { windows } else { unix }
}

fn next<T>(runtime: &Runtime, events: &mut UnboundedReceiver<T>) -> T {
    let event = async { tokio::time::timeout(Duration::from_secs(40), events.recv()).await };
    runtime.block_on(event).expect("an event").expect("open")
}

struct Shared {
    commands: UnboundedSender<ShareCommand>,
    events: UnboundedReceiver<ShareEvent>,
    code: Code,
}

impl Shared {
    fn new(runtime: &Runtime, allowed: &[&Guest], idle: Duration) -> Self {
        Self::with(runtime, allowed, idle, Network::Local)
    }

    fn with(runtime: &Runtime, allowed: &[&Guest], idle: Duration, network: Network) -> Self {
        let (sender, mut events) = unbounded_channel();
        let options = ShareOptions {
            allowed: allowed.iter().map(|guest| guest.allowed()).collect(),
            network,
            idle,
            home: None,
        };
        let commands = share::start(runtime.handle(), options, move |event| {
            let _ = sender.send(event);
        });
        let ShareEvent::Ready { code } = next(runtime, &mut events) else {
            panic!("no code");
        };
        Self {
            commands,
            events,
            code: code.parse().unwrap(),
        }
    }

    fn until(&mut self, runtime: &Runtime, wanted: impl Fn(&ShareEvent) -> bool) -> ShareEvent {
        loop {
            let event = next(runtime, &mut self.events);
            if wanted(&event) {
                return event;
            }
        }
    }
}

struct Guest {
    dir: tempfile::TempDir,
    key: PcKey,
}

impl Guest {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let key = PcKey::load_or_create(dir.path(), "guest").unwrap();
        Self { dir, key }
    }

    fn allowed(&self) -> AllowedPc {
        AllowedPc::parse(&self.key.public_line()).unwrap()
    }

    fn connect(&self, runtime: &Runtime, code: &Code) -> Result<Link, EndReason> {
        self.connect_with(runtime, code, Network::Local)
    }

    fn connect_with(
        &self,
        runtime: &Runtime,
        code: &Code,
        network: Network,
    ) -> Result<Link, EndReason> {
        let (sender, mut events) = unbounded_channel();
        let options = ConnectOptions {
            code: code.clone(),
            key: self.key.tunnel_key(),
            network,
        };
        let stop = connect::start(runtime.handle(), options, move |event| {
            let _ = sender.send(event);
        });
        match next(runtime, &mut events) {
            ConnectEvent::Connected { info, port } => {
                let hosts = self.dir.path().join(format!("hosts-{port}"));
                let host_key = AllowedPc::host_key(code.id());
                std::fs::write(&hosts, format!("[127.0.0.1]:{port} {host_key}\n")).unwrap();
                Ok(Link {
                    _stop: stop,
                    events,
                    info,
                    port,
                    hosts,
                    key: self.key.path().to_owned(),
                })
            }
            ConnectEvent::Ended(reason) => Err(reason),
            other => panic!("{other:?}"),
        }
    }
}

struct Link {
    _stop: oneshot::Sender<()>,
    events: UnboundedReceiver<ConnectEvent>,
    info: PcInfo,
    port: u16,
    hosts: PathBuf,
    key: PathBuf,
}

impl Link {
    fn client(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.args([
            "-F",
            "none",
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
        ])
        .args(["-o", "StrictHostKeyChecking=yes", "-i"])
        .arg(&self.key)
        .arg("-o")
        .arg(format!("UserKnownHostsFile=\"{}\"", self.hosts.display()))
        .args([
            if program == "ssh" { "-p" } else { "-P" },
            &self.port.to_string(),
        ]);
        cmd
    }

    fn ssh(&self, command: &str) -> Output {
        self.client("ssh")
            .args(["-n", "anyone@127.0.0.1", command])
            .output()
            .unwrap()
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn pair(runtime: &Runtime) -> (Shared, Guest, Link) {
    let guest = Guest::new();
    let shared = Shared::new(runtime, &[&guest], share::IDLE_LIMIT);
    let link = guest.connect(runtime, &shared.code).unwrap();
    (shared, guest, link)
}

#[test]
fn commands_run_as_they_would_there() {
    let runtime = Runtime::new().unwrap();
    let (mut shared, _guest, link) = pair(&runtime);
    assert_eq!(link.info, PcInfo::current());

    let out = link.ssh(pick(
        "echo out; echo err >&2; exit 7",
        "'out'; [Console]::Error.WriteLine('err'); exit 7",
    ));
    assert_eq!(stdout(&out), "out");
    assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "err");
    assert_eq!(out.status.code(), Some(7));

    let text = "Été « l'œuf »";
    let out = link.ssh(&pick("echo \"TEXT\"", "\"TEXT\"").replace("TEXT", text));
    assert_eq!(stdout(&out), text);

    let out = link.ssh(pick(
        "head -c 5000000 /dev/zero | tr '\\0' x",
        "[Console]::Out.Write('x' * 5000000)",
    ));
    assert_eq!(out.stdout.len(), 5_000_000);

    let wanted = |event: &ShareEvent| matches!(event, ShareEvent::Ended { .. });
    let ShareEvent::Ended { exit, .. } = shared.until(&runtime, wanted) else {
        unreachable!()
    };
    assert_eq!(exit, 7);
}

#[test]
fn input_is_passed_on_and_may_stay_open() {
    let runtime = Runtime::new().unwrap();
    let (_shared, _guest, link) = pair(&runtime);
    let mut child = link
        .client("ssh")
        .args(["anyone@127.0.0.1", pick("cat", "[Console]::In.ReadToEnd()")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hello").unwrap();
    assert_eq!(stdout(&child.wait_with_output().unwrap()), "hello");

    let mut child = link
        .client("ssh")
        .args(["anyone@127.0.0.1", "echo hi"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let _open = child.stdin.take();
    assert_eq!(stdout(&child.wait_with_output().unwrap()), "hi");
}

#[test]
fn a_program_left_in_the_background_does_not_hold_ssh() {
    let runtime = Runtime::new().unwrap();
    let (_shared, _guest, link) = pair(&runtime);
    let ping = "Start-Process -NoNewWindow ping -ArgumentList '-n 30 127.0.0.1'; 'started'";
    let (silent, talkative, flood) = (
        "sleep 30 & echo started",
        "(for i in $(seq 100); do echo $i; sleep 0.3; done) & echo started",
        "(sleep 0.2; timeout 30 yes) & echo started",
    );
    for command in [silent, talkative, flood] {
        let start = Instant::now();
        let out = link.ssh(pick(command, ping));
        assert!(stdout(&out).contains("started"));
        let taken = start.elapsed();
        assert!(taken < Duration::from_secs(15), "{command}: {taken:?}");
    }
}

#[test]
fn twenty_commands_at_once() {
    let runtime = Runtime::new().unwrap();
    let (_shared, _guest, link) = pair(&runtime);
    std::thread::scope(|scope| {
        let runs: Vec<_> = (0..20)
            .map(|i| scope.spawn(move || (i, i)))
            .map(|handle| handle.join().unwrap().0)
            .map(|i| {
                let link = &link;
                scope.spawn(move || (i, link.ssh(&format!("echo {i}"))))
            })
            .collect();
        for run in runs {
            let (i, out) = run.join().unwrap();
            assert_eq!(stdout(&out), i.to_string());
        }
    });
}

#[test]
fn only_allowed_pcs_come_in() {
    let runtime = Runtime::new().unwrap();
    let (shared, _guest, mut link) = pair(&runtime);
    let stranger = Guest::new();
    let refused = stranger.connect(&runtime, &shared.code).err();
    assert_eq!(refused, Some(EndReason::NotAllowed));

    // Another user of the connecting PC, who found the local port.
    let key = std::mem::replace(&mut link.key, stranger.key.path().to_owned());
    let out = link.ssh("echo in");
    assert_eq!(out.status.code(), Some(255), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Permission denied"));
    link.key = key;

    let allow = ShareCommand::Allow(stranger.allowed());
    shared.commands.send(allow).unwrap();
    let second = loop {
        if let Ok(link) = stranger.connect(&runtime, &shared.code) {
            break link;
        }
    };
    assert_eq!(stdout(&second.ssh("echo two")), "two");
    assert_eq!(stdout(&link.ssh("echo one")), "one");
}

#[test]
fn a_crowd_of_strangers_does_not_keep_an_allowed_pc_out() {
    let runtime = Runtime::new().unwrap();
    let (shared, guest, link) = pair(&runtime);
    let mut crowd = Vec::new();
    for _ in 0..80 {
        let options = ConnectOptions {
            code: shared.code.clone(),
            key: Guest::new().key.tunnel_key(),
            network: Network::Local,
        };
        crowd.push(connect::start(runtime.handle(), options, |_| {}));
    }
    assert_eq!(stdout(&link.ssh("echo one")), "one");
    let second = guest.connect(&runtime, &shared.code).unwrap();
    assert_eq!(stdout(&second.ssh("echo two")), "two");
}

#[test]
fn another_pc_cannot_pose_as_the_shared_one() {
    let runtime = Runtime::new().unwrap();
    let (_shared, _guest, link) = pair(&runtime);
    let other = AllowedPc::host_key(Guest::new().key.tunnel_key().public());
    std::fs::write(&link.hosts, format!("[127.0.0.1]:{} {other}\n", link.port)).unwrap();
    let out = link.ssh("echo in");
    assert_eq!(out.status.code(), Some(255));
    assert_eq!(stdout(&out), "");
}

/// Starts a command that leaves a mark after four seconds unless it is stopped.
fn slow_mark(link: &Link, guest: &Guest) -> (std::process::Child, PathBuf) {
    let mark = guest.dir.path().join("mark");
    let command = pick(
        "sh -c 'sleep 4; echo x > \"MARK\"'; true",
        "powershell -NoProfile -Command \"Start-Sleep 4; Set-Content 'MARK' x\"",
    )
    .replace("MARK", &mark.display().to_string());
    let child = link
        .client("ssh")
        .args(["-n", "anyone@127.0.0.1", &command])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    (child, mark)
}

#[test]
fn revoking_cuts_the_connection_and_its_commands() {
    let runtime = Runtime::new().unwrap();
    let (mut shared, guest, mut link) = pair(&runtime);
    let (mut child, mark) = slow_mark(&link, &guest);
    shared.until(&runtime, |e| matches!(e, ShareEvent::Started { .. }));
    let revoke = ShareCommand::Revoke(guest.allowed().key);
    shared.commands.send(revoke).unwrap();
    let ended = next(&runtime, &mut link.events);
    assert_eq!(ended, ConnectEvent::Ended(EndReason::NotAllowed));
    shared.until(&runtime, |e| matches!(e, ShareEvent::Disconnected { .. }));
    assert!(!child.wait().unwrap().success());
    std::thread::sleep(Duration::from_secs(5));
    assert!(!mark.exists());
    let again = guest.connect(&runtime, &shared.code).err();
    assert_eq!(again, Some(EndReason::NotAllowed));
}

#[test]
fn stopping_ends_everything_and_the_code_with_it() {
    let runtime = Runtime::new().unwrap();
    let (mut shared, guest, mut link) = pair(&runtime);
    let (mut child, mark) = slow_mark(&link, &guest);
    shared.until(&runtime, |e| matches!(e, ShareEvent::Started { .. }));
    shared.commands.send(ShareCommand::Stop).unwrap();
    let stopped = ShareEvent::Stopped(StopReason::Asked);
    shared.until(&runtime, |event| *event == stopped);
    let ended = next(&runtime, &mut link.events);
    assert_eq!(ended, ConnectEvent::Ended(EndReason::Stopped));
    assert!(!child.wait().unwrap().success());
    std::thread::sleep(Duration::from_secs(5));
    assert!(!mark.exists());
    let again = guest.connect(&runtime, &shared.code).err();
    assert_eq!(again, Some(EndReason::Unreachable));
}

#[test]
fn interrupting_ssh_stops_the_command() {
    let runtime = Runtime::new().unwrap();
    let (mut shared, guest, link) = pair(&runtime);
    let (mut child, mark) = slow_mark(&link, &guest);
    shared.until(&runtime, |e| matches!(e, ShareEvent::Started { .. }));
    child.kill().unwrap();
    child.wait().unwrap();
    shared.until(&runtime, |e| matches!(e, ShareEvent::Ended { .. }));
    std::thread::sleep(Duration::from_secs(5));
    assert!(!mark.exists());
}

#[test]
fn sharing_ends_by_itself_when_unused() {
    let runtime = Runtime::new().unwrap();
    let guest = Guest::new();
    let mut shared = Shared::new(&runtime, &[&guest], Duration::from_secs(3));
    let link = guest.connect(&runtime, &shared.code).unwrap();
    // Longer than the limit, but at work.
    let out = link.ssh(pick("sleep 5; echo done", "Start-Sleep 5; 'done'"));
    assert_eq!(stdout(&out), "done");
    let idle = ShareEvent::Stopped(StopReason::Idle);
    shared.until(&runtime, |event| *event == idle);
}

#[test]
fn files_and_ports_are_refused() {
    let runtime = Runtime::new().unwrap();
    let (_shared, _guest, link) = pair(&runtime);
    let sftp = link
        .client("sftp")
        .args(["-b", "-", "anyone@127.0.0.1"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!sftp.status.success());
    let through = link
        .client("ssh")
        .args(["-n", "-W", "127.0.0.1:22", "anyone@127.0.0.1"])
        .output()
        .unwrap();
    assert!(!through.status.success());
    assert_eq!(stdout(&link.ssh("echo 'still here'")), "still here");
}

#[test]
fn a_terminal_opens() {
    let runtime = Runtime::new().unwrap();
    let (mut shared, _guest, link) = pair(&runtime);
    let mut child = link
        .client("ssh")
        .args(["-tt", "anyone@127.0.0.1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"echo $((6*7))\r").unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let typed = stdin.write_all(b"exit\r");
    let out = child.wait_with_output().unwrap();
    assert!(typed.is_ok(), "closed early: {}", stdout(&out));
    assert!(stdout(&out).contains("42"), "{}", stdout(&out));
    let started = shared.until(&runtime, |e| matches!(e, ShareEvent::Started { .. }));
    assert!(matches!(started, ShareEvent::Started { text: None, .. }));
}

/// Runs `command` with zeros as its input: `size` of them, or for ever.
fn fed(link: &Link, command: &str, size: Option<u64>) -> std::process::Child {
    let mut child = link
        .client("ssh")
        .args(["anyone@127.0.0.1", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut zeros = std::io::repeat(0).take(size.unwrap_or(u64::MAX));
    std::thread::spawn(move || std::io::copy(&mut zeros, &mut stdin));
    child
}

#[test]
fn a_command_that_ignores_its_input_can_still_be_stopped() {
    let sleep = pick("sleep 60", "Start-Sleep 60");
    let ended = |e: &ShareEvent| matches!(e, ShareEvent::Ended { .. });
    for revoked in [true, false] {
        let runtime = Runtime::new().unwrap();
        let (mut shared, guest, link) = pair(&runtime);
        let mut child = fed(&link, sleep, None);
        shared.until(&runtime, |e| matches!(e, ShareEvent::Started { .. }));
        // Time for every buffer on the way to fill up.
        std::thread::sleep(Duration::from_secs(5));
        let start = Instant::now();
        if revoked {
            let revoke = ShareCommand::Revoke(guest.allowed().key);
            shared.commands.send(revoke).unwrap();
        } else {
            child.kill().unwrap();
        }
        shared.until(&runtime, ended);
        assert!(start.elapsed() < Duration::from_secs(5), "{revoked}");
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn a_command_may_answer_without_reading_a_large_input() {
    let runtime = Runtime::new().unwrap();
    let (_shared, _guest, link) = pair(&runtime);
    let command = pick(
        "sleep 2; head -c 20000000 /dev/zero",
        "Start-Sleep 2; [Console]::Out.Write('x' * 20000000)",
    );
    let child = fed(&link, command, Some(20_000_000));
    let (sender, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || sender.send(child.wait_with_output().unwrap()));
    let out = done.recv_timeout(Duration::from_secs(30)).expect("an end");
    assert_eq!(out.stdout.len(), 20_000_000);
}

/// Programs that leave `alive` after two seconds and `mark` after eight.
fn leave_behind(link: &Link, dir: &std::path::Path) {
    let script = pick(
        "sleep 2; echo x > 'DIR/alive<n>'; sleep 6; echo x > 'DIR/mark<n>'",
        "Start-Sleep 2; Set-Content 'DIR/alive<n>' x; Start-Sleep 6; Set-Content 'DIR/mark<n>' x",
    )
    .replace("DIR", &dir.display().to_string());
    let mut ways = vec![pick(
        "(SCRIPT) >/dev/null 2>&1 &",
        "Start-Process -WindowStyle Hidden powershell -ArgumentList '-NoProfile','-Command',\"SCRIPT\"",
    )];
    if cfg!(target_os = "linux") {
        ways.push("setsid sh -c \"SCRIPT\" >/dev/null 2>&1 &");
    }
    for (n, way) in ways.iter().enumerate() {
        let script = script.replace("<n>", &n.to_string());
        assert!(link.ssh(&way.replace("SCRIPT", &script)).status.success());
    }
}

#[test]
fn programs_left_in_the_background_last_until_sharing_stops() {
    for revoked in [true, false] {
        let runtime = Runtime::new().unwrap();
        let (mut shared, guest, link) = pair(&runtime);
        let dir = guest.dir.path();
        leave_behind(&link, dir);
        std::thread::sleep(Duration::from_secs(4));
        assert!(dir.join("alive0").exists());
        if revoked {
            let revoke = ShareCommand::Revoke(guest.allowed().key);
            shared.commands.send(revoke).unwrap();
        } else {
            shared.commands.send(ShareCommand::Stop).unwrap();
            shared.until(&runtime, |e| matches!(e, ShareEvent::Stopped(_)));
        }
        std::thread::sleep(Duration::from_secs(7));
        for n in 0..2 {
            assert!(!dir.join(format!("mark{n}")).exists(), "{revoked} {n}");
        }
    }
}

/// Run by hand: `cargo test -- --ignored`. Needs the Internet and the public relays.
#[test]
#[ignore]
fn it_works_across_the_internet() {
    let runtime = Runtime::new().unwrap();
    let guest = Guest::new();
    let shared = Shared::with(&runtime, &[&guest], share::IDLE_LIMIT, Network::Public);
    let code = shared.code.to_string();
    assert!(code.len() < 200, "{code}");
    let link = guest.connect_with(&runtime, &shared.code, Network::Public);
    assert_eq!(stdout(&link.unwrap().ssh("echo hi")), "hi");
}
