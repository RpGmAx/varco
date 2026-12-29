use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Ui, vec2};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::UnboundedSender;
use varco::code::Code;
#[cfg(target_os = "linux")]
use varco::engine::helper;
use varco::engine::helper::{HelperEvent, ToHelper};
use varco::engine::share::{self, ShareCommand, ShareEvent, ShareOptions, StopReason};
use varco::engine::{Network, info};
use varco::key::AllowedPc;
use varco::text::{self, T};

use super::widgets::{self, Look, Way};
use super::{Ask, Store};

/// Enough to look back at, without growing for ever.
const LOG_LIMIT: usize = 500;

#[derive(Debug, PartialEq, Eq)]
pub enum Phase {
    /// Nobody is allowed yet.
    Waiting,
    Preparing,
    Offline,
    Blocked,
    Ready(String),
    Stopped(StopReason),
}

pub struct Visitor {
    pub connection: u64,
    pub name: String,
    pub since: Instant,
}

pub struct Run {
    pub command: u64,
    /// None for an interactive terminal.
    pub text: Option<String>,
    pub at: String,
    pub exit: Option<i32>,
}

#[derive(Default)]
pub struct Form {
    pub key: String,
    pub name: String,
    pub named: bool,
    pub once: bool,
}

/// Who does the sharing: this process, or its root helper.
enum Engine {
    Here(UnboundedSender<ShareCommand>),
    Helper(UnboundedSender<ToHelper>),
}

impl Engine {
    fn send(&self, command: ShareCommand) {
        // Fails only once the engine has stopped, which it says itself.
        let _ = match self {
            Self::Here(engine) => engine.send(command).is_ok(),
            Self::Helper(helper) => helper.send(ToHelper::Command(command)).is_ok(),
        };
    }
}

/// The administrator's password is being asked.
struct Elevation {
    helper: Option<UnboundedSender<ToHelper>>,
}

enum Message {
    Share(u64, ShareEvent),
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Helper(u64, HelperEvent),
    /// Whether another Varco took over.
    #[cfg(windows)]
    Restarted(Result<bool, String>),
}

pub struct Share {
    /// Events of a former session still on their way are told apart by its number.
    session: u64,
    engine: Option<Engine>,
    /// Whom the engine lets in.
    given: Vec<AllowedPc>,
    sender: Sender<Message>,
    events: Receiver<Message>,
    home: Option<PathBuf>,
    elevation: Option<Elevation>,
    elevation_error: Option<String>,
    /// The session number given to the helper, kept apart until it takes over.
    helper_session: u64,
    pub replaced: bool,
    pub phase: Phase,
    pub once: Vec<AllowedPc>,
    pub visitors: Vec<Visitor>,
    pub log: Vec<Run>,
    pub last: Option<String>,
    pub form: Option<Form>,
    pub show_log: bool,
    pub admin: bool,
}

fn clock(format: &str) -> String {
    chrono::Local::now().format(format).to_string()
}

impl Share {
    pub fn new(home: Option<PathBuf>, once: Vec<AllowedPc>) -> Self {
        let (sender, events) = channel();
        Self {
            session: 0,
            engine: None,
            given: Vec::new(),
            sender,
            events,
            home,
            elevation: None,
            elevation_error: None,
            helper_session: 0,
            replaced: false,
            phase: Phase::Waiting,
            once,
            visitors: Vec::new(),
            log: Vec::new(),
            last: None,
            form: None,
            show_log: false,
            admin: info::is_admin(),
        }
    }

    pub fn is_connected(&self) -> bool {
        !self.visitors.is_empty()
    }

    pub fn is_sharing(&self) -> bool {
        self.engine.is_some()
    }

    /// The list on screen and the PCs let in must never differ, whoever changed the list.
    fn sync(&mut self, store: &Store) {
        let Some(engine) = &self.engine else { return };
        let wanted = self.allowed(store);
        for pc in &self.given {
            if wanted.iter().all(|other| other.key != pc.key) {
                engine.send(ShareCommand::Revoke(pc.key.clone()));
            }
        }
        for pc in &wanted {
            if !self.given.contains(pc) {
                engine.send(ShareCommand::Allow(pc.clone()));
            }
        }
        self.given = wanted;
        if self.given.is_empty() {
            self.stop();
            self.phase = Phase::Waiting;
        }
    }

    pub fn enter(&mut self, runtime: &Runtime, ctx: &egui::Context, store: &Store) {
        let allowed = self.allowed(store);
        if self.engine.is_some() || allowed.is_empty() {
            return;
        }
        self.session += 1;
        let (session, sender, ctx) = (self.session, self.sender.clone(), ctx.clone());
        let options = self.options(store);
        let commands = share::start(runtime.handle(), options, move |event| {
            let _ = sender.send(Message::Share(session, event));
            ctx.request_repaint();
        });
        self.engine = Some(Engine::Here(commands));
        self.given = allowed;
        self.phase = Phase::Preparing;
    }

    fn options(&self, store: &Store) -> ShareOptions {
        ShareOptions {
            allowed: self.allowed(store),
            network: Network::Public,
            idle: share::IDLE_LIMIT,
            home: self.home.as_ref().map(|home| home.display().to_string()),
        }
    }

    /// Sharing goes on as it is until the password is accepted.
    #[cfg(target_os = "linux")]
    pub fn elevate(&mut self, ctx: &egui::Context, _store: &Store) {
        self.elevation_error = None;
        let Some(program) = super::elevate::program() else {
            self.elevation_error = Some(String::new());
            return;
        };
        self.helper_session += 1;
        let (session, sender, ctx) = (self.helper_session, self.sender.clone(), ctx.clone());
        let helper = helper::start(program, move |event| {
            let _ = sender.send(Message::Helper(session, event));
            ctx.request_repaint();
        });
        self.elevation = Some(Elevation {
            helper: Some(helper),
        });
    }

    #[cfg(windows)]
    pub fn elevate(&mut self, ctx: &egui::Context, store: &Store) {
        self.elevation_error = None;
        let resume = varco::resume::Resume {
            config: store.dir.clone(),
            home: self.home.clone(),
            once: self.once.clone(),
        };
        let (sender, ctx) = (self.sender.clone(), ctx.clone());
        std::thread::spawn(move || {
            let restarted = super::elevate::restart(&resume.to_argument());
            let _ = sender.send(Message::Restarted(restarted));
            ctx.request_repaint();
        });
        self.elevation = Some(Elevation { helper: None });
    }

    #[cfg(target_os = "macos")]
    pub fn elevate(&mut self, _ctx: &egui::Context, _store: &Store) {}

    fn take_helper(&mut self, event: HelperEvent, store: &Store) {
        match event {
            HelperEvent::Ready => {
                let helper = self.elevation.take().and_then(|e| e.helper);
                // Nobody allowed any more: dropping the helper ends it.
                let Some(helper) = helper.filter(|_| !self.allowed(store).is_empty()) else {
                    return;
                };
                self.halt();
                self.given = self.allowed(store);
                let _ = helper.send(ToHelper::Start(self.options(store)));
                self.engine = Some(Engine::Helper(helper));
                self.phase = Phase::Preparing;
                self.admin = true;
            }
            HelperEvent::Declined => self.elevation = None,
            HelperEvent::Failed(e) => {
                self.elevation = None;
                self.elevation_error = Some(e);
            }
            HelperEvent::Share(event) => {
                if matches!(self.engine, Some(Engine::Helper(_))) {
                    self.take(event);
                }
            }
        }
    }

    fn allowed(&self, store: &Store) -> Vec<AllowedPc> {
        let remembered = &store.config.allowed;
        let once = self
            .once
            .iter()
            .filter(|pc| remembered.iter().all(|other| other.key != pc.key));
        remembered.iter().chain(once).cloned().collect()
    }

    pub fn stop(&mut self) {
        self.halt();
        self.forget_elevation();
    }

    fn halt(&mut self) {
        if let Some(engine) = self.engine.take() {
            engine.send(ShareCommand::Stop);
        }
        self.end(StopReason::Asked);
    }

    /// A password typed after the end must not start sharing again.
    fn forget_elevation(&mut self) {
        self.elevation = None;
        self.helper_session += 1;
    }

    fn end(&mut self, reason: StopReason) {
        self.session += 1;
        self.engine = None;
        self.admin = info::is_admin();
        self.visitors.clear();
        self.last = None;
        self.phase = Phase::Stopped(reason);
    }

    /// Back to the first screen: what was for this time only is over.
    pub fn leave(&mut self) {
        self.stop();
        self.once.clear();
        self.log.clear();
        self.form = None;
        self.elevation_error = None;
        self.phase = Phase::Waiting;
    }

    /// Stops and waits: the children of the running commands must not outlive the window.
    pub fn close(&mut self) {
        let Some(engine) = self.engine.take() else {
            return;
        };
        engine.send(ShareCommand::Stop);
        let end = Instant::now() + Duration::from_secs(5);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.events.recv_timeout(left) {
                Ok(Message::Share(session, ShareEvent::Stopped(_))) if session == self.session => {
                    return;
                }
                Ok(Message::Helper(session, HelperEvent::Share(ShareEvent::Stopped(_))))
                    if session == self.helper_session =>
                {
                    return;
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    }

    pub fn revoke(&mut self, pc: &AllowedPc, store: &mut Store) {
        self.once.retain(|other| other.key != pc.key);
        store.change(|config| config.allowed.retain(|other| other.key != pc.key));
        self.sync(store);
    }

    pub fn drain(&mut self, store: &Store) {
        while let Ok(message) = self.events.try_recv() {
            match message {
                Message::Share(session, event) if session == self.session => self.take(event),
                Message::Helper(session, event) if session == self.helper_session => {
                    self.take_helper(event, store);
                }
                #[cfg(windows)]
                Message::Restarted(restarted) => {
                    self.elevation = None;
                    match restarted {
                        Ok(replaced) => self.replaced = replaced,
                        Err(e) => self.elevation_error = Some(e),
                    }
                }
                _ => {}
            }
        }
        self.sync(store);
    }

    pub fn take(&mut self, event: ShareEvent) {
        match event {
            ShareEvent::Ready { code } => self.phase = Phase::Ready(code),
            ShareEvent::Offline => self.phase = Phase::Offline,
            ShareEvent::Blocked => self.phase = Phase::Blocked,
            ShareEvent::Connected { connection, pc } => self.visitors.push(Visitor {
                connection,
                name: pc.name,
                since: Instant::now(),
            }),
            ShareEvent::Disconnected { connection } => {
                self.visitors.retain(|v| v.connection != connection);
            }
            ShareEvent::Started { command, text, .. } => {
                if self.log.len() == LOG_LIMIT {
                    self.log.remove(0);
                }
                self.log.push(Run {
                    command,
                    text,
                    at: clock("%H:%M"),
                    exit: None,
                });
            }
            ShareEvent::Ended { command, exit } => {
                if let Some(run) = self.log.iter_mut().rfind(|run| run.command == command) {
                    run.exit = Some(exit);
                }
            }
            ShareEvent::Activity => {}
            ShareEvent::Stopped(reason) => {
                self.end(reason);
                self.forget_elevation();
            }
        }
        if self.is_connected() {
            self.last = Some(clock("%H:%M:%S"));
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        look: Look,
        runtime: &Runtime,
        store: &mut Store,
    ) -> Option<Ask> {
        let mut asked = None;
        self.connected(ui, look, &mut asked);
        self.history(ui, look);
        self.allowed_lane(ui, look, runtime, store, &mut asked);
        self.code_lane(ui, look, runtime, store);
        if self.rights_lane(ui, look) {
            match self.is_connected() {
                true => asked = Some(Ask::Elevate),
                false => self.elevate(ui.ctx(), store),
            }
        }
        asked
    }

    /// Returns whether administrator rights are asked for.
    fn rights_lane(&self, ui: &mut Ui, look: Look) -> bool {
        let mut asked = false;
        let offered = !self.admin && !cfg!(target_os = "macos");
        // On Linux the helper shares at once, so someone must be allowed first.
        let ready = matches!(self.phase, Phase::Ready(_))
            || matches!(self.phase, Phase::Waiting if cfg!(windows));
        widgets::card(ui, look, look.p.hairline, |ui| {
            let buttons = |ui: &mut Ui| {
                if self.elevation.is_some() {
                    ui.add(egui::Spinner::new().size(18.0));
                } else if offered && ready {
                    asked = ui
                        .add(widgets::plain(look.t(T::RunAsAdministrator)))
                        .clicked();
                }
            };
            widgets::split(ui, buttons, |ui| {
                widgets::caption(ui, look, look.t(T::Rights));
                ui.label(look.t(match self.admin {
                    true => T::Administrator,
                    false => T::Standard,
                }));
                match self.elevation_error.as_deref() {
                    Some("") => widgets::problem(ui, look, look.t(T::NoPassword)),
                    Some(e) => widgets::problem(ui, look, e),
                    None => {}
                }
            });
        });
        asked
    }

    fn connected(&self, ui: &mut Ui, look: Look, asked: &mut Option<Ask>) {
        let alone = self.visitors.len() == 1;
        for (index, visitor) in self.visitors.iter().enumerate() {
            widgets::card(ui, look, look.p.sage, |ui| {
                let buttons = |ui: &mut Ui| {
                    let stop = RichText::new(look.t(T::StopSharing)).color(look.p.red);
                    let stop = egui::Button::new(stop).min_size(vec2(88.0, 32.0));
                    if index == 0 && ui.add(stop).clicked() {
                        *asked = Some(Ask::StopSharing);
                    }
                };
                widgets::split(ui, buttons, |ui| {
                    widgets::caption(ui, look, look.t(T::Connected));
                    widgets::name(ui, look, &visitor.name);
                    let minutes = visitor.since.elapsed().as_secs() / 60;
                    let last = self.last.as_deref().filter(|_| alone);
                    let since = text::connected_since(minutes, last, look.language);
                    widgets::caption(ui, look, since);
                });
            });
        }
    }

    fn history(&mut self, ui: &mut Ui, look: Look) {
        if self.log.is_empty() {
            return;
        }
        widgets::card(ui, look, look.p.hairline, |ui| {
            ui.horizontal(|ui| {
                let count = text::commands_run(self.log.len(), look.language);
                let way = if self.show_log { Way::Up } else { Way::Down };
                let label = egui::Label::new(RichText::new(&count).small().color(look.p.muted))
                    .selectable(false)
                    .sense(egui::Sense::click());
                let paint = |ui: &Ui, rect, color| widgets::chevron(ui, rect, color, way);
                let toggled = ui.add(label).clicked()
                    | widgets::icon_button(ui, look, &count, look.p.text, paint).clicked();
                if toggled {
                    self.show_log = !self.show_log;
                }
                if self.show_log {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let log = &self.log;
                        widgets::copy_button(ui, look, T::Copy, None, || as_text(log, look));
                    });
                }
            });
            if !self.show_log {
                return;
            }
            ui.add_space(6.0);
            boxed(ui, look, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("log")
                    .max_height(200.0)
                    .show(ui, |ui| {
                        for (index, run) in self.log.iter().rev().enumerate() {
                            row(ui, look, index == 0, |ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    widgets::caption(ui, look, &run.at);
                                    if let Some(exit) = run.exit.filter(|exit| *exit != 0) {
                                        widgets::problem(ui, look, &format!("({exit})"));
                                    }
                                    if run.exit.is_none() {
                                        ui.add(egui::Spinner::new().size(12.0));
                                    }
                                    let left = Layout::left_to_right(Align::Center);
                                    ui.with_layout(left, |ui| {
                                        let text = one_line(run, look);
                                        widgets::mono(ui, &text, look.p.text);
                                    });
                                });
                            });
                        }
                    });
            });
        });
    }

    fn allowed_lane(
        &mut self,
        ui: &mut Ui,
        look: Look,
        runtime: &Runtime,
        store: &mut Store,
        asked: &mut Option<Ask>,
    ) {
        let allowed = self.allowed(store);
        let mut added = None;
        widgets::card(ui, look, look.p.hairline, |ui| {
            widgets::caption(ui, look, look.t(T::AllowedPcs));
            ui.add_space(6.0);
            boxed(ui, look, |ui| {
                for (index, pc) in allowed.iter().enumerate() {
                    let remembered = store.config.allowed.iter().any(|o| o.key == pc.key);
                    row(ui, look, index == 0, |ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let revoke = look.t(T::Revoke);
                            let cross =
                                widgets::icon_button(ui, look, revoke, look.p.red, widgets::cross);
                            if cross.clicked() {
                                *asked = Some(Ask::Revoke(pc.clone()));
                            }
                            widgets::caption(
                                ui,
                                look,
                                look.t(match remembered {
                                    true => T::Remembered,
                                    false => T::ThisTime,
                                }),
                            );
                            let left = Layout::left_to_right(Align::Center);
                            ui.with_layout(left, |ui| {
                                ui.add(egui::Label::new(&pc.name).truncate());
                            });
                        });
                    });
                }
                row(ui, look, allowed.is_empty(), |ui| match &mut self.form {
                    Some(form) => match form_row(ui, look, form) {
                        Some(Filled::Cancel) => self.form = None,
                        Some(Filled::Allow(pc)) => added = Some((pc, form.once)),
                        None => {}
                    },
                    None => {
                        let text = format!("+ {}", look.t(T::AllowPc));
                        if ui.link(RichText::new(text).color(look.p.link)).clicked() {
                            self.form = Some(Form::default());
                        }
                    }
                });
            });
        });
        if let Some((pc, once)) = added {
            self.form = None;
            self.allow(pc, once, store);
            self.enter(runtime, ui.ctx(), store);
        }
    }

    fn allow(&mut self, pc: AllowedPc, once: bool, store: &mut Store) {
        self.once.retain(|other| other.key != pc.key);
        if once {
            self.once.push(pc);
        } else {
            store.change(|config| {
                config.allowed.retain(|other| other.key != pc.key);
                config.allowed.push(pc);
            });
        }
        self.sync(store);
    }

    fn code_lane(&mut self, ui: &mut Ui, look: Look, runtime: &Runtime, store: &Store) {
        let p = look.p;
        let mut again = false;
        let edge = match &self.phase {
            Phase::Stopped(StopReason::Failed(_)) => p.red,
            _ => p.hairline,
        };
        widgets::card(ui, look, edge, |ui| {
            let buttons = |ui: &mut Ui| match &self.phase {
                Phase::Ready(code) => {
                    let fill = Some((p.amber, p.on_amber));
                    widgets::copy_button(ui, look, T::Copy, fill, || code.clone());
                }
                Phase::Preparing | Phase::Offline | Phase::Blocked => {
                    ui.add(egui::Spinner::new().size(18.0));
                }
                Phase::Stopped(_) => {
                    let button = widgets::filled(look.t(T::ShareAgain), p.amber, p.on_amber);
                    again = ui.add(button).clicked();
                }
                Phase::Waiting => {}
            };
            widgets::split(ui, buttons, |ui| {
                widgets::caption(ui, look, look.t(T::Code));
                match &self.phase {
                    Phase::Waiting => {
                        ui.add(egui::Label::new(look.t(T::NoAllowed)).wrap());
                    }
                    Phase::Preparing => {
                        ui.label(look.t(T::CodePreparing));
                    }
                    Phase::Offline => {
                        ui.add(egui::Label::new(look.t(T::Offline)).wrap());
                    }
                    Phase::Blocked => {
                        ui.add(egui::Label::new(look.t(T::Blocked)).wrap());
                    }
                    Phase::Ready(code) => {
                        widgets::mono(ui, code, p.muted);
                    }
                    Phase::Stopped(reason) => {
                        let text = text::stop_reason(reason, look.language);
                        ui.add(egui::Label::new(text).wrap());
                    }
                }
            });
        });
        if again {
            self.enter(runtime, ui.ctx(), store);
        }
    }
}

enum Filled {
    Cancel,
    Allow(AllowedPc),
}

/// The pasted key, or what to say about it; None while the field is empty.
fn read_key(pasted: &str) -> Option<Result<AllowedPc, T>> {
    let pasted = pasted.trim();
    if pasted.is_empty() {
        return None;
    }
    if pasted.parse::<Code>().is_ok() {
        return Some(Err(T::ThatIsACode));
    }
    Some(AllowedPc::parse(pasted).map_err(|e| text::key_error(&e)))
}

fn form_row(ui: &mut Ui, look: Look, form: &mut Form) -> Option<Filled> {
    let mut result = None;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.add_space(2.0);
        widgets::caption(ui, look, look.t(T::PasteKeyHint));
        let field = egui::TextEdit::singleline(&mut form.key)
            .hint_text(look.t(T::PasteKey))
            .font(egui::TextStyle::Monospace)
            .margin(Margin::symmetric(10, 7))
            .desired_width(f32::INFINITY);
        let field = ui.add(field);
        if form.key.is_empty() && !form.named {
            field.request_focus();
        }
        let key = read_key(&form.key);
        match &key {
            Some(Err(problem)) => widgets::problem(ui, look, look.t(*problem)),
            Some(Ok(pc)) if field.changed() && !form.named => form.name = pc.name.clone(),
            _ => {}
        }
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let allow = widgets::filled(look.t(T::Allow), look.p.amber, look.p.on_amber);
                let pc = key.and_then(Result::ok);
                let clicked = ui.add_enabled(pc.is_some(), allow).clicked();
                let entered = ui.input(|i| i.key_pressed(egui::Key::Enter));
                if let Some(mut pc) = pc
                    && (clicked || entered)
                {
                    if !form.name.trim().is_empty() {
                        pc.name = form.name.trim().to_owned();
                    }
                    result = Some(Filled::Allow(pc));
                }
                if ui.add(widgets::plain(look.t(T::Cancel))).clicked() {
                    result = Some(Filled::Cancel);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.checkbox(&mut form.once, look.t(T::OnlyThisTime));
                    let name = egui::TextEdit::singleline(&mut form.name)
                        .hint_text(look.t(T::NamePlaceholder))
                        .char_limit(60)
                        .margin(Margin::symmetric(10, 6))
                        .desired_width(f32::INFINITY);
                    form.named |= ui.add(name).changed();
                });
            });
        });
        ui.add_space(2.0);
    });
    result
}

fn boxed(ui: &mut Ui, look: Look, body: impl FnOnce(&mut Ui)) {
    Frame::new()
        .stroke(Stroke::new(1.0, look.p.hairline))
        .corner_radius(CornerRadius::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            body(ui);
        });
}

fn row(ui: &mut Ui, look: Look, first: bool, body: impl FnOnce(&mut Ui)) {
    let shown = Frame::new()
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(24.0);
                body(ui);
            });
        });
    if !first {
        let rect = shown.response.rect;
        let x = ui.max_rect().x_range();
        ui.painter()
            .hline(x, rect.top(), Stroke::new(1.0, look.p.hairline));
    }
}

fn one_line(run: &Run, look: Look) -> String {
    let text = run.text.as_deref().unwrap_or(look.t(T::Terminal));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn as_text(log: &[Run], look: Look) -> String {
    log.iter()
        .map(|run| {
            let text = run.text.as_deref().unwrap_or(look.t(T::Terminal));
            let exit = run.exit.map_or("…".to_owned(), |exit| exit.to_string());
            format!("{}  [{exit}]  {text}\n", run.at)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(name: &str, key: &str) -> AllowedPc {
        AllowedPc {
            name: name.into(),
            key: key.into(),
        }
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(Some(dir.path().to_owned()));
        (dir, store)
    }

    #[test]
    fn only_this_time_is_never_written() {
        let (dir, mut store) = store();
        let mut share = Share::new(None, Vec::new());
        share.allow(pc("once", "a"), true, &mut store);
        share.allow(pc("kept", "b"), false, &mut store);
        assert_eq!(share.allowed(&store).len(), 2);
        let written = varco::config::Config::load(dir.path()).unwrap();
        assert_eq!(written.allowed, [pc("kept", "b")]);
        share.leave();
        assert_eq!(share.allowed(&store), [pc("kept", "b")]);
    }

    #[test]
    fn another_window_does_not_bring_back_a_revoked_pc() {
        let (dir, mut first) = store();
        let mut share = Share::new(None, Vec::new());
        share.allow(pc("gone", "a"), false, &mut first);
        let mut second = Store::new(Some(dir.path().to_owned()));
        share.revoke(&pc("gone", "a"), &mut first);
        second.change(|config| config.language = Some(varco::config::Language::French));
        assert!(second.config.allowed.is_empty());
        assert_eq!(share.phase, Phase::Waiting);
    }

    #[test]
    fn events_of_a_former_session_are_ignored() {
        let mut share = Share::new(None, Vec::new());
        let former = share.session;
        share.end(StopReason::Asked);
        let event = ShareEvent::Ready { code: "old".into() };
        share.sender.send(Message::Share(former, event)).unwrap();
        share.drain(&store().1);
        assert_eq!(share.phase, Phase::Stopped(StopReason::Asked));
    }

    #[test]
    fn what_is_pasted_in_the_wrong_field_is_named() {
        assert!(read_key("  ").is_none());
        assert_eq!(read_key("hello"), Some(Err(T::KeyMalformed)));
        let id = iroh::SecretKey::generate().public();
        let addr = iroh::EndpointAddr::new(id).with_ip_addr(([127, 0, 0, 1], 1).into());
        let code = Code::new(addr).to_string();
        assert_eq!(read_key(&code), Some(Err(T::ThatIsACode)));
    }

    #[test]
    fn the_helper_takes_over_only_once_accepted() {
        let (_dir, mut store) = store();
        let mut share = Share::new(None, Vec::new());
        // The tests may themselves run as administrator.
        let before = share.admin;
        share.allow(pc("alex", "a"), false, &mut store);
        share.phase = Phase::Ready("first".into());
        let pending = || {
            let (helper, orders) = tokio::sync::mpsc::unbounded_channel();
            let helper = Some(helper);
            (Some(Elevation { helper }), orders)
        };
        (share.elevation, _) = pending();
        share.take_helper(HelperEvent::Declined, &store);
        assert_eq!(share.phase, Phase::Ready("first".into()));
        assert!(share.elevation.is_none() && share.admin == before);

        let (elevation, mut orders) = pending();
        share.elevation = elevation;
        share.take_helper(HelperEvent::Ready, &store);
        assert!(share.admin && share.phase == Phase::Preparing);
        let Ok(ToHelper::Start(options)) = orders.try_recv() else {
            panic!("not started")
        };
        assert_eq!(options.allowed, [pc("alex", "a")]);
        share.revoke(&pc("alex", "a"), &mut store);
        let Ok(ToHelper::Command(ShareCommand::Revoke(_))) = orders.try_recv() else {
            panic!("not revoked")
        };
        assert_eq!(share.admin, before);
    }

    #[test]
    fn the_engine_follows_what_another_window_changes() {
        let (dir, mut first) = store();
        let mut share = Share::new(None, Vec::new());
        share.allow(pc("gone", "a"), false, &mut first);
        share.allow(pc("kept", "b"), false, &mut first);
        let (engine, mut orders) = tokio::sync::mpsc::unbounded_channel();
        share.engine = Some(Engine::Here(engine));
        share.given = share.allowed(&first);

        std::thread::sleep(Duration::from_millis(20));
        let mut second = Store::new(Some(dir.path().to_owned()));
        second.change(|config| config.allowed = vec![pc("kept", "b"), pc("new", "c")]);
        first.refresh();
        share.drain(&first);
        let revoked = ShareCommand::Revoke("a".into());
        assert_eq!(orders.try_recv(), Ok(revoked));
        assert_eq!(orders.try_recv(), Ok(ShareCommand::Allow(pc("new", "c"))));
        assert!(orders.try_recv().is_err());

        std::thread::sleep(Duration::from_millis(20));
        second.change(|config| config.allowed.clear());
        first.refresh();
        share.drain(&first);
        assert!(!share.is_sharing() && share.phase == Phase::Waiting);
    }

    #[test]
    fn a_password_typed_after_the_end_shares_nothing() {
        let (_dir, mut store) = store();
        for idle in [true, false] {
            let mut share = Share::new(None, Vec::new());
            share.allow(pc("alex", "a"), false, &mut store);
            let (helper, mut orders) = tokio::sync::mpsc::unbounded_channel();
            let helper = Some(helper);
            share.elevation = Some(Elevation { helper });
            let number = share.helper_session;
            match idle {
                true => share.take(ShareEvent::Stopped(StopReason::Idle)),
                false => share.stop(),
            }
            let ready = Message::Helper(number, HelperEvent::Ready);
            share.sender.send(ready).unwrap();
            share.drain(&store);
            assert!(!share.is_sharing() && orders.try_recv().is_err());
        }
    }
}
