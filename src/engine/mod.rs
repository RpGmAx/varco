//! Both ends of the passage, without any window: each one is started with a callback that
//! receives its events, and driven through the commands it returns.

pub mod connect;
pub mod exec;
#[cfg(unix)]
pub mod guard;
pub mod helper;
pub mod info;
mod server;
pub mod share;

use iroh::endpoint::{Builder, presets};
use iroh::{Endpoint, RelayMode, SecretKey};
use serde::{Deserialize, Serialize};

const ALPN: &[u8] = b"varco/1";

/// First byte of every stream the connecting PC opens.
const STREAM_INFO: u8 = b'i';
const STREAM_SSH: u8 = b's';

/// Why a connection was closed, as told to the other end.
const CLOSE_NOT_ALLOWED: u32 = 1;
const CLOSE_STOPPED: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Network {
    Public,
    /// This machine only, without Internet: for the tests.
    Local,
}

impl Network {
    /// No address lookup service on purpose: nothing about this PC is published.
    fn endpoint(self, key: SecretKey) -> anyhow::Result<Builder> {
        let builder = Endpoint::builder(presets::Minimal).secret_key(key);
        Ok(match self {
            Self::Public => builder.relay_mode(RelayMode::Default),
            Self::Local => builder
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr("127.0.0.1:0")?,
        })
    }
}
