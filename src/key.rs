use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use iroh::{EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use ssh_key::private::Ed25519Keypair;
use ssh_key::public::Ed25519PublicKey;
use ssh_key::{LineEnding, PrivateKey, PublicKey};

const FILE: &str = "pc_key";
const KIND: &str = "ssh-ed25519";
/// An Ed25519 public key is always this long once encoded in base64.
const ENCODED_LEN: usize = 68;

/// The identity of this PC: one Ed25519 key, used by the tunnel and by SSH.
pub struct PcKey {
    private: PrivateKey,
    seed: [u8; 32],
    path: PathBuf,
}

impl PcKey {
    pub fn load_or_create(dir: &Path, name: &str) -> Result<Self> {
        let path = dir.join(FILE);
        if path.exists() {
            let private = PrivateKey::read_openssh_file(&path)
                .with_context(|| format!("{}", path.display()))?;
            let seed = private
                .key_data()
                .ed25519()
                .context("not an Ed25519 key")?
                .private
                .to_bytes();
            return Ok(Self {
                private,
                seed,
                path,
            });
        }
        Self::create(path, name)
    }

    /// Replaces the key: the PCs that allowed the former one will have to allow this one.
    pub fn renew(dir: &Path, name: &str) -> Result<Self> {
        Self::create(dir.join(FILE), name)
    }

    fn create(path: PathBuf, name: &str) -> Result<Self> {
        let seed = SecretKey::generate().to_bytes();
        let private = openssh_key(&seed, name)?;
        write_private(&path, private.to_openssh(LineEnding::LF)?.as_bytes())?;
        Ok(Self {
            private,
            seed,
            path,
        })
    }

    pub fn public_line(&self) -> String {
        self.private
            .public_key()
            .to_openssh()
            .expect("a valid key encodes")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn tunnel_key(&self) -> SecretKey {
        SecretKey::from_bytes(&self.seed)
    }
}

pub fn openssh_key(seed: &[u8; 32], comment: &str) -> Result<PrivateKey> {
    let comment: String = comment.split_whitespace().collect::<Vec<_>>().join("-");
    Ok(PrivateKey::new(
        Ed25519Keypair::from_seed(seed).into(),
        comment.as_str(),
    )?)
}

/// `ssh` refuses a key other users can read, so the file is never created wider than 0600.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("new");
    let _ = fs::remove_file(&partial);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&partial)?.write_all(bytes)?;
    fs::rename(&partial, path)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("private key")]
    Private,
    #[error("not an Ed25519 key")]
    NotEd25519,
    #[error("malformed key")]
    Malformed,
}

/// A PC allowed to connect to this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowedPc {
    pub name: String,
    /// The public key, `ssh-ed25519 AAAA…` without its comment.
    pub key: String,
}

impl AllowedPc {
    /// Reads a pasted public key, even wrapped over several lines or quoted by a chat.
    pub fn parse(pasted: &str) -> Result<Self, KeyError> {
        if pasted.contains("PRIVATE KEY") {
            return Err(KeyError::Private);
        }
        let Some(start) = pasted.find(KIND) else {
            let other = ["ssh-", "ecdsa-", "sk-"];
            let pasted = pasted.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
            return Err(match other.iter().any(|kind| pasted.starts_with(kind)) {
                true => KeyError::NotEd25519,
                false => KeyError::Malformed,
            });
        };
        let mut encoded = String::with_capacity(ENCODED_LEN);
        let mut rest = pasted[start + KIND.len()..].chars();
        while encoded.len() < ENCODED_LEN {
            match rest.next() {
                Some(c) if c.is_whitespace() => {}
                Some(c) if c.is_ascii() => encoded.push(c),
                _ => return Err(KeyError::Malformed),
            }
        }
        let name = rest
            .as_str()
            .trim_matches(|c: char| c.is_whitespace() || "\"'`".contains(c))
            .to_owned();
        let pc = Self {
            name,
            key: format!("{KIND} {encoded}"),
        };
        pc.public_key().ok_or(KeyError::Malformed)?;
        Ok(pc)
    }

    /// The line `ssh` compares with the identity of the shared PC.
    pub fn host_key(id: EndpointId) -> String {
        PublicKey::from(Ed25519PublicKey(*id.as_bytes()))
            .to_openssh()
            .expect("a valid key encodes")
    }

    pub fn id(&self) -> Option<EndpointId> {
        let key = self.public_key()?;
        EndpointId::from_bytes(&key.key_data().ed25519()?.0).ok()
    }

    fn public_key(&self) -> Option<PublicKey> {
        PublicKey::from_openssh(&self.key).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> (tempfile::TempDir, PcKey) {
        let dir = tempfile::tempdir().unwrap();
        let key = PcKey::load_or_create(dir.path(), "alex laptop").unwrap();
        (dir, key)
    }

    #[test]
    fn the_key_is_kept_and_can_be_renewed() {
        let (dir, key) = key();
        let again = PcKey::load_or_create(dir.path(), "other").unwrap();
        assert_eq!(key.public_line(), again.public_line());
        assert!(key.public_line().ends_with(" alex-laptop"));
        let renewed = PcKey::renew(dir.path(), "alex").unwrap();
        assert_ne!(key.public_line(), renewed.public_line());
        let again = PcKey::load_or_create(dir.path(), "alex").unwrap();
        assert_eq!(renewed.public_line(), again.public_line());
    }

    #[test]
    fn openssh_reads_the_key_file() {
        let (_dir, key) = key();
        let out = std::process::Command::new("ssh-keygen")
            .args(["-y", "-P", "", "-f"])
            .arg(key.path())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            key.public_line()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(key.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn the_tunnel_identity_is_the_same_key() {
        let (_dir, key) = key();
        let allowed = AllowedPc::parse(&key.public_line()).unwrap();
        assert_eq!(allowed.id(), Some(key.tunnel_key().public()));
    }

    #[test]
    fn a_pasted_key_survives_what_chats_do_to_it() {
        let (_dir, key) = key();
        let line = key.public_line();
        let expected = AllowedPc::parse(&line).unwrap();
        assert_eq!(expected.name, "alex-laptop");
        let (start, end) = line.split_at(40);
        for pasted in [
            format!("  {line}\r\n"),
            format!("\"{line}\""),
            format!("`{line}`"),
            format!("Here is my key:\n{line}"),
            format!("{start}\n{end}"),
        ] {
            assert_eq!(AllowedPc::parse(&pasted), Ok(expected.clone()), "{pasted}");
        }
        let bare = line.rsplit_once(' ').unwrap().0;
        assert_eq!(AllowedPc::parse(bare).unwrap().name, "");
    }

    #[test]
    fn other_pastes_are_refused_with_their_reason() {
        let (_dir, key) = key();
        let private = fs::read_to_string(key.path()).unwrap();
        let parse = |s: &str| AllowedPc::parse(s).unwrap_err();
        assert_eq!(parse(&private), KeyError::Private);
        assert_eq!(parse("ssh-rsa AAAAB3NzaC1yc2E alex"), KeyError::NotEd25519);
        assert_eq!(parse("hello"), KeyError::Malformed);
        assert_eq!(parse(""), KeyError::Malformed);
        assert_eq!(parse(&key.public_line()[..50]), KeyError::Malformed);
        let broken = key.public_line().replace("AAAAC3", "AAAAC4");
        assert_eq!(parse(&broken), KeyError::Malformed);
    }
}
