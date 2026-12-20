mod connect;
#[cfg(debug_assertions)]
mod demo;
#[cfg(target_os = "linux")]
mod desktop;
mod elevate;
mod share;
mod widgets;

use std::path::PathBuf;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::anyhow;
use eframe::egui::{
    self, Align, CornerRadius, Frame, Layout, Margin, Popup, RichText, Stroke, Ui, vec2,
};
use tokio::runtime::Runtime;
use varco::config::{self, Config, Language};
use varco::key::AllowedPc;
use varco::resume::Resume;
use varco::text::{self, T};

use crate::theme::{ON_STRIP, STRIP};
use connect::Connect;
use share::Share;
use widgets::{Look, Question, Way};

const WIDTH: f32 = 580.0;
/// The header, two doors and the margin below: the window opens at the height it keeps.
const HOME_HEIGHT: f32 = 48.0 + 2.0 * (widgets::DOOR + widgets::GAP) + 4.0;
const MIN_HEIGHT: f32 = 180.0;
/// Of the window itself, which has no frame of its own.
const CORNER: u8 = 12;
/// Panels and title bar the window must not slide under.
const SCREEN_RESERVE: f32 = 100.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Home,
    Share,
    Connect,
}

/// What waits for a yes.
enum Ask {
    NewKey,
    Revoke(AllowedPc),
    StopSharing,
    LeaveShare,
    Elevate,
    Include,
    Close,
}

/// The config, read again before each change: another Varco may have written it since.
pub struct Store {
    dir: Option<PathBuf>,
    pub config: Config,
    pub error: Option<String>,
    stamp: Option<std::time::SystemTime>,
}

impl Store {
    fn new(dir: Option<PathBuf>) -> Self {
        let mut store = Self {
            dir,
            config: Config::default(),
            error: None,
            stamp: None,
        };
        store.read();
        store
    }

    /// Keeps what is known if the file cannot be read.
    fn read(&mut self) -> bool {
        let Some(dir) = &self.dir else { return true };
        self.stamp = Config::stamp(dir);
        match Config::load(dir) {
            Ok(config) => {
                self.config = config;
                true
            }
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                false
            }
        }
    }

    /// Follows what another Varco window saved.
    fn refresh(&mut self) {
        if self.dir.as_deref().map(Config::stamp) != Some(self.stamp) {
            self.read();
        }
    }

    pub fn change(&mut self, change: impl FnOnce(&mut Config)) {
        let known = self.read();
        change(&mut self.config);
        if let Some(dir) = self.dir.as_deref().filter(|_| known) {
            self.error = self.config.save(dir).err().map(|e| format!("{e:#}"));
            self.stamp = Config::stamp(dir);
        }
    }
}

struct App {
    runtime: Runtime,
    store: Store,
    screen: Screen,
    share: Share,
    connect: Connect,
    ask: Option<Ask>,
    closing: bool,
    icon: egui::TextureHandle,
    /// The height asked for, and how many times.
    fitted: (f32, u8),
}

/// With the frame of the system and square corners, where see-through windows do not work.
pub const PLAIN: &str = "--plain";

pub fn is_plain() -> bool {
    static PLAINLY: LazyLock<bool> =
        LazyLock::new(|| std::env::args().any(|argument| argument == PLAIN));
    *PLAINLY
}

fn corner() -> u8 {
    if is_plain() { 0 } else { CORNER }
}

/// Whether the window has been drawn at least once.
pub static DRAWN: AtomicBool = AtomicBool::new(false);

pub fn run() -> anyhow::Result<()> {
    // Before the window: on Wayland its icon comes from there.
    #[cfg(target_os = "linux")]
    if let Some(appimage) = crate::appimage::path() {
        desktop::add_to_menu(appimage);
    }
    let icon = egui::IconData {
        rgba: include_bytes!("../../assets/icons/varco-128.rgba").to_vec(),
        width: 128,
        height: 128,
    };
    let plain = is_plain();
    let size = [icon.width as usize, icon.height as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Varco")
            .with_app_id("varco")
            .with_inner_size([WIDTH, HOME_HEIGHT])
            .with_min_inner_size([WIDTH, MIN_HEIGHT])
            .with_resizable(false)
            .with_decorations(plain)
            .with_transparent(!plain)
            .with_icon(icon),
        #[cfg(windows)]
        wgpu_options: direct3d(plain),
        ..Default::default()
    };
    // Network I/O only: what blocks goes to the threads of `spawn_blocking`.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    eframe::run_native(
        "Varco",
        options,
        Box::new(move |cc| {
            crate::theme::install(&cc.egui_ctx);
            #[cfg(windows)]
            if let Some(window) = cc.winit_window().filter(|_| !plain) {
                // The shadow comes with a frame of the system, seen through the corners.
                winit::platform::windows::WindowExtWindows::set_undecorated_shadow(
                    &**window, false,
                );
            }
            let resume = Resume::from_arguments(std::env::args());
            let resumed = resume.is_some();
            let resume = resume.unwrap_or_else(|| Resume {
                config: config::dir(),
                home: dirs::home_dir(),
                once: Vec::new(),
            });
            let mut app = App {
                runtime,
                store: Store::new(resume.config),
                screen: Screen::Home,
                share: Share::new(resume.home, resume.once),
                connect: Connect::new(config::dir(), dirs::home_dir()),
                ask: None,
                closing: false,
                icon: cc
                    .egui_ctx
                    .load_texture("icon", image, egui::TextureOptions::LINEAR),
                fitted: (0.0, 0),
            };
            if resumed {
                app.screen = Screen::Share;
                app.share.enter(&app.runtime, &cc.egui_ctx, &app.store);
            }
            #[cfg(debug_assertions)]
            let app = demo::prepare(app, &cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow!("{e}"))
}

/// Windows fills a new window with white, below what Varco draws and as large as the window is
/// then. Black written by GDI has no opacity.
#[cfg(windows)]
fn clear_backdrop(window: &winit::window::Window) {
    use windows_sys::Win32::Graphics::Gdi::{BLACKNESS, GetDC, PatBlt, ReleaseDC};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|h| h.as_raw()) else {
        return;
    };
    let hwnd = handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    let size = window.inner_size();
    unsafe {
        let dc = GetDC(hwnd);
        if !dc.is_null() {
            PatBlt(dc, 0, 0, size.width as i32, size.height as i32, BLACKNESS);
            ReleaseDC(hwnd, dc);
        }
    }
}

/// Direct3D 12 comes with a processor-only renderer, for PCs without a graphics card.
#[cfg(windows)]
fn direct3d(plain: bool) -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
    use std::sync::Arc;
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = wgpu::Backends::DX12;
    setup.instance_descriptor.flags = wgpu::InstanceFlags::empty();
    if !plain {
        // The only way to see through the corners.
        setup
            .instance_descriptor
            .backend_options
            .dx12
            .presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }
    setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
        let rank = |adapter: &&wgpu::Adapter| match adapter.get_info().device_type {
            wgpu::DeviceType::IntegratedGpu => 0,
            wgpu::DeviceType::DiscreteGpu => 1,
            wgpu::DeviceType::VirtualGpu | wgpu::DeviceType::Other => 2,
            wgpu::DeviceType::Cpu => 3,
        };
        adapters
            .iter()
            .filter(|adapter| surface.is_none_or(|s| adapter.is_surface_supported(s)))
            .min_by_key(rank)
            .cloned()
            .ok_or_else(|| "Direct3D 12 is not available on this PC".to_owned())
    }));
    WgpuConfiguration {
        wgpu_setup: WgpuSetup::CreateNew(setup),
        ..Default::default()
    }
}

impl App {
    /// The strip on the left: the arch on the first screen, the way back on the others.
    fn strip(&mut self, ui: &mut Ui, look: Look) {
        let home = self.screen == Screen::Home;
        let strip = ui.max_rect();
        widgets::grip(ui, strip, "strip");
        ui.painter().rect_filled(
            strip,
            CornerRadius {
                nw: corner(),
                sw: corner(),
                ..CornerRadius::ZERO
            },
            STRIP,
        );
        ui.vertical_centered(|ui| {
            if home {
                ui.add_space(24.0);
                ui.add(egui::Image::new((self.icon.id(), vec2(76.0, 76.0))));
                ui.add_space(4.0);
                let name = RichText::new("Varco").heading().color(ON_STRIP);
                ui.add(egui::Label::new(name).selectable(false));
            } else {
                ui.add_space(10.0);
                let paint = |ui: &Ui, rect, color| widgets::chevron(ui, rect, color, Way::Left);
                if widgets::strip_button(ui, look.t(T::Back), false, paint).clicked() {
                    self.back();
                }
            }
        });
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            ui.add_space(10.0);
            let label = look.t(T::Options);
            let options = widgets::strip_button(ui, label, home, widgets::paint_settings);
            let shown = Popup::menu(&options)
                .align(egui::RectAlign::RIGHT_END)
                .gap(8.0)
                .show(|ui| self.options(ui, look));
            if let Some(shown) = shown {
                let height = shown.response.rect.height() + 24.0;
                widgets::need_height(ui.ctx(), height);
            }
        });
    }

    fn header(&mut self, ui: &mut Ui, look: Look) {
        widgets::grip(ui, ui.max_rect().expand(10.0), "header");
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !is_plain() {
                    let p = look.p;
                    let close = look.t(T::Close);
                    if widgets::icon_button(ui, look, close, p.red, widgets::cross).clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    let minimize = look.t(T::Minimize);
                    if widgets::icon_button(ui, look, minimize, p.text, widgets::dash).clicked() {
                        let command = egui::ViewportCommand::Minimized(true);
                        ui.ctx().send_viewport_cmd(command);
                    }
                }
                let title = match self.screen {
                    Screen::Home => return,
                    Screen::Share => look.t(T::Share),
                    Screen::Connect => look.t(T::Connect),
                };
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    widgets::name(ui, look, title);
                });
            });
        });
    }

    fn options(&mut self, ui: &mut Ui, look: Look) {
        ui.set_min_width(220.0);
        widgets::caption(ui, look, look.t(T::LanguageLabel));
        for (language, name) in [
            (Language::English, "English"),
            (Language::French, "Français"),
        ] {
            let chosen = look.language == language;
            if ui.radio(chosen, name).clicked() && !chosen {
                self.store.change(|config| config.language = Some(language));
                ui.close();
            }
        }
        ui.separator();
        let free = !self.connect.is_busy();
        let new_key = ui
            .add_enabled(free, egui::Button::new(look.t(T::NewKey)))
            .on_disabled_hover_text(look.t(T::NewKeyBusy));
        if new_key.clicked() {
            self.ask = Some(Ask::NewKey);
            ui.close();
        }
        ui.separator();
        widgets::caption(ui, look, concat!("Varco ", env!("CARGO_PKG_VERSION")));
    }

    fn back(&mut self) {
        if self.screen == Screen::Share && self.share.is_connected() {
            self.ask = Some(Ask::LeaveShare);
            return;
        }
        if self.screen == Screen::Share {
            self.share.leave();
        }
        self.screen = Screen::Home;
    }

    fn home(&mut self, ui: &mut Ui, look: Look) {
        let p = look.p;
        if widgets::door(ui, look, look.t(T::Share), p.hairline).clicked() {
            self.screen = Screen::Share;
            self.share.enter(&self.runtime, ui.ctx(), &self.store);
        }
        let open = self.connect.open_count();
        let edge = if open == 0 { p.hairline } else { p.sage };
        let mut connect = widgets::door(ui, look, look.t(T::Connect), edge);
        if open > 0 {
            connect = connect.on_hover_text(text::open_connections(open, look.language));
        }
        if connect.clicked() {
            self.screen = Screen::Connect;
            self.connect.enter();
        }
    }

    fn question(&mut self, ctx: &egui::Context, look: Look) {
        let Some(ask) = &self.ask else { return };
        let revoke;
        let (title, hint, yes, danger) = match ask {
            Ask::NewKey => (T::NewKeyTitle, T::NewKeyHint, T::Replace, true),
            Ask::Revoke(_) => (T::Revoke, T::RevokeHint, T::Revoke, true),
            Ask::StopSharing | Ask::LeaveShare => (T::StopTitle, T::StopHint, T::StopSharing, true),
            Ask::Elevate => (T::ElevateTitle, T::ElevateHint, T::Continue, false),
            Ask::Include => (T::IncludeTitle, T::IncludeHint, T::Add, false),
            Ask::Close if self.share.is_connected() => (T::CloseTitle, T::StopHint, T::Close, true),
            Ask::Close => (T::CloseTitle, T::CloseHint, T::Close, true),
        };
        let title = match ask {
            Ask::Revoke(pc) => {
                revoke = text::revoke_title(&pc.name, look.language);
                &revoke
            }
            _ => look.t(title),
        };
        let question = Question {
            title,
            hint: look.t(hint),
            yes: look.t(yes),
            danger,
        };
        let Some(answer) = widgets::ask(ctx, look, &question) else {
            return;
        };
        let Some(ask) = self.ask.take().filter(|_| answer) else {
            return;
        };
        match ask {
            Ask::NewKey => self.connect.renew_key(),
            Ask::Revoke(pc) => self.share.revoke(&pc, &mut self.store),
            Ask::StopSharing => self.share.stop(),
            Ask::LeaveShare => {
                self.share.leave();
                self.screen = Screen::Home;
            }
            Ask::Elevate => self.share.elevate(ctx, &self.store),
            Ask::Include => self.connect.include_and_connect(&self.runtime, ctx),
            Ask::Close => {
                self.closing = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn fit_height(&mut self, ctx: &egui::Context, content: f32) {
        let (monitor, maximized) = ctx.input(|i| {
            let v = i.viewport();
            let filled = v.maximized.unwrap_or(false) || v.fullscreen.unwrap_or(false);
            (v.monitor_size, filled)
        });
        if maximized {
            return;
        }
        let overlay = ctx.data(|d| d.get_temp::<f32>(widgets::overlay_id()));
        let need = content.max(overlay.unwrap_or(0.0));
        let max = monitor.map_or(f32::INFINITY, |m| m.y - SCREEN_RESERVE);
        let height = need.min(max).max(MIN_HEIGHT).ceil();
        if self.fitted.0 != height {
            self.fitted = (height, 0);
        }
        // A request made before the window is on screen gets lost; one refused by the
        // system must not be repeated for ever.
        let size = ctx.viewport_rect().size();
        if (size.y - height).abs() > 1.0 && self.fitted.1 < 10 {
            self.fitted.1 += 1;
            let size = vec2(size.x, height);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        #[cfg(windows)]
        if let Some(window) = _frame.winit_window().filter(|_| !is_plain()) {
            clear_backdrop(window);
            // At least once after the window is on screen.
            if ctx.cumulative_frame_nr() < 10 {
                ctx.request_repaint();
            }
        }
        let look = widgets::look(&ctx, self.store.config.language());
        if self.share.is_sharing() {
            self.store.refresh();
            ctx.request_repaint_after(std::time::Duration::from_secs(2));
        }
        self.share.drain(&self.store);
        if self.share.replaced {
            // The new window has the hand; connections to other PCs stay with this one.
            self.share.leave();
            if self.connect.open_count() == 0 {
                self.closing = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                self.share.replaced = false;
                self.screen = Screen::Connect;
            }
        }
        self.connect.drain();
        ctx.data_mut(|d| d.insert_temp(widgets::overlay_id(), 0.0_f32));
        let busy = self.share.is_connected() || self.connect.open_count() > 0;
        if busy {
            // The time since the connection is on screen.
            ctx.request_repaint_after(std::time::Duration::from_secs(15));
        }
        if ctx.input(|i| i.viewport().close_requested()) && busy && !self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.ask = Some(Ask::Close);
        }

        let window = ctx.viewport_rect();
        let round = CornerRadius::same(corner());
        let home = self.screen == Screen::Home;
        let strip = if home { 144.0 } else { 46.0 };
        // Not below the strip, and in one go with its outline: edges smoothed twice look jagged.
        let right = window.with_min_x(window.left() + strip);
        let line = match is_plain() {
            true => Stroke::NONE,
            false => Stroke::new(1.0, look.p.hairline),
        };
        ui.painter().with_clip_rect(right).rect(
            window,
            round,
            look.p.base,
            line,
            egui::StrokeKind::Inside,
        );
        egui::Panel::left(if home { "wide strip" } else { "strip" })
            .resizable(false)
            .show_separator_line(false)
            .exact_size(strip)
            .frame(Frame::new())
            .show(ui, |ui| self.strip(ui, look));
        let header = egui::Panel::top("header")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin {
                left: 14,
                right: 14,
                top: 10,
                bottom: 10,
            }))
            .show(ui, |ui| self.header(ui, look));
        let frame = Frame::new().inner_margin(Margin {
            left: 14,
            right: 14,
            top: 0,
            bottom: 4,
        });
        let body = egui::CentralPanel::default_margins()
            .frame(frame)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let asked = match self.screen {
                            Screen::Home => {
                                self.home(ui, look);
                                None
                            }
                            Screen::Share => {
                                self.share.show(ui, look, &self.runtime, &mut self.store)
                            }
                            Screen::Connect => self.connect.show(ui, look, &self.runtime),
                        };
                        if asked.is_some() {
                            self.ask = asked;
                        }
                        if let Some(error) = &self.store.error {
                            widgets::card(ui, look, look.p.red, |ui| {
                                widgets::problem(ui, look, error);
                            });
                        }
                    })
                    .content_size
                    .y
            });
        if self.ask.is_some() {
            let dim = egui::Color32::from_black_alpha(140);
            ui.painter().rect_filled(window, round, dim);
        }
        self.question(&ctx, look);
        DRAWN.store(true, Ordering::Relaxed);
        self.fit_height(&ctx, header.response.rect.height() + body.inner + 4.0);
        #[cfg(debug_assertions)]
        demo::snapshot(&ctx);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    /// Commands still running are stopped before the process goes.
    fn on_exit(&mut self, #[cfg(not(windows))] _gl: Option<&eframe::glow::Context>) {
        self.connect.close();
        self.share.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_opens_at_the_height_of_home() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let icon = egui::ColorImage::filled([1, 1], egui::Color32::WHITE);
        let mut app = App {
            runtime: tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
            store: Store::new(None),
            screen: Screen::Home,
            share: Share::new(None, Vec::new()),
            connect: Connect::new(None, None),
            ask: None,
            closing: false,
            icon: ctx.load_texture("icon", icon, egui::TextureOptions::LINEAR),
            fitted: (0.0, 0),
        };
        let mut frame = eframe::Frame::_new_kittest();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(WIDTH, HOME_HEIGHT),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut output = ctx.run_ui(input.clone(), |ui| {
                eframe::App::ui(&mut app, ui, &mut frame);
            });
            output.textures_delta.clear();
        }
        assert_eq!(app.fitted.0, HOME_HEIGHT);
    }
}
