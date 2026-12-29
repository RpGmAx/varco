use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, Incoming};
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::exec::Control;
use super::info::PcInfo;
use super::{ALPN, CLOSE_NOT_ALLOWED, CLOSE_STOPPED, Network, STREAM_INFO, STREAM_SSH, server};
use crate::code::Code;
use crate::key::AllowedPc;

/// Sharing left open by mistake ends by itself.
pub const IDLE_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

/// Newcomers being identified at once. Others are turned away at no cost, and an allowed PC tries
/// again by itself: someone who only has the code cannot exhaust this PC.
const AT_THE_DOOR: usize = 32;
const IDENTIFICATION: Duration = Duration::from_secs(10);
/// Refused PCs waited for at once, so that they learn why.
const BEING_REFUSED: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareOptions {
    pub allowed: Vec<AllowedPc>,
    pub network: Network,
    pub idle: Duration,
    /// The home folder of the person at this PC, when commands run as someone else.
    pub home: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShareCommand {
    Allow(AllowedPc),
    /// The key to forget; its connections are cut.
    Revoke(String),
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShareEvent {
    Ready {
        code: String,
    },
    /// No relay answers so far; `Ready` follows as soon as one does.
    Offline,
    /// The same, but something does answer in place of the relays.
    Blocked,
    Connected {
        connection: u64,
        pc: AllowedPc,
    },
    Disconnected {
        connection: u64,
    },
    /// `text` is None for an interactive terminal.
    Started {
        command: u64,
        connection: u64,
        text: Option<String>,
    },
    Ended {
        command: u64,
        exit: i32,
    },
    Activity,
    Stopped(StopReason),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    Asked,
    Idle,
    Failed(String),
}

/// Whom a command belongs to.
pub(super) struct Owner {
    pub connection: u64,
    pub session: u64,
    /// Of the connected PC.
    pub key: String,
}

struct Job {
    owner: Owner,
    terminal: bool,
    control: Control,
}

pub(super) struct Shared {
    on_event: Box<dyn Fn(ShareEvent) + Send + Sync>,
    allowed: RwLock<Vec<AllowedPc>>,
    connections: Mutex<HashMap<u64, (EndpointId, Connection)>>,
    jobs: Mutex<HashMap<u64, Job>>,
    /// Commands that are over but left programs running, with the key of their PC.
    left: Mutex<Vec<(String, Control)>>,
    stopped: AtomicBool,
    activity: Mutex<Instant>,
    next: AtomicU64,
    home: Option<String>,
    door: Arc<Semaphore>,
    refusals: Semaphore,
}

impl Shared {
    pub fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    pub fn emit(&self, event: ShareEvent) {
        (self.on_event)(event);
    }

    /// At most one event per second: the window only shows the time.
    pub fn touch(&self) {
        let mut last = self.activity.lock().unwrap();
        let announce = last.elapsed() > Duration::from_secs(1);
        *last = Instant::now();
        drop(last);
        if announce {
            self.emit(ShareEvent::Activity);
        }
    }

    pub fn started(
        &self,
        owner: Owner,
        text: Option<String>,
        terminal: bool,
        control: Control,
    ) -> u64 {
        let command = self.next_id();
        let connection = owner.connection;
        let key = owner.key.clone();
        let job = Job {
            owner,
            terminal,
            control: control.clone(),
        };
        self.jobs.lock().unwrap().insert(command, job);
        self.emit(ShareEvent::Started {
            command,
            connection,
            text,
        });
        self.touch();
        // Registered first: a revocation in between finds it.
        if !self.may_run(&key) {
            control.kill();
        }
        command
    }

    fn may_run(&self, key: &str) -> bool {
        let allowed = self.allowed.read().unwrap();
        !self.stopped.load(Ordering::SeqCst) && allowed.iter().any(|pc| pc.key == key)
    }

    pub fn ended(&self, command: u64, exit: i32) {
        let found = {
            let jobs = self.jobs.lock().unwrap();
            jobs.get(&command)
                .map(|job| (job.owner.key.clone(), job.control.clone()))
        };
        if let Some((key, control)) = found
            && control.survives()
        {
            self.left
                .lock()
                .unwrap()
                .push((key.clone(), control.clone()));
            if !self.may_run(&key) {
                control.kill();
            }
        }
        self.jobs.lock().unwrap().remove(&command);
        self.emit(ShareEvent::Ended { command, exit });
    }

    pub fn kill_session(&self, session: u64) {
        self.kill(|owner| owner.session == session);
    }

    /// Those of a revoked PC, or of every PC, with what former commands left running.
    fn kill_all(&self, key: Option<&str>) {
        let concerned = |of: &str| key.is_none_or(|key| key == of);
        self.kill(|owner| concerned(&owner.key));
        let mut left = self.left.lock().unwrap();
        for (_, control) in left.extract_if(.., |(of, _)| concerned(of)) {
            control.kill();
        }
    }

    fn kill(&self, which: impl Fn(&Owner) -> bool) {
        let jobs = self.jobs.lock().unwrap();
        let controls: Vec<_> = jobs
            .values()
            .filter(|job| which(&job.owner))
            .map(|job| job.control.clone())
            .collect();
        drop(jobs);
        for control in controls {
            control.kill();
        }
    }

    fn forget_what_is_over(&self) {
        let mut left = self.left.lock().unwrap();
        left.retain(|(_, control)| control.survives());
    }

    fn allowed(&self, id: EndpointId) -> Option<AllowedPc> {
        let allowed = self.allowed.read().unwrap();
        allowed.iter().find(|pc| pc.id() == Some(id)).cloned()
    }

    /// A command still running counts as activity; a terminal left open does not.
    fn idle_for(&self) -> Duration {
        if self.jobs.lock().unwrap().values().any(|job| !job.terminal) {
            return Duration::ZERO;
        }
        self.activity.lock().unwrap().elapsed()
    }
}

/// Opens this PC to the allowed ones until `Stop`, or until the returned sender is dropped.
pub fn start(
    runtime: &tokio::runtime::Handle,
    options: ShareOptions,
    on_event: impl Fn(ShareEvent) + Send + Sync + 'static,
) -> UnboundedSender<ShareCommand> {
    let (commands, mut orders) = unbounded_channel();
    let shared = Arc::new(Shared {
        on_event: Box::new(on_event),
        allowed: RwLock::new(options.allowed),
        connections: Mutex::default(),
        jobs: Mutex::default(),
        left: Mutex::default(),
        stopped: AtomicBool::new(false),
        activity: Mutex::new(Instant::now()),
        next: AtomicU64::new(1),
        home: options.home,
        door: Arc::new(Semaphore::new(AT_THE_DOOR)),
        refusals: Semaphore::new(BEING_REFUSED),
    });
    runtime.spawn(async move {
        // A new identity each time: the codes of former sessions lead nowhere.
        let key = SecretKey::generate();
        let endpoint = match open(&key, options.network).await {
            Ok(endpoint) => endpoint,
            Err(e) => {
                let reason = StopReason::Failed(format!("{e:#}"));
                return shared.emit(ShareEvent::Stopped(reason));
            }
        };
        let announce = tokio::spawn(announce(endpoint.clone(), options.network, shared.clone()));
        let ssh = Arc::new(server::config(&key));
        let mut clock = tokio::time::interval(options.idle.min(Duration::from_secs(30)) / 4);
        let reason = loop {
            tokio::select! {
                order = orders.recv() => match order {
                    Some(ShareCommand::Allow(pc)) => {
                        let mut allowed = shared.allowed.write().unwrap();
                        allowed.retain(|other| other.key != pc.key);
                        allowed.push(pc);
                    }
                    Some(ShareCommand::Revoke(key)) => {
                        revoke(&shared, &key);
                        let shared = shared.clone();
                        tokio::task::spawn_blocking(move || shared.kill_all(Some(&key)));
                    }
                    Some(ShareCommand::Stop) | None => break StopReason::Asked,
                },
                Some(incoming) = endpoint.accept() => {
                    match shared.door.clone().try_acquire_owned() {
                        Ok(place) => {
                            tokio::spawn(welcome(incoming, place, shared.clone(), ssh.clone()));
                        }
                        Err(_) => incoming.refuse(),
                    }
                }
                _ = clock.tick() => {
                    if shared.idle_for() >= options.idle {
                        break StopReason::Idle;
                    }
                    let shared = shared.clone();
                    tokio::task::spawn_blocking(move || shared.forget_what_is_over());
                }
            }
        };
        announce.abort();
        shared.stopped.store(true, Ordering::SeqCst);
        let kill = shared.clone();
        let _ = tokio::task::spawn_blocking(move || kill.kill_all(None)).await;
        for (_, connection) in shared.connections.lock().unwrap().values() {
            connection.close(CLOSE_STOPPED.into(), b"stopped");
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), endpoint.close()).await;
        shared.emit(ShareEvent::Stopped(reason));
    });
    commands
}

async fn open(key: &SecretKey, network: Network) -> anyhow::Result<Endpoint> {
    let endpoint = network
        .endpoint(key.clone())?
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;
    Ok(endpoint)
}

async fn announce(endpoint: Endpoint, network: Network, shared: Arc<Shared>) {
    let mut code = Code::new(endpoint.addr());
    if network == Network::Public {
        let online = endpoint.online();
        tokio::pin!(online);
        let mut told = None;
        while tokio::time::timeout(Duration::from_secs(15), &mut online)
            .await
            .is_err()
        {
            let hosts = RelayMode::Default
                .relay_map()
                .urls::<Vec<_>>()
                .into_iter()
                .filter_map(|url| Some((url.host_str()?.to_owned(), 443)));
            let trouble = tokio::select! {
                () = &mut online => break,
                accepted = any_accepts(hosts) => match accepted {
                    true => ShareEvent::Blocked,
                    false => ShareEvent::Offline,
                },
            };
            if told.as_ref() != Some(&trouble) {
                shared.emit(trouble.clone());
                told = Some(trouble);
            }
        }
        code = Code::new(endpoint.addr()).without_ips();
    }
    shared.emit(ShareEvent::Ready {
        code: code.to_string(),
    });
}

/// Whether one of these at least takes connections. A DNS filter or a firewall that shows its
/// own page does, where a PC without Internet access reaches nothing.
async fn any_accepts(hosts: impl IntoIterator<Item = (String, u16)>) -> bool {
    let mut attempts: tokio::task::JoinSet<_> = hosts
        .into_iter()
        .map(|host| async move {
            let attempt = tokio::net::TcpStream::connect(host);
            matches!(
                tokio::time::timeout(Duration::from_secs(5), attempt).await,
                Ok(Ok(_))
            )
        })
        .collect();
    while let Some(accepted) = attempts.join_next().await {
        if accepted.unwrap_or(false) {
            return true;
        }
    }
    false
}

fn revoke(shared: &Arc<Shared>, key: &str) {
    let mut allowed = shared.allowed.write().unwrap();
    let revoked: Vec<_> = allowed
        .iter()
        .filter(|pc| pc.key == key)
        .filter_map(AllowedPc::id)
        .collect();
    allowed.retain(|pc| pc.key != key);
    drop(allowed);
    for (id, connection) in shared.connections.lock().unwrap().values() {
        if revoked.contains(id) {
            connection.close(CLOSE_NOT_ALLOWED.into(), b"not allowed");
        }
    }
}

async fn welcome(
    incoming: Incoming,
    place: OwnedSemaphorePermit,
    shared: Arc<Shared>,
    ssh: Arc<russh::server::Config>,
) {
    let Ok(Ok(connection)) = tokio::time::timeout(IDENTIFICATION, incoming).await else {
        return;
    };
    drop(place);
    let id = connection.remote_id();
    let number = shared.next_id();
    // Registered before the check: a revocation in between finds it and closes it.
    let entry = (id, connection.clone());
    shared.connections.lock().unwrap().insert(number, entry);
    let Some(pc) = shared.allowed(id) else {
        shared.connections.lock().unwrap().remove(&number);
        connection.close(CLOSE_NOT_ALLOWED.into(), b"not allowed");
        // Dropping the connection at once could lose the reason.
        if let Ok(_place) = shared.refusals.try_acquire() {
            let _ = tokio::time::timeout(Duration::from_secs(5), connection.closed()).await;
        }
        return;
    };
    shared.touch();
    shared.emit(ShareEvent::Connected {
        connection: number,
        pc: pc.clone(),
    });
    while let Ok((mut send, mut recv)) = connection.accept_bi().await {
        let (shared, ssh, pc) = (shared.clone(), ssh.clone(), pc.clone());
        tokio::spawn(async move {
            match recv.read_u8().await {
                Ok(STREAM_INFO) => {
                    let info = tokio::task::spawn_blocking(PcInfo::current).await;
                    if let Ok(mut info) = info {
                        info.home = shared.home.clone().unwrap_or(info.home);
                        let info = serde_json::to_vec(&info).expect("plain texts encode");
                        let _ = send.write_all(&info).await;
                        let _ = send.finish();
                        let _ = send.stopped().await;
                    }
                }
                Ok(STREAM_SSH) => {
                    // Known even while the session stands still.
                    let gone = send.stopped();
                    let stream = tokio::io::join(recv, send);
                    server::serve(stream, ssh, shared, number, pc, gone).await;
                }
                _ => {}
            }
        });
    }
    shared.connections.lock().unwrap().remove(&number);
    let kill = shared.clone();
    tokio::task::spawn_blocking(move || kill.kill(|owner| owner.connection == number));
    shared.emit(ShareEvent::Disconnected { connection: number });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn something_that_takes_connections_is_told_from_nothing() {
        let open = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host =
            |l: &tokio::net::TcpListener| ("127.0.0.1".into(), l.local_addr().unwrap().port());
        let (open_host, closed_host) = (host(&open), host(&closed));
        drop(closed);
        assert!(!any_accepts([closed_host.clone()]).await);
        assert!(any_accepts([closed_host, open_host]).await);
    }
}
