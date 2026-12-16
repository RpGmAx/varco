use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// Removes what the AppImage adds to the environment, or every command run for the other PC
/// would inherit it; zsh even takes `ARGV0` for its own name.
pub fn leave_environment() {
    let Some(path) = std::env::var_os("APPIMAGE") else {
        return;
    };
    let _ = PATH.set(path.into());
    for name in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        // SAFETY: called first in main, before any other thread exists.
        unsafe { std::env::remove_var(name) };
    }
}

/// The file the person launched, when it is an AppImage.
pub fn path() -> Option<&'static Path> {
    PATH.get().map(PathBuf::as_path)
}
