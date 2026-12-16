#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
mod appimage;
mod theme;
mod ui;

#[cfg(unix)]
use varco::engine::guard;
use varco::engine::helper;

fn main() {
    #[cfg(target_os = "linux")]
    appimage::leave_environment();
    #[cfg(windows)]
    {
        only_system_libraries();
        // Without a console, a panic would close the window without a word.
        let default = std::panic::take_hook();
        let window = std::thread::current().id();
        std::panic::set_hook(Box::new(move |panic| {
            default(panic);
            if std::thread::current().id() == window && !opened_plainly() {
                report(&panic.to_string());
            }
        }));
    }
    #[cfg(unix)]
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some(guard::ARGUMENT) {
            return guard::serve(&args.next().unwrap_or_default());
        }
        if let Ok(program) = std::env::current_exe() {
            guard::enable(program);
        }
    }
    let helper = std::env::args().nth(1).as_deref() == Some(helper::ARGUMENT);
    let result = if helper { helper::serve() } else { ui::run() };
    if let Err(e) = result {
        #[cfg(windows)]
        if opened_plainly() {
            return;
        }
        report(&format!("{e:#}"));
        std::process::exit(1);
    }
}

/// A window that failed before its first picture gets a second chance with an ordinary frame.
/// Returns whether another Varco took over.
#[cfg(windows)]
fn opened_plainly() -> bool {
    if ui::is_plain() || ui::DRAWN.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let Ok(program) = std::env::current_exe() else {
        return false;
    };
    std::process::Command::new(program)
        .args(std::env::args_os().skip(1))
        .arg(ui::PLAIN)
        .spawn()
        .is_ok()
}

/// A file planted next to the .exe, in Downloads for instance, must not be loaded.
#[cfg(windows)]
fn only_system_libraries() {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
    };
    // SAFETY: takes a flag, and nothing has been loaded by name yet.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

#[cfg(not(windows))]
fn report(error: &str) {
    eprintln!("varco: {error}");
}

/// There is no console to print to.
#[cfg(windows)]
fn report(error: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    // SAFETY: both texts are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(error).as_ptr(),
            wide("Varco").as_ptr(),
            MB_ICONERROR,
        )
    };
}
