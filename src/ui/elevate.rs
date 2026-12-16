//! « Run as administrator »: a second Varco as root on Linux, a new one on Windows.

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(target_os = "linux")]
mod linux {
    use std::process::Command;

    use varco::engine::helper;

    /// None when this PC has no graphical way to ask for the password.
    pub fn program() -> Option<Command> {
        let path = std::env::var_os("PATH")?;
        let pkexec = std::env::split_paths(&path)
            .map(|dir| dir.join("pkexec"))
            .find(|file| file.is_file())?;
        // Root cannot enter a folder mounted by the user, only run the AppImage itself.
        let varco = crate::appimage::path()
            .map(ToOwned::to_owned)
            .or_else(|| std::env::current_exe().ok())?;
        let mut program = Command::new(pkexec);
        program
            .arg("--disable-internal-agent")
            .arg(varco)
            .arg(helper::ARGUMENT);
        Some(program)
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, GetLastError};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    /// Starts this program again as administrator. Blocks while Windows asks; returns false
    /// if the person said no.
    pub fn restart(arguments: &str) -> Result<bool, String> {
        let program = std::env::current_exe().map_err(|e| e.to_string())?;
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let program = wide(&program.to_string_lossy());
        // SAFETY: every text is NUL-terminated and outlives the call; this thread is ours.
        let (result, error) = unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            let result = ShellExecuteW(
                std::ptr::null_mut(),
                wide("runas").as_ptr(),
                program.as_ptr(),
                wide(arguments).as_ptr(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
            (result as isize, GetLastError())
        };
        match result > 32 {
            true => Ok(true),
            false if error == ERROR_CANCELLED => Ok(false),
            false => Err(std::io::Error::from_raw_os_error(error as i32).to_string()),
        }
    }
}
