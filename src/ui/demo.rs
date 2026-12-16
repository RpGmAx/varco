//! Dev aids, absent from releases: `VARCO_DEMO=<state>` opens the window in a given state,
//! `VARCO_SNAPSHOT=out.pam` saves it and exits, `VARCO_THEME` and `VARCO_LANG` as named.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use varco::config::Language;
use varco::engine::info::PcInfo;
use varco::engine::share::{ShareEvent, StopReason};
use varco::key::{AllowedPc, PcKey};

use super::share::{Form, Phase};
use super::{App, Ask, Screen};

pub fn prepare(mut app: App, ctx: &egui::Context) -> App {
    if let Ok(theme) = std::env::var("VARCO_THEME") {
        ctx.set_theme(match theme.as_str() {
            "light" => egui::Theme::Light,
            _ => egui::Theme::Dark,
        });
    }
    let Ok(state) = std::env::var("VARCO_DEMO") else {
        return app;
    };
    let dir = std::env::temp_dir().join(format!("varco-demo-{}", std::process::id()));
    let key = PcKey::load_or_create(&dir, "alex-laptop").unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    app.store.dir = None;
    app.store.config = Default::default();
    let french = std::env::var("VARCO_LANG").as_deref() == Ok("fr");
    app.store.config.language = Some(match french {
        true => Language::French,
        false => Language::English,
    });
    let alex = AllowedPc::parse(&key.public_line()).unwrap();
    let code = "varcoaasslw2zr5g5srgk3g2ozjq7mmzxo2lq4ktrp5yqcvhf2wnd3e6ua";
    if state.starts_with("share") {
        app.screen = Screen::Share;
        if state != "share-empty" && state != "share-form" {
            app.store.config.allowed.push(alex.clone());
            app.share.phase = Phase::Ready(code.into());
        }
    }
    if state.starts_with("connect") {
        app.screen = Screen::Connect;
        app.connect.key = Some(Ok(key));
    }
    match state.as_str() {
        "share-form" => {
            app.share.form = Some(Form {
                key: alex.key.clone(),
                name: alex.name.clone(),
                named: true,
                once: false,
            });
        }
        "share-idle" => app.share.phase = Phase::Stopped(StopReason::Idle),
        "share-connected" | "share-stop" => {
            app.share.take(ShareEvent::Connected {
                connection: 1,
                pc: alex,
            });
            let commands = ["hostname; whoami", "Get-Volume", "Get-Item C:\\nowhere"];
            for (command, text) in commands.into_iter().enumerate() {
                let (command, text) = (command as u64, Some(text.into()));
                app.share.take(ShareEvent::Started {
                    command,
                    connection: 1,
                    text,
                });
                let exit = i32::from(command == 2);
                app.share.take(ShareEvent::Ended { command, exit });
            }
            app.share.show_log = true;
            if state == "share-stop" {
                app.ask = Some(Ask::StopSharing);
            }
        }
        "connect-live" => {
            let info = PcInfo {
                name: "OFFICE-SRV".into(),
                system: "Windows Server 2019 Standard".into(),
                shell: "Windows PowerShell 5.1".into(),
                admin: true,
                home: r"C:\Users\Alex".into(),
            };
            app.connect.demo(super::connect::State::Live {
                info,
                ssh: "office-srv".into(),
                retrying: false,
            });
        }
        "connect-refused" => {
            let reason = varco::engine::connect::EndReason::NotAllowed;
            app.connect
                .demo(super::connect::State::Failed(reason, false));
        }
        _ => {}
    }
    app
}

/// Once the height has settled and a question has faded in.
pub fn snapshot(ctx: &egui::Context) {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    static SENT: AtomicBool = AtomicBool::new(false);
    let Ok(path) = std::env::var("VARCO_SNAPSHOT") else {
        return;
    };
    let started = *STARTED.get_or_init(Instant::now);
    ctx.request_repaint_after(Duration::from_millis(50));
    if started.elapsed() < Duration::from_secs(1) || SENT.swap(true, Ordering::SeqCst) {
        return;
    }
    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
        egui::ScreenshotCallback::new(move |image| {
            let [w, h] = image.resolution();
            let mut bytes = format!(
                "P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
            )
            .into_bytes();
            for pixel in image.pixels() {
                bytes.extend_from_slice(&pixel.to_srgba_unmultiplied());
            }
            let _ = std::fs::write(&path, bytes);
            std::process::exit(0);
        }),
    ));
}
