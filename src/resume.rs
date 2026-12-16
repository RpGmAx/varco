use std::path::PathBuf;

use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};

use crate::key::AllowedPc;

/// What a Varco restarted as administrator takes over from the one it replaces. The account
/// may be another one, hence the folders.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resume {
    pub config: Option<PathBuf>,
    pub home: Option<PathBuf>,
    /// Allowed for this time only: the others are in the config.
    pub once: Vec<AllowedPc>,
}

const ARGUMENT: &str = "--resume=";

impl Resume {
    /// Hexadecimal, so that no name needs quoting.
    pub fn to_argument(&self) -> String {
        let json = serde_json::to_vec(self).expect("paths and names encode");
        format!("{ARGUMENT}{}", HEXLOWER.encode(&json))
    }

    pub fn from_arguments(mut arguments: impl Iterator<Item = String>) -> Option<Self> {
        let encoded = arguments.find_map(|a| a.strip_prefix(ARGUMENT).map(str::to_owned))?;
        let json = HEXLOWER.decode(encoded.as_bytes()).ok()?;
        serde_json::from_slice(&json).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_survives_the_command_line() {
        let resume = Resume {
            config: Some(r"C:\Users\Zoé Martin\AppData\Roaming\varco".into()),
            home: None,
            once: vec![AllowedPc {
                name: "a \"quoted\" name %PATH%".into(),
                key: "ssh-ed25519 AAAA".into(),
            }],
        };
        let argument = resume.to_argument();
        assert!(!argument.contains([' ', '"', '%']));
        let arguments = ["varco.exe".to_owned(), argument].into_iter();
        assert_eq!(Resume::from_arguments(arguments), Some(resume));
    }

    #[test]
    fn anything_else_is_ignored() {
        for argument in ["", "--resume=", "--resume=zz", "--resume=7b"] {
            let arguments = [argument.to_owned()].into_iter();
            assert_eq!(Resume::from_arguments(arguments), None);
        }
    }
}
