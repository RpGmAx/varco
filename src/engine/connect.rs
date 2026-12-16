use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use iroh::endpoint::{Connection, ConnectionError};
use iroh::{Endpoint, SecretKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};

use super::info::PcInfo;
use super::{ALPN, CLOSE_NOT_ALLOWED, CLOSE_STOPPED, Network, STREAM_INFO, STREAM_SSH};
use crate::code::Code;

/// Beyond this the person is better told than kept waiting.
const FIRST_ATTEMPT: Duration = Duration::from_secs(30);
/// A shared PC that went to sleep or lost its network may come back.
const RETRIES: Duration = Duration::from_secs(10 * 60);

pub struct ConnectOptions {
    pub code: Code,
    pub key: SecretKey,
    pub network: Network,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectEvent {
    /// `ssh` finds the shared PC on this port of 127.0.0.1.
    Connected {
        info: PcInfo,
        port: u16,
    },
    Retrying,
    Reconnected,
    Ended(EndReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndReason {
    NotAllowed,
    Unreachable,
    /// By the shared PC.
    Stopped,
    ByUser,
    Failed(String),
}

/// Keeps the connection until the returned sender is used or dropped.
pub fn start(
    runtime: &tokio::runtime::Handle,
    options: ConnectOptions,
    on_event: impl Fn(ConnectEvent) + Send + Sync + 'static,
) -> oneshot::Sender<()> {
    let (stop, stopped) = oneshot::channel();
    runtime.spawn(async move {
        let endpoint = match open(&options).await {
            Ok(endpoint) => endpoint,
            Err(e) => {
                let reason = EndReason::Failed(format!("{e:#}"));
                return on_event(ConnectEvent::Ended(reason));
            }
        };
        let reason = tokio::select! {
            reason = keep(&endpoint, &options.code, &on_event) => reason,
            _ = stopped => EndReason::ByUser,
        };
        let _ = tokio::time::timeout(Duration::from_secs(3), endpoint.close()).await;
        on_event(ConnectEvent::Ended(reason));
    });
    stop
}

async fn open(options: &ConnectOptions) -> Result<Endpoint> {
    Ok(options
        .network
        .endpoint(options.key.clone())?
        .bind()
        .await?)
}

async fn keep(endpoint: &Endpoint, code: &Code, on_event: &impl Fn(ConnectEvent)) -> EndReason {
    let (mut connection, info) = match reach(endpoint, code, FIRST_ATTEMPT).await {
        Ok(reached) => reached,
        Err(reason) => return reason,
    };
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(listener) => listener,
        Err(e) => return EndReason::Failed(e.to_string()),
    };
    let port = listener.local_addr().map(|addr| addr.port()).unwrap_or(0);
    let (current, live) = watch::channel(Some(connection.clone()));
    // Aborted with the set when this function ends, whatever the way.
    let mut forwarder = tokio::task::JoinSet::new();
    forwarder.spawn(forward(listener, live));
    on_event(ConnectEvent::Connected { info, port });
    loop {
        if let Some(reason) = verdict(&connection.closed().await) {
            return reason;
        }
        current.send_replace(None);
        on_event(ConnectEvent::Retrying);
        connection = match reach(endpoint, code, RETRIES).await {
            Ok((connection, _)) => connection,
            Err(reason) => return reason,
        };
        current.send_replace(Some(connection.clone()));
        on_event(ConnectEvent::Reconnected);
    }
}

/// What the shared PC said when it closed, or None if the link was merely lost.
fn verdict(error: &ConnectionError) -> Option<EndReason> {
    let ConnectionError::ApplicationClosed(close) = error else {
        return None;
    };
    match u32::try_from(close.error_code.into_inner()) {
        Ok(CLOSE_NOT_ALLOWED) => Some(EndReason::NotAllowed),
        Ok(CLOSE_STOPPED) => Some(EndReason::Stopped),
        _ => None,
    }
}

async fn reach(
    endpoint: &Endpoint,
    code: &Code,
    limit: Duration,
) -> Result<(Connection, PcInfo), EndReason> {
    let end = Instant::now() + limit;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(EndReason::Unreachable);
        }
        let attempt = async {
            let connection = endpoint.connect(code.addr().clone(), ALPN).await.ok()?;
            match ask_info(&connection).await {
                Ok(info) => Some(Ok((connection, info))),
                // The refusal arrives as a closed connection, just after it was accepted.
                Err(_) => {
                    let closed = connection.closed();
                    let error = tokio::time::timeout(Duration::from_secs(2), closed).await;
                    verdict(&error.ok()?).map(Err)
                }
            }
        };
        let attempt = tokio::time::timeout(left.min(Duration::from_secs(20)), attempt);
        if let Ok(Some(answer)) = attempt.await {
            return answer;
        }
        tokio::time::sleep(left.min(Duration::from_secs(1))).await;
    }
}

async fn ask_info(connection: &Connection) -> Result<PcInfo> {
    let (mut send, recv) = connection.open_bi().await?;
    send.write_u8(STREAM_INFO).await?;
    send.finish()?;
    let mut answer = Vec::new();
    recv.take(64 * 1024).read_to_end(&mut answer).await?;
    let info: PcInfo = serde_json::from_slice(&answer).context("unexpected answer")?;
    Ok(info.tamed())
}

async fn forward(listener: TcpListener, live: watch::Receiver<Option<Connection>>) {
    let mut sessions = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((tcp, _)) => {
                    sessions.spawn(session(tcp, live.clone()));
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(_) = sessions.join_next() => {}
        }
    }
}

/// `ssh` is gone, even if what it sent last is still waiting for the shared PC.
async fn closed(tcp: &tokio::net::tcp::WriteHalf<'_>) {
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = tcp.as_ref().ready(tokio::io::Interest::READABLE);
        let state = tokio::time::timeout(Duration::ZERO, now).await;
        if state.is_ok_and(|state| state.is_ok_and(|state| state.is_read_closed())) {
            return;
        }
    }
}

/// While the link is being restored, `ssh` waits here instead of failing.
async fn session(mut tcp: TcpStream, mut live: watch::Receiver<Option<Connection>>) {
    let _ = tcp.set_nodelay(true);
    let connection = match live.wait_for(Option::is_some).await {
        Ok(connection) => connection.clone(),
        Err(_) => return,
    };
    let Some(connection) = connection else { return };
    let Ok((mut send, mut recv)) = connection.open_bi().await else {
        return;
    };
    if send.write_u8(STREAM_SSH).await.is_ok() {
        let (mut from_ssh, mut to_ssh) = tcp.split();
        let back = async {
            let mut buffer = vec![0; 64 * 1024];
            loop {
                let read = tokio::select! {
                    read = recv.read(&mut buffer) => read,
                    () = closed(&to_ssh) => return,
                };
                match read {
                    Ok(Some(n)) if to_ssh.write_all(&buffer[..n]).await.is_ok() => {}
                    _ => break,
                }
            }
            let _ = to_ssh.shutdown().await;
        };
        // `ssh` never closes one way only: whichever ends first, all is over.
        tokio::select! {
            _ = tokio::io::copy(&mut from_ssh, &mut send) => {}
            () = back => {}
        }
    }
}
