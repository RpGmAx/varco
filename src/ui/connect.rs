use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, Margin, Ui, vec2};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use varco::code::Code;
use varco::engine::Network;
use varco::engine::connect::{self, ConnectEvent, ConnectOptions};
use varco::engine::info::{self, PcInfo};
use varco::key::{AllowedPc, PcKey};
use varco::prompt::prompt;
use varco::ssh_files::{Entry, SshFiles};
use varco::text::{self, T};

use super::Ask;
use super::widgets::{self, Look};

pub enum State {
    Connecting,
    Live {
        info: PcInfo,
        ssh: String,
        retrying: bool,
    },
    Failed(connect::EndReason, bool),
}

pub struct Link {
    id: u64,
    pub code: Code,
    pub state: State,
    stop: Option<oneshot::Sender<()>>,
    entry: Option<Entry>,
}

pub struct Connect {
    dir: Option<PathBuf>,
    files: Option<SshFiles>,
    cleaning: Option<std::thread::JoinHandle<()>>,
    has_ssh: bool,
    pub key: Option<Result<PcKey, String>>,
    pub code: String,
    problem: Option<T>,
    failure: Option<String>,
    pub links: Vec<Link>,
    next: u64,
    sender: Sender<(u64, ConnectEvent)>,
    events: Receiver<(u64, ConnectEvent)>,
}

fn ssh_is_there() -> bool {
    let name = if cfg!(windows) { "ssh.exe" } else { "ssh" };
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
}

impl Connect {
    pub fn new(dir: Option<PathBuf>, home: Option<PathBuf>) -> Self {
        let (sender, events) = channel();
        let files = home.map(|home| SshFiles::new(&home));
        let cleaning = files.as_ref().map(SshFiles::clean_in_background);
        Self {
            dir,
            files,
            cleaning,
            has_ssh: ssh_is_there(),
            key: None,
            code: String::new(),
            problem: None,
            failure: None,
            links: Vec::new(),
            next: 0,
            sender,
            events,
        }
    }

    pub fn open_count(&self) -> usize {
        let live = |link: &&Link| matches!(link.state, State::Live { .. });
        self.links.iter().filter(live).count()
    }

    pub fn is_busy(&self) -> bool {
        let idle = |link: &Link| matches!(link.state, State::Failed(..));
        !self.links.iter().all(idle)
    }

    pub fn enter(&mut self) {
        if !matches!(self.key, Some(Ok(_))) {
            self.read_key(PcKey::load_or_create);
        }
    }

    pub fn renew_key(&mut self) {
        self.read_key(PcKey::renew);
    }

    fn read_key(&mut self, read: fn(&std::path::Path, &str) -> anyhow::Result<PcKey>) {
        let key = match &self.dir {
            Some(dir) => read(dir, &info::pc_name()).map_err(|e| format!("{e:#}")),
            None => Err("no config folder".into()),
        };
        self.key = Some(key);
    }

    fn ask_connect(&mut self, runtime: &Runtime, ctx: &egui::Context) -> Option<Ask> {
        self.problem = None;
        self.failure = None;
        let Ok(code) = self.code.trim().parse::<Code>() else {
            let is_key = AllowedPc::parse(&self.code).is_ok();
            self.problem = Some(if is_key { T::ThatIsAKey } else { T::BadCode });
            return None;
        };
        self.links
            .retain(|link| !matches!(link.state, State::Failed(..)));
        if self.links.iter().any(|link| link.code.id() == code.id()) {
            self.code.clear();
            return None;
        }
        if self.files.as_ref().is_some_and(|f| !f.is_included()) {
            return Some(Ask::Include);
        }
        self.connect(code, runtime, ctx);
        None
    }

    pub fn include_and_connect(&mut self, runtime: &Runtime, ctx: &egui::Context) {
        if let Some(Err(e)) = self.files.as_ref().map(SshFiles::include) {
            self.failure = Some(format!("{e:#}"));
            return;
        }
        if let Ok(code) = self.code.trim().parse() {
            self.connect(code, runtime, ctx);
        }
    }

    fn connect(&mut self, code: Code, runtime: &Runtime, ctx: &egui::Context) {
        let Some(Ok(key)) = &self.key else { return };
        self.next += 1;
        let (id, sender, ctx) = (self.next, self.sender.clone(), ctx.clone());
        let options = ConnectOptions {
            code: code.clone(),
            key: key.tunnel_key(),
            network: Network::Public,
        };
        let stop = connect::start(runtime.handle(), options, move |event| {
            let _ = sender.send((id, event));
            ctx.request_repaint();
        });
        self.links.push(Link {
            id,
            code,
            state: State::Connecting,
            stop: Some(stop),
            entry: None,
        });
    }

    pub fn drain(&mut self) {
        while let Ok((id, event)) = self.events.try_recv() {
            let Some(index) = self.links.iter().position(|link| link.id == id) else {
                continue;
            };
            match event {
                ConnectEvent::Connected { info, port } => self.connected(index, info, port),
                ConnectEvent::Retrying | ConnectEvent::Reconnected => {
                    if let State::Live { retrying, .. } = &mut self.links[index].state {
                        *retrying = event == ConnectEvent::Retrying;
                    }
                }
                ConnectEvent::Ended(connect::EndReason::ByUser) => {
                    // One that failed here stays, for its message to be read.
                    if !matches!(self.links[index].state, State::Failed(..)) {
                        self.links.remove(index);
                    }
                }
                ConnectEvent::Ended(reason) => {
                    let link = &mut self.links[index];
                    let was_live = matches!(link.state, State::Live { .. });
                    link.entry = None;
                    link.state = State::Failed(reason, was_live);
                }
            }
        }
    }

    fn connected(&mut self, index: usize, info: PcInfo, port: u16) {
        let link = &mut self.links[index];
        let (Some(files), Some(Ok(key))) = (&self.files, &self.key) else {
            return;
        };
        // It could read a file of this entry still half written, and take it for a leftover.
        if let Some(cleaning) = self.cleaning.take() {
            let _ = cleaning.join();
        }
        let host_key = AllowedPc::host_key(link.code.id());
        match files.register(&info.name, port, &host_key, key.path()) {
            Ok(entry) => {
                let typed = self.code.trim().parse::<Code>();
                if typed.is_ok_and(|code| code.id() == link.code.id()) {
                    self.code.clear();
                }
                link.state = State::Live {
                    info,
                    ssh: entry.name.clone(),
                    retrying: false,
                };
                link.entry = Some(entry);
            }
            Err(e) => {
                link.stop = None;
                link.state = State::Failed(connect::EndReason::Failed(format!("{e:#}")), false);
            }
        }
    }

    /// Waits for the good-byes to leave: without them the shared PCs would show this one, and
    /// keep its commands running, for another half minute.
    pub fn close(&mut self) {
        let mut open: Vec<_> = self
            .links
            .iter_mut()
            .filter(|link| !matches!(link.state, State::Failed(..)))
            .filter_map(|link| link.stop.take().map(|_| link.id))
            .collect();
        let end = Instant::now() + Duration::from_secs(4);
        while !open.is_empty() {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok((id, ConnectEvent::Ended(_))) => open.retain(|other| *other != id),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        self.links.clear();
    }

    #[cfg(debug_assertions)]
    pub fn demo(&mut self, state: State) {
        let id = iroh::SecretKey::generate().public();
        self.links.push(Link {
            id: 0,
            code: Code::new(iroh::EndpointAddr::new(id)),
            state,
            stop: None,
            entry: None,
        });
    }

    pub fn show(&mut self, ui: &mut Ui, look: Look, runtime: &Runtime) -> Option<Ask> {
        if !self.has_ssh {
            widgets::card(ui, look, look.p.red, |ui| {
                widgets::problem(ui, look, look.t(T::NoSsh));
            });
        }
        self.key_lane(ui, look);
        let asked = self.code_lane(ui, look, runtime);
        let mut remove = None;
        for link in &mut self.links {
            if link_lane(ui, look, link) {
                remove = Some(link.id);
            }
        }
        // Dropping a link ends its connection and removes its name.
        self.links.retain(|link| Some(link.id) != remove);
        asked
    }

    fn key_lane(&self, ui: &mut Ui, look: Look) {
        let edge = match self.key {
            Some(Err(_)) => look.p.red,
            _ => look.p.hairline,
        };
        widgets::card(ui, look, edge, |ui| match &self.key {
            Some(Ok(key)) => {
                let line = key.public_line();
                let buttons = |ui: &mut Ui| {
                    widgets::copy_button(ui, look, T::CopyMyKey, None, || line.clone());
                };
                widgets::split(ui, buttons, |ui| {
                    widgets::caption(ui, look, look.t(T::MyKey));
                    widgets::mono(ui, &line, look.p.muted);
                    widgets::caption(ui, look, look.t(T::MyKeyHint));
                });
            }
            Some(Err(e)) => {
                widgets::caption(ui, look, look.t(T::MyKey));
                widgets::problem(ui, look, e);
            }
            None => {}
        });
    }

    fn code_lane(&mut self, ui: &mut Ui, look: Look, runtime: &Runtime) -> Option<Ask> {
        let p = look.p;
        let ready = !self.code.trim().is_empty() && matches!(self.key, Some(Ok(_)));
        let mut go = false;
        widgets::card(ui, look, p.hairline, |ui| {
            let size = vec2(ui.available_width(), 32.0);
            let row = Layout::right_to_left(Align::Center);
            ui.allocate_ui_with_layout(size, row, |ui| {
                let button = widgets::filled(look.t(T::ConnectButton), p.cyan, p.on_cyan);
                go = ui.add_enabled(ready, button).clicked();
                let field = egui::TextEdit::singleline(&mut self.code)
                    .hint_text(look.t(T::PasteCode))
                    .font(egui::TextStyle::Monospace)
                    .margin(Margin::symmetric(10, 7))
                    .desired_width(f32::INFINITY);
                let field = ui.add(field);
                if field.changed() {
                    self.problem = None;
                    self.failure = None;
                }
                go |= ready && field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            });
            let problem = self.problem.map(|problem| look.t(problem));
            if let Some(problem) = problem.or(self.failure.as_deref()) {
                ui.add_space(6.0);
                widgets::problem(ui, look, problem);
            }
        });
        if go {
            return self.ask_connect(runtime, ui.ctx());
        }
        None
    }
}

/// Returns whether the person is done with this link.
fn link_lane(ui: &mut Ui, look: Look, link: &Link) -> bool {
    let p = look.p;
    let mut done = false;
    match &link.state {
        State::Connecting => widgets::card(ui, look, p.hairline, |ui| {
            let buttons = |ui: &mut Ui| {
                done = ui.add(widgets::plain(look.t(T::Cancel))).clicked();
                ui.add(egui::Spinner::new().size(18.0));
            };
            widgets::split(ui, buttons, |ui| {
                ui.label(look.t(T::Connecting));
            });
        }),
        State::Failed(reason, was_live) => widgets::card(ui, look, p.red, |ui| {
            let buttons = |ui: &mut Ui| {
                done = ui.add(widgets::plain(look.t(T::Dismiss))).clicked();
            };
            let text = text::end_reason(reason, *was_live, look.language).unwrap_or_default();
            widgets::split(ui, buttons, |ui| {
                ui.add(egui::Label::new(text).wrap());
            });
        }),
        State::Live {
            info,
            ssh,
            retrying,
        } => {
            let edge = if *retrying { p.amber } else { p.sage };
            widgets::card(ui, look, edge, |ui| {
                let buttons = |ui: &mut Ui| {
                    let labels = [T::CopyPrompt, T::Disconnect].map(|text| look.t(text));
                    let size = vec2(widgets::buttons_width(ui, &labels), 70.0);
                    let column = Layout::top_down_justified(Align::Center);
                    ui.allocate_ui_with_layout(size, column, |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        widgets::copy_button(ui, look, T::CopyPrompt, None, || {
                            prompt(look.language, ssh, info)
                        });
                        done = ui.add(widgets::plain(look.t(T::Disconnect))).clicked();
                    });
                };
                widgets::split(ui, buttons, |ui| {
                    let state = if *retrying { T::Retrying } else { T::Connected };
                    widgets::caption(ui, look, look.t(state));
                    widgets::name(ui, look, &info.name);
                    let rights = look.t(match info.admin {
                        true => T::Administrator,
                        false => T::Standard,
                    });
                    let rights = rights.to_lowercase();
                    widgets::caption(ui, look, format!("{}, {rights}", info.system));
                    widgets::mono(ui, &format!("ssh {ssh}"), p.text);
                });
            });
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connecting(dir: &std::path::Path) -> (Connect, oneshot::Receiver<()>) {
        let mut connect = Connect::new(Some(dir.to_owned()), Some(dir.to_owned()));
        connect.enter();
        let (stop, stopped) = oneshot::channel();
        let id = iroh::SecretKey::generate().public();
        connect.links.push(Link {
            id: 1,
            code: Code::new(iroh::EndpointAddr::new(id)),
            state: State::Connecting,
            stop: Some(stop),
            entry: None,
        });
        (connect, stopped)
    }

    #[test]
    fn closing_waits_for_the_good_byes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut connect, stopped) = connecting(dir.path());
        let sender = connect.sender.clone();
        let engine = std::thread::spawn(move || {
            assert!(stopped.blocking_recv().is_err());
            std::thread::sleep(Duration::from_millis(300));
            let ended = ConnectEvent::Ended(connect::EndReason::ByUser);
            sender.send((1, ended)).unwrap();
        });
        let start = Instant::now();
        connect.close();
        assert!(engine.is_finished() || start.elapsed() >= Duration::from_millis(300));
        assert!(start.elapsed() < Duration::from_secs(2));
        engine.join().unwrap();
    }

    #[test]
    fn a_failure_stays_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".ssh"), "not a folder").unwrap();
        let (mut connect, _stopped) = connecting(dir.path());
        let info = PcInfo::current();
        connect.connected(0, info, 1);
        let ended = ConnectEvent::Ended(connect::EndReason::ByUser);
        connect.sender.send((1, ended)).unwrap();
        connect.drain();
        assert!(matches!(connect.links[0].state, State::Failed(..)));
    }
}
