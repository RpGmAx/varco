use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::key::AllowedPc;

const FILE: &str = "config.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[serde(rename = "en")]
    English,
    #[serde(rename = "fr")]
    French,
}

impl Language {
    /// `locale` as systems write it: `fr-FR`, `fr_CA.UTF-8`, `en-US`…
    fn of(locale: &str) -> Self {
        let language = locale.split(['-', '_', '.']).next().unwrap_or_default();
        match language.eq_ignore_ascii_case("fr") {
            true => Self::French,
            false => Self::English,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// None follows the PC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    pub allowed: Vec<AllowedPc>,
}

pub fn dir() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("varco"))
}

impl Config {
    pub fn language(&self) -> Language {
        static OF_THIS_PC: LazyLock<Language> =
            LazyLock::new(|| Language::of(&sys_locale::get_locale().unwrap_or_default()));
        self.language.unwrap_or(*OF_THIS_PC)
    }

    /// A damaged file is set aside rather than overwritten by the next save. One that cannot be
    /// read at all is an error: taking it for empty would forget every allowed PC.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        Ok(serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            let _ = fs::rename(&path, dir.join(format!("{FILE}.bad")));
            Self::default()
        }))
    }

    /// Changes when another Varco window saves.
    pub fn stamp(dir: &Path) -> Option<SystemTime> {
        fs::metadata(dir.join(FILE)).ok()?.modified().ok()
    }

    /// Writes nothing as long as there is nothing to remember.
    pub fn save(&self, dir: &Path) -> Result<()> {
        let path = dir.join(FILE);
        if *self == Self::default() && !path.exists() {
            return Ok(());
        }
        fs::create_dir_all(dir)?;
        let partial = dir.join(format!("{FILE}.new"));
        fs::write(&partial, serde_json::to_vec_pretty(self)?)?;
        fs::rename(partial, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remembered() -> Config {
        Config {
            language: Some(Language::French),
            allowed: vec![AllowedPc {
                name: "alex-laptop".into(),
                key: "ssh-ed25519 AAAA".into(),
            }],
        }
    }

    #[test]
    fn french_on_a_french_pc_english_elsewhere() {
        for locale in ["fr-FR", "fr_CA.UTF-8", "fr", "FR"] {
            assert_eq!(Language::of(locale), Language::French, "{locale}");
        }
        for locale in ["en-US", "de_DE.UTF-8", "C", "", "fry-NL", "frr"] {
            assert_eq!(Language::of(locale), Language::English, "{locale}");
        }
        assert_eq!(remembered().language(), Language::French);
    }

    #[test]
    fn allowed_pcs_are_remembered_and_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("varco");
        remembered().save(&dir).unwrap();
        assert_eq!(Config::load(&dir).unwrap(), remembered());
        Config::default().save(&dir).unwrap();
        assert_eq!(Config::load(&dir).unwrap(), Config::default());
    }

    #[test]
    fn nothing_is_written_when_nothing_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("varco");
        assert_eq!(Config::load(&dir).unwrap(), Config::default());
        Config::default().save(&dir).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn a_damaged_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE), b"{\"allowed\": [").unwrap();
        assert_eq!(Config::load(dir.path()).unwrap(), Config::default());
        let kept = fs::read(dir.path().join("config.json.bad")).unwrap();
        assert_eq!(kept, b"{\"allowed\": [");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_taken_for_empty() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(FILE)).unwrap();
        assert!(Config::load(dir.path()).is_err());
    }
}
