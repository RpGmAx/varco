use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

use iroh::SecretKey;
use russh::keys::ssh_key;
use russh::server::{
    self, Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Session, VerifiedPublicKey,
};
use russh::{Channel, ChannelId, ChannelMsg, MethodKind, MethodSet, Pty};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Semaphore;

use super::exec::{self, Request, Terminal};
use super::share::{Owner, Shared};
use crate::key::{AllowedPc, openssh_key};

/// How long to wait for more output once the command itself is over: a program it left in
/// the background may keep the output open for ever.
const LAST_OUTPUT: Duration = Duration::from_secs(1);
/// The same when that program keeps writing, not counting the time the other end takes to read.
const LAST_OUTPUT_MAX: Duration = Duration::from_secs(3);
/// More than the pipes can hold: what comes after was written once the command was over.
const LAST_OUTPUT_SIZE: usize = 2 << 20;

/// What a command may leave unread. The SSH session stands still beyond that, its outputs
/// included, until the command reads on.
const UNREAD: usize = 64 * 1024 * 1024;

pub fn config(host_key: &SecretKey) -> server::Config {
    let host_key = openssh_key(&host_key.to_bytes(), "").expect("a valid key encodes");
    server::Config {
        methods: MethodSet::from(&[MethodKind::PublicKey][..]),
        keys: vec![host_key],
        auth_rejection_time: Duration::from_millis(200),
        auth_rejection_time_initial: Some(Duration::ZERO),
        inactivity_timeout: None,
        ..Default::default()
    }
}

pub async fn serve(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    config: Arc<server::Config>,
    shared: Arc<Shared>,
    connection: u64,
    pc: AllowedPc,
    gone: impl Future,
) {
    let session = shared.next_id();
    let handler = Handler {
        shared: shared.clone(),
        connection,
        session,
        pc,
        channels: HashMap::new(),
        terminals: HashMap::new(),
    };
    if let Ok(running) = server::run_stream(config, stream, handler).await {
        tokio::select! {
            _ = running => {}
            _ = gone => {}
        }
    }
    let _ = tokio::task::spawn_blocking(move || shared.kill_session(session)).await;
}

struct Handler {
    shared: Arc<Shared>,
    connection: u64,
    session: u64,
    pc: AllowedPc,
    channels: HashMap<ChannelId, Channel<Msg>>,
    terminals: HashMap<ChannelId, Terminal>,
}

impl Handler {
    /// The tunnel already checked the PC. This one is about the program behind it: another
    /// user of the connecting PC can reach its local port, but does not hold the key.
    fn check(&self, key: &ssh_key::PublicKey) -> Auth {
        let same = AllowedPc::parse(&key.to_openssh().unwrap_or_default())
            .is_ok_and(|offered| offered.key == self.pc.key);
        if same { Auth::Accept } else { Auth::reject() }
    }

    fn run(
        &mut self,
        id: ChannelId,
        command: Option<String>,
        session: &mut Session,
    ) -> Result<(), russh::Error> {
        let Some(channel) = self.channels.remove(&id) else {
            return session.channel_failure(id);
        };
        let request = Request {
            command,
            terminal: self.terminals.remove(&id),
        };
        session.channel_success(id)?;
        let owner = Owner {
            connection: self.connection,
            session: self.session,
            key: self.pc.key.clone(),
        };
        tokio::spawn(run(channel, request, self.shared.clone(), owner));
        Ok(())
    }
}

impl server::Handler for Handler {
    type Error = russh::Error;

    async fn auth_publickey_offered(
        &mut self,
        _user: &str,
        key: PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(self.check(key.public_key))
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(self.check(key.public_key))
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        columns: u32,
        rows: u32,
        _width: u32,
        _height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let terminal = Terminal {
            kind: term.into(),
            columns: columns.try_into().unwrap_or(80),
            rows: rows.try_into().unwrap_or(24),
        };
        self.terminals.insert(channel, terminal);
        session.channel_success(channel)
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(command).into_owned();
        self.run(channel, Some(command), session)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.run(channel, None, session)
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)
    }
}

async fn run(channel: Channel<Msg>, request: Request, shared: Arc<Shared>, owner: Owner) {
    let (mut incoming, outgoing) = channel.split();
    let text = request.command.clone();
    let terminal = request.terminal.is_some();
    let running = match exec::spawn(request) {
        Ok(running) => running,
        Err(e) => {
            let _ = outgoing
                .extended_data_bytes(1, format!("varco: {e:#}\r\n").into_bytes())
                .await;
            let _ = outgoing.exit_status(127).await;
            let _ = outgoing.close().await;
            return;
        }
    };
    let control = running.control.clone();
    let command = shared.started(owner, text, terminal, control.clone());

    let flow = Flow::default();
    let output = async {
        let stdout = copy(running.stdout, outgoing.make_writer(), &shared, &flow);
        let stderr = async {
            if let Some(stderr) = running.stderr {
                copy(stderr, outgoing.make_writer_ext(Some(1)), &shared, &flow).await;
            }
        };
        tokio::join!(stdout, stderr);
    };
    let over = async {
        tokio::pin!(output);
        let mut exit = running.exit;
        tokio::select! {
            () = &mut output => exit.await.unwrap_or(-1),
            code = &mut exit => {
                let (mut quiet, mut waited) = (Duration::ZERO, Duration::ZERO);
                let start = flow.moved.load(Ordering::Relaxed);
                let mut seen = start;
                let step = Duration::from_millis(50);
                while quiet < LAST_OUTPUT
                    && waited < LAST_OUTPUT_MAX
                    && seen - start < LAST_OUTPUT_SIZE
                {
                    if tokio::time::timeout(step, &mut output).await.is_ok() {
                        break;
                    }
                    let now = flow.moved.load(Ordering::Relaxed);
                    let writing = flow.writing.load(Ordering::Relaxed) > 0;
                    if !writing {
                        waited += step;
                    }
                    quiet = match now == seen && !writing {
                        true => quiet + step,
                        false => Duration::ZERO,
                    };
                    seen = now;
                }
                code.unwrap_or(-1)
            }
        }
    };
    let (queue, mut unread) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
    let room = Semaphore::new(UNREAD);
    let feed = async {
        let mut pipe = running.stdin;
        while let Some(data) = unread.recv().await {
            let written = async {
                pipe.write_all(&data).await?;
                pipe.flush().await
            };
            if written.await.is_err() {
                break;
            }
            room.add_permits(data.len());
        }
        room.close();
        // Closing the input of a terminal would hang it up before its last words.
        if terminal {
            std::future::pending::<()>().await;
        }
        drop(pipe);
        std::future::pending::<()>().await;
    };
    let input = async {
        let mut queue = Some(queue);
        loop {
            match incoming.wait().await {
                Some(ChannelMsg::Data { data }) => {
                    shared.touch();
                    if let Some(queue) = &queue
                        && let Ok(taken) = room.acquire_many(data.len() as u32).await
                    {
                        taken.forget();
                        let _ = queue.send(data);
                    }
                }
                Some(ChannelMsg::Eof) => queue = None,
                Some(ChannelMsg::WindowChange {
                    col_width,
                    row_height,
                    ..
                }) => control.resize(
                    col_width.try_into().unwrap_or(80),
                    row_height.try_into().unwrap_or(24),
                ),
                Some(ChannelMsg::Signal { .. }) => {
                    let control = control.clone();
                    tokio::task::spawn_blocking(move || control.kill());
                }
                Some(ChannelMsg::Close) | None => return,
                Some(_) => {}
            }
        }
    };
    let exit = tokio::select! {
        exit = over => exit,
        () = feed => -1,
        () = input => {
            let control = control.clone();
            let _ = tokio::task::spawn_blocking(move || control.kill()).await;
            -1
        }
    };
    let _ = tokio::task::spawn_blocking(move || shared.ended(command, exit)).await;
    let _ = outgoing.eof().await;
    let _ = outgoing.exit_status(exit as u32).await;
    let _ = outgoing.close().await;
}

/// Tells « nothing left to send » from « the other end is slow to take it ».
#[derive(Default)]
struct Flow {
    writing: AtomicU32,
    moved: AtomicUsize,
}

async fn copy(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    shared: &Shared,
    flow: &Flow,
) {
    let mut buffer = vec![0; 32 * 1024];
    while let Ok(n @ 1..) = from.read(&mut buffer).await {
        shared.touch();
        flow.writing.fetch_add(1, Ordering::Relaxed);
        let written = async {
            to.write_all(&buffer[..n]).await?;
            to.flush().await
        };
        let failed = written.await.is_err();
        flow.moved.fetch_add(n, Ordering::Relaxed);
        flow.writing.fetch_sub(1, Ordering::Relaxed);
        if failed {
            break;
        }
    }
}
