//! The root helper, run here as the current user: same program, same pipes.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use varco::engine::Network;
use varco::engine::helper::{self, HelperEvent, ToHelper};
use varco::engine::share::{ShareCommand, ShareEvent, ShareOptions, StopReason};
use varco::key::{AllowedPc, PcKey};

fn options(key: &PcKey) -> ShareOptions {
    ShareOptions {
        allowed: vec![AllowedPc::parse(&key.public_line()).unwrap()],
        network: Network::Local,
        idle: Duration::from_secs(60),
        home: Some("/home/alex".into()),
    }
}

fn program() -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_varco"));
    program.arg(helper::ARGUMENT);
    program
}

#[test]
fn it_shares_and_stops_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let key = PcKey::load_or_create(dir.path(), "guest").unwrap();
    let (sender, events) = std::sync::mpsc::channel();
    let orders = helper::start(program(), move |event| sender.send(event).unwrap());
    let next = || events.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(next(), HelperEvent::Ready);
    assert!(orders.send(ToHelper::Start(options(&key))).is_ok());
    let ready = next();
    assert!(matches!(
        ready,
        HelperEvent::Share(ShareEvent::Ready { .. })
    ));
    assert!(orders.send(ToHelper::Command(ShareCommand::Stop)).is_ok());
    let stopped = ShareEvent::Stopped(StopReason::Asked);
    assert_eq!(next(), HelperEvent::Share(stopped));
    assert!(events.recv_timeout(Duration::from_secs(3)).is_err());
}

#[test]
fn a_refused_password_is_not_an_error() {
    for (script, wanted) in [
        ("exit 126", HelperEvent::Declined),
        (
            "echo no agent >&2; exit 127",
            HelperEvent::Failed("no agent".into()),
        ),
    ] {
        let (sender, events) = std::sync::mpsc::channel();
        let mut program = Command::new("sh");
        program.args(["-c", script]);
        let _orders = helper::start(program, move |event| sender.send(event).unwrap());
        let event = events.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(event, wanted);
    }
}

/// Nothing may go on as root once the window is gone.
#[test]
fn it_ends_with_its_commands_when_the_window_dies() {
    orphaned(false);
}

#[test]
fn its_commands_end_even_when_it_is_killed() {
    orphaned(true);
}

fn orphaned(killed: bool) {
    let dir = tempfile::tempdir().unwrap();
    let key = PcKey::load_or_create(dir.path(), "guest").unwrap();
    let mark = dir.path().join("mark");
    let mut child = program()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    lines.next().unwrap().unwrap();
    let start = serde_json::to_string(&ToHelper::Start(options(&key))).unwrap();
    writeln!(input, "{start}").unwrap();
    let ready = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    let ShareEvent::Ready { code } = ready else {
        panic!("{ready:?}")
    };
    let ssh = connect(&key, dir.path(), &code, &mark);
    while !lines.next().unwrap().unwrap().contains("Started") {}
    if killed {
        child.kill().unwrap();
    }
    drop(input);
    drop(lines);
    assert_eq!(child.wait().unwrap().success(), !killed);
    drop(ssh);
    std::thread::sleep(Duration::from_secs(5));
    assert!(!mark.exists());
}

/// Connects and starts a command that leaves a mark after four seconds.
fn connect(key: &PcKey, dir: &Path, code: &str, mark: &Path) -> impl Drop + use<> {
    use varco::engine::connect::{self, ConnectEvent, ConnectOptions};
    struct Ssh(
        std::process::Child,
        #[allow(dead_code)] (tokio::runtime::Runtime, tokio::sync::oneshot::Sender<()>),
    );
    impl Drop for Ssh {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (sender, events) = std::sync::mpsc::channel();
    let code: varco::code::Code = code.parse().unwrap();
    let options = ConnectOptions {
        code: code.clone(),
        key: key.tunnel_key(),
        network: Network::Local,
    };
    let stop = connect::start(runtime.handle(), options, move |event| {
        let _ = sender.send(event);
    });
    let event = events.recv_timeout(Duration::from_secs(20)).unwrap();
    let ConnectEvent::Connected { port, info } = event else {
        panic!("{event:?}")
    };
    assert_eq!(info.home, "/home/alex");
    let hosts = dir.join("hosts");
    let host_key = AllowedPc::host_key(code.id());
    std::fs::write(&hosts, format!("[127.0.0.1]:{port} {host_key}\n")).unwrap();
    let ssh = Command::new("ssh")
        .args(["-n", "-F", "none", "-o", "BatchMode=yes", "-i"])
        .arg(key.path())
        .arg("-o")
        .arg(format!("UserKnownHostsFile={}", hosts.display()))
        .args(["-p", &port.to_string(), "varco@127.0.0.1"])
        .arg(format!(
            "sh -c 'sleep 4; echo x > {}'; true",
            mark.display()
        ))
        .spawn()
        .unwrap();
    Ssh(ssh, (runtime, stop))
}
