//! The always-on-top window: a small overlay, and a full view with every detail.
use crate::{Shared, cputemp::State, sensors::*, update};
use eframe::egui::*;
use std::collections::VecDeque;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::*,
    UI::Input::KeyboardAndMouse::*,
    UI::Shell::{IsUserAnAdmin, ShellExecuteW},
    UI::WindowsAndMessaging::*,
};
use windows::core::{HSTRING, PCWSTR};

const TEXT: Color32 = Color32::from_rgb(245, 245, 242);
const MUTED: Color32 = Color32::from_rgb(188, 187, 180);
const BACK: Color32 = Color32::from_rgb(24, 24, 23);
const BUTTON: Color32 = Color32::from_rgb(31, 95, 174);
const TRACK: Color32 = Color32::from_rgb(58, 58, 55);
const CARD: Color32 = Color32::from_rgb(36, 36, 34);
const BLUE: Color32 = Color32::from_rgb(57, 135, 229);
const GOOD: Color32 = Color32::from_rgb(12, 163, 12);
const WARN: Color32 = Color32::from_rgb(250, 178, 25);
const BAD: Color32 = Color32::from_rgb(208, 59, 59);

const COMPACT_WIDTH: f32 = 340.0;
const HISTORY: usize = 120;
const UPDATE_EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Config {
    /// How much the overlay shows, from 1 to 4. 0 hides it.
    level: u8,
    /// Ask for administrator on opening, which FPS and CPU temperature need
    pub ask_admin: bool,
    check_updates: bool,
    full: bool,
    fahrenheit: bool,
    opacity: f32,
    zoom: f32,
    pos: Option<[f32; 2]>,
    full_size: [f32; 2],
}

impl Default for Config {
    fn default() -> Self {
        Self {
            level: 3,
            ask_admin: true,
            check_updates: true,
            full: false,
            fahrenheit: false,
            opacity: 0.92,
            zoom: 1.0,
            pos: None,
            full_size: [780.0, 860.0],
        }
    }
}

impl Config {
    fn path() -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from(std::env::var_os("APPDATA")?).join("PC Monitor").join("settings.json"))
    }
    pub fn load() -> Self {
        let mut c: Self = Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        c.opacity = c.opacity.clamp(0.4, 1.0);
        c.zoom = c.zoom.clamp(0.7, 2.0);
        // Never start hidden: it would look as if the app didn't open.
        c.level = if (1..=4).contains(&c.level) { c.level } else { 3 };
        c
    }
    fn save(&self) {
        if let (Some(p), Ok(s)) = (Self::path(), serde_json::to_vec_pretty(self)) {
            let _ = p.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(p, s);
        }
    }
}

pub fn viewport(c: &Config) -> ViewportBuilder {
    // Ignore a saved position on a monitor that is no longer connected.
    let pos = c.pos.filter(|p| {
        let pt = POINT { x: p[0] as i32 + 40, y: p[1] as i32 + 15 };
        !unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONULL) }.is_invalid()
    });
    ViewportBuilder::default()
        .with_title("PC Monitor")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_min_inner_size([1.0, 1.0])
        .with_inner_size(if c.full { c.full_size } else { [COMPACT_WIDTH, 300.0] })
        .with_position(pos.unwrap_or([24.0, 24.0]))
}

fn shell(verb: &str, file: &str, args: &str) -> bool {
    let r = unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from(verb),
            &HSTRING::from(file),
            &HSTRING::from(args),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    r.0 as usize > 32
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

/// Starts an administrator copy (Windows asks first). True if the user agreed.
pub fn relaunch_as_admin() -> bool {
    std::env::current_exe().is_ok_and(|p| shell("runas", &p.to_string_lossy(), "--elevated"))
}

const KEY_VIEW: u32 = 1;
const KEY_LOCK: u32 = 2;
const KEY_LEVEL: u32 = 4;

/// What each overlay level shows, for the settings.
const LEVELS: [(&str, &str); 5] = [
    ("Off", "Hidden. Press Ctrl+Shift+F8 to bring it back."),
    ("1", "Just your FPS."),
    ("2", "One slim line with the basics."),
    ("3", "The normal overlay."),
    ("4", "Everything: speeds, power, each thread and network."),
];

struct Hotkeys {
    pressed: AtomicU32,
    lock_ready: AtomicBool,
    level_ready: AtomicBool,
}

fn listen_for_hotkeys(ctx: Context) -> Arc<Hotkeys> {
    let keys = Arc::new(Hotkeys {
        pressed: AtomicU32::new(0),
        lock_ready: AtomicBool::new(false),
        level_ready: AtomicBool::new(false),
    });
    let k = keys.clone();
    std::thread::spawn(move || unsafe {
        let mods = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
        let _ = RegisterHotKey(None, KEY_VIEW as i32, mods, VK_F9.0 as u32);
        k.lock_ready.store(RegisterHotKey(None, KEY_LOCK as i32, mods, VK_F10.0 as u32).is_ok(), Ordering::Relaxed);
        k.level_ready.store(RegisterHotKey(None, KEY_LEVEL as i32, mods, VK_F8.0 as u32).is_ok(), Ordering::Relaxed);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_HOTKEY {
                k.pressed.fetch_or(msg.wParam.0 as u32, Ordering::Relaxed);
                ctx.request_repaint();
            }
        }
    });
    keys
}

#[derive(Default)]
struct History {
    fps: VecDeque<f32>,
    cpu: VecDeque<f32>,
    gpus: Vec<VecDeque<f32>>,
    mem: VecDeque<f32>,
}

/// The slower readings are only taken while the details view is showing them.
static DETAILS_SHOWN: AtomicBool = AtomicBool::new(false);

/// Takes readings in the background. Started before the window, which can be slow to open on a busy PC.
pub fn start_reading() -> (Shared, Arc<OnceLock<Context>>) {
    let shared: Shared = Default::default();
    let window: Arc<OnceLock<Context>> = Default::default();
    let (out, w) = (shared.clone(), window.clone());
    std::thread::spawn(move || {
        let mut col = Collector::new();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            col.detailed = DETAILS_SHOWN.load(Ordering::Relaxed);
            col.sample();
            *out.lock().unwrap() = col.snap.clone();
            if let Some(ctx) = w.get() {
                ctx.request_repaint();
            }
        }
    });
    (shared, window)
}

fn check_for_updates(ctx: &Context) {
    let ctx = ctx.clone();
    update::check(move || ctx.request_repaint());
}

pub struct Monitor {
    shared: Shared,
    snap: Snapshot,
    history: History,
    keys: Arc<Hotkeys>,
    config: Config,
    saved: Config,
    locked: bool,
    settings: bool,
    restarting: bool,
    last_update_check: std::time::Instant,
    /// Window size last asked for, to match what the overlay shows
    fitted: Vec2,
}

impl Monitor {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: Config,
        shared: Shared,
        window: Arc<OnceLock<Context>>,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        let mut fonts = FontDefinitions::default();
        for (name, file, family) in [
            ("segoe", "segoeui.ttf", FontFamily::Proportional),
            ("segoe-bold", "seguisb.ttf", FontFamily::Name("bold".into())),
        ] {
            let mut list = fonts.families[&FontFamily::Proportional].clone();
            if let Ok(b) = std::fs::read(format!(r"C:\Windows\Fonts\{file}")) {
                fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(b)));
                list.insert(0, name.into());
            }
            fonts.families.insert(family, list);
        }
        ctx.set_fonts(fonts);
        ctx.set_theme(Theme::Dark);
        style(ctx);
        ctx.set_zoom_factor(config.zoom);

        let _ = window.set(ctx.clone());
        if config.check_updates {
            check_for_updates(ctx);
        }
        Self {
            shared,
            snap: Default::default(),
            history: Default::default(),
            keys: listen_for_hotkeys(ctx.clone()),
            saved: config.clone(),
            config,
            locked: false,
            settings: false,
            restarting: false,
            last_update_check: std::time::Instant::now(),
            fitted: Vec2::ZERO,
        }
    }

    fn take_new_readings(&mut self) {
        let s = self.shared.lock().unwrap();
        if s.tick == self.snap.tick {
            return;
        }
        self.snap = s.clone();
        drop(s);
        let s = &self.snap;
        let h = &mut self.history;
        h.gpus.resize_with(s.gpus.len(), VecDeque::new);
        let gpus = h.gpus.iter_mut().zip(s.gpus.iter().map(|g| g.usage.unwrap_or(0) as f32));
        for (q, v) in [
            (&mut h.fps, s.fps.as_ref().map_or(0.0, |f| f.rate.fps)),
            (&mut h.cpu, s.cpu.usage),
            (&mut h.mem, percent(s.mem.used, s.mem.total)),
        ]
        .into_iter()
        .chain(gpus)
        {
            q.push_back(v);
            if q.len() > HISTORY {
                q.pop_front();
            }
        }
    }

    fn set_view(&mut self, ctx: &Context, full: bool) {
        if self.config.full == full {
            return;
        }
        self.config.full = full;
        ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(self.locked));
        self.settings = false;
        self.fitted = Vec2::ZERO;
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(if full { vec2(420.0, 300.0) } else { vec2(1.0, 1.0) }));
        if full {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(self.config.full_size.into()));
        }
    }

    fn set_level(&mut self, ctx: &Context, level: u8) {
        self.config.level = level;
        self.set_view(ctx, false);
        self.fitted = Vec2::ZERO;
        // While off, clicks must reach whatever is underneath.
        ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(level == 0 || self.locked));
        if level < 3 {
            self.settings = false; // no room for it
        }
    }

    fn set_lock(&mut self, ctx: &Context, on: bool) {
        self.locked = on;
        let off = !self.config.full && self.config.level == 0;
        ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(on || off));
    }

    fn header(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let (rect, drag) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click_and_drag());
        if drag.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if drag.double_clicked() {
            self.set_view(&ctx, !self.config.full);
        }
        let mut bar = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)));
        bar.spacing_mut().item_spacing.x = 2.0;
        if self.locked {
            bar.label(small("Ctrl+Shift+F10 to unlock"));
        } else {
            let quiet = |ui: &mut Ui, text: &str, on: bool| {
                ui.add(Button::selectable(on, RichText::new(text).size(13.5).color(if on { TEXT } else { MUTED })))
            };
            if quiet(&mut bar, "Close", false).clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            if quiet(&mut bar, "Settings", self.settings).clicked() {
                self.settings = !self.settings;
            }
            let label = if self.config.full { "Overlay" } else { "Details" };
            if quiet(&mut bar, label, false).on_hover_text("Ctrl+Shift+F9").clicked() {
                self.set_view(&ctx, !self.config.full);
            }
        }
        bar.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(Label::new(bold("PC Monitor", 13.5)).selectable(false));
        });
        divider(ui);
    }

    fn settings_panel(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            let ctx = ui.ctx().clone();
            ui.label(bold("Settings", 16.0));
            ui.add_space(2.0);
            ui.label("Overlay level");
            let mut about = if self.config.full {
                "Pick one to go back to the overlay."
            } else {
                LEVELS[self.config.level as usize].1
            };
            ui.columns(LEVELS.len(), |c| {
                for (i, (name, what)) in LEVELS.iter().enumerate() {
                    // Without its hotkey there would be no way back from Off.
                    let usable = i > 0 || self.keys.level_ready.load(Ordering::Relaxed);
                    let b = Button::selectable(!self.config.full && self.config.level as usize == i, *name);
                    let b = b.min_size(vec2(c[i].available_width(), 28.0));
                    let b = c[i].add_enabled(usable, b);
                    if b.hovered() {
                        about = what;
                    }
                    if b.clicked() {
                        self.set_level(&ctx, i as u8);
                    }
                }
            });
            ui.label(small(about));
            ui.label(small("Ctrl+Shift+F8 steps through them while you play."));
            ui.label("Text size");
            ui.horizontal(|ui| {
                for (name, z) in [("Small", 0.85), ("Normal", 1.0), ("Large", 1.25), ("Huge", 1.5)] {
                    if ui.selectable_label((self.config.zoom - z).abs() < 0.01, name).clicked() {
                        self.config.zoom = z;
                        self.fitted = Vec2::ZERO;
                        ctx.set_zoom_factor(z);
                    }
                }
            });
            ui.label("Background");
            ui.horizontal(|ui| {
                ui.label(small("See-through"));
                ui.add(Slider::new(&mut self.config.opacity, 0.4..=1.0).show_value(false));
                ui.label(small("Solid"));
            });
            ui.add_space(2.0);
            ui.checkbox(&mut self.config.fahrenheit, "Temperatures in °F");
            ui.checkbox(&mut self.config.ask_admin, "Ask for administrator when opening");
            ui.label(small("Needed for FPS and processor temperature."));
            ui.checkbox(&mut self.config.check_updates, "Check for updates");
            ui.horizontal(|ui| {
                let note = match update::status() {
                    update::Status::Checking => "checking…",
                    update::Status::Latest => "up to date",
                    update::Status::CheckFailed => "couldn't check",
                    update::Status::Available(_) => "update available",
                    _ => "",
                };
                ui.label(small(format!("Version {}  {note}", update::VERSION)));
                if ui.small_button("Check now").clicked() {
                    check_for_updates(&ctx);
                }
            });
            ui.add_space(4.0);
            let ready = self.keys.lock_ready.load(Ordering::Relaxed);
            if ui.add_enabled(ready, Button::new("Let clicks pass through to the game")).clicked() {
                self.settings = false;
                self.set_lock(&ctx, true);
            }
            ui.label(small(if ready {
                "Press Ctrl+Shift+F10 to turn this off again."
            } else {
                "Unavailable: another program is using Ctrl+Shift+F10, so you couldn't turn it off again."
            }));
        });
    }

    fn temp(&self, c: f32) -> String {
        if self.config.fahrenheit { format!("{:.0}°F", c * 1.8 + 32.0) } else { format!("{c:.0}°C") }
    }

    /// Shown only when a newer version is out.
    fn update_button(&self, ui: &mut Ui) {
        if self.locked {
            return;
        }
        match update::status() {
            update::Status::Available(r) => {
                let tip = "Downloads the new version from GitHub, then reopens PC Monitor.";
                if action(ui, &format!("Update to version {}", r.version), tip) {
                    let ctx = ui.ctx().clone();
                    update::install(r, move || ctx.request_repaint());
                }
            }
            update::Status::Installing => {
                ui.label(small("Downloading the update…"));
            }
            update::Status::InstallFailed => {
                ui.label(small("The update didn't work. This version still does."));
                if action(ui, "Get it from GitHub", "Opens the download page.") {
                    shell("open", update::PAGE, "");
                }
            }
            _ => {}
        }
    }

    /// Shown only while something is missing that the user can switch on.
    fn setup_help(&self, ui: &mut Ui) {
        let s = &self.snap;
        if s.tick == 0 || self.locked {
            return;
        }
        let no_temp = s.cpu.temp.is_none();
        let fps = !s.fps_available;
        let temp = no_temp && s.cpu.driver == State::NeedsAdmin;
        if fps || temp {
            let what = match (fps, temp) {
                (true, true) => "FPS and processor temperature",
                (true, false) => "FPS",
                _ => "processor temperature",
            };
            if action(ui, &format!("Turn on {what}"), "Restarts as administrator. Windows will ask first.") {
                self.config.save();
                if relaunch_as_admin() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        if no_temp && s.cpu.driver == State::NotInstalled {
            let tip = "Opens pawnio.eu. Install PawnIO, the free driver that reads the processor's sensor, then come back here.";
            if action(ui, "Get the processor temperature driver", tip) {
                shell("open", "https://pawnio.eu/", "");
            }
        }
    }

    fn fps_line(&self, ui: &mut Ui) {
        let Some(f) = &self.snap.fps else {
            let why = if self.snap.fps_available { "No game running" } else { "Not turned on" };
            ui.horizontal(|ui| {
                ui.label(bold("FPS", 17.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new(why).color(MUTED)));
            });
            return;
        };
        let (word, color) = match f.rate.fps {
            x if x >= 55.0 => ("Smooth", GOOD),
            x if x >= 30.0 => ("Playable", WARN),
            _ => ("Choppy", BAD),
        };
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
        let p = ui.painter();
        let n = p.text(r.left_center(), Align2::LEFT_CENTER, format!("{:.0}", f.rate.fps), bold_font(44.0), TEXT);
        p.text(pos2(n.right() + 8.0, r.center().y + 7.0), Align2::LEFT_CENTER, "FPS", bold_font(17.0), MUTED);
        let w = p.text(pos2(r.right(), r.center().y - 9.0), Align2::RIGHT_CENTER, word, bold_font(16.0), TEXT);
        p.circle_filled(pos2(w.left() - 10.0, w.center().y + 1.0), 4.5, color);
        let name = pos2(r.right(), r.center().y + 12.0);
        let short: String = f.app.chars().take(24).collect();
        p.text(name, Align2::RIGHT_CENTER, short, FontId::proportional(13.0), MUTED);
    }

    /// Level 1: only the frame rate.
    fn just_fps(&self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(bold(self.fps_number(), 28.0));
            ui.label(bold("FPS", 15.0).color(MUTED));
        });
    }

    fn fps_number(&self) -> String {
        self.snap.fps.as_ref().map_or("–".into(), |f| format!("{:.0}", f.rate.fps))
    }

    /// Level 2: one slim line.
    fn slim(&self, ui: &mut Ui) {
        let s = &self.snap;
        let part = |ui: &mut Ui, name: &str, value: String, heat: Option<(String, Heat)>| {
            ui.add_space(10.0);
            ui.label(RichText::new(name).color(MUTED));
            ui.label(bold(value, 16.0));
            if let Some((t, h)) = heat {
                dot(ui, h.color());
                ui.label(bold(t, 16.0));
            }
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.label(bold(self.fps_number(), 18.0));
            ui.label(RichText::new("FPS").color(MUTED));
            part(ui, "CPU", format!("{:.0}%", s.cpu.usage), s.cpu.temp.map(|t| (self.temp(t), cpu_heat(t))));
            for (i, g) in s.gpus.iter().enumerate() {
                let heat = g.temp.map(|t| (self.temp(t as f32), gpu_heat(t as f32)));
                part(
                    ui,
                    &format!("GPU{}", number_if_many(i, s.gpus.len())),
                    format!("{}%", g.usage.unwrap_or(0)),
                    heat,
                );
            }
            part(ui, "Memory", format!("{:.0}%", percent(s.mem.used, s.mem.total)), None);
        });
    }

    /// Level 3, and level 4 with `more`.
    fn compact(&self, ui: &mut Ui, more: bool) {
        let s = &self.snap;
        if s.tick == 0 {
            ui.label("Reading your PC…");
            return;
        }
        self.fps_line(ui);
        if let (true, Some(f)) = (more, &s.fps) {
            let h = &self.history.fps;
            chart(ui, h, h.iter().copied().fold(60.0, f32::max) * 1.1, " FPS");
            let low = f.rate.low.map_or("Measuring…".into(), |l| format!("{l:.0} FPS"));
            facts(ui, &[("Slowest moments (1% low)", low), ("Time per frame", format!("{:.1} ms", f.rate.frame_ms))]);
        }
        divider(ui);
        column_names(ui);
        let note = |speed: String, watts: Option<f32>| match watts {
            _ if !more => String::new(),
            Some(w) => format!("{speed}, {w:.0} W"),
            None => speed,
        };
        row(
            ui,
            "Processor",
            &note(ghz(s.cpu.mhz), s.cpu.watts),
            s.cpu.usage,
            s.cpu.temp.map(|t| (self.temp(t), cpu_heat(t))),
            false,
        );
        for (i, g) in s.gpus.iter().enumerate() {
            let n = number_if_many(i, s.gpus.len());
            let heat = g.temp.map(|t| (self.temp(t as f32), gpu_heat(t as f32)));
            let clock = g.core_mhz.map_or(String::new(), |m| ghz(m as f32));
            row(ui, &format!("Graphics{n}"), &note(clock, g.watts), g.usage.unwrap_or(0) as f32, heat, false);
            let v = percent(g.mem_used, g.mem_total);
            row(ui, &format!("Video memory{n}"), &used_of(g.mem_used, g.mem_total), v, None, false);
        }
        let m = percent(s.mem.used, s.mem.total);
        row(ui, "Memory", &used_of(s.mem.used, s.mem.total), m, None, m > 90.0);
        for d in &s.drives {
            let free: u64 = d.volumes.iter().map(|v| v.total.saturating_sub(v.used)).sum();
            let heat = d.details.temp.map(|t| (self.temp(t), drive_heat(t)));
            row(ui, &drive_name(d), &format!("{} free", size(free)), d.active, heat, false);
        }
        if more {
            divider(ui);
            ui.label(small("Processor threads"));
            threads(ui, &s.cpu.threads);
            divider(ui);
            facts(ui, &[("Downloading", bits(s.net.down)), ("Uploading", bits(s.net.up))]);
        }
    }

    /// Every detail, in two columns when the window is wide enough.
    fn full(&self, ui: &mut Ui) {
        self.status(ui);
        if self.snap.tick == 0 {
            return;
        }
        if ui.available_width() < 640.0 {
            self.left_cards(ui);
            self.right_cards(ui);
        } else {
            ui.columns(2, |c| {
                self.left_cards(&mut c[0]);
                self.right_cards(&mut c[1]);
            });
        }
    }

    fn left_cards(&self, ui: &mut Ui) {
        let s = &self.snap;
        let h = &self.history;

        card(ui, |ui| {
            self.fps_line(ui);
            if h.fps.iter().any(|f| *f > 0.0) {
                chart(ui, &h.fps, h.fps.iter().copied().fold(60.0, f32::max) * 1.1, " FPS");
            }
            if let Some(f) = &s.fps {
                let low = f.rate.low.map_or("Measuring…".into(), |l| format!("{l:.0} FPS"));
                facts(
                    ui,
                    &[("Slowest moments (1% low)", low), ("Time per frame", format!("{:.1} ms", f.rate.frame_ms))],
                );
            }
            facts(ui, &[("Your screen", s.info.screen.clone())]);
        });

        card(ui, |ui| {
            let heat = s.cpu.temp.map(|t| (self.temp(t), cpu_heat(t)));
            title(ui, "Processor", &s.info.cpu_name, &format!("{:.0}%", s.cpu.usage), heat);
            chart(ui, &h.cpu, 100.0, "%");
            let mut rows = vec![("Speed now", ghz(s.cpu.mhz)), ("Normal speed", ghz(s.info.base_mhz))];
            if let Some(w) = s.cpu.watts {
                rows.push(("Power use", format!("{w:.0} W")));
            }
            rows.push(("Cores / threads", format!("{} / {}", s.info.cores, s.cpu.threads.len())));
            facts(ui, &rows);
            ui.collapsing("Each thread", |ui| threads(ui, &s.cpu.threads));
        });

        card(ui, |ui| {
            let p = percent(s.mem.used, s.mem.total);
            title(ui, "Memory (RAM)", &format!("{} used", used_of(s.mem.used, s.mem.total)), &format!("{p:.0}%"), None);
            chart(ui, &h.mem, 100.0, "%");
            let mut rows = vec![
                ("Free", gb_unit(s.mem.total.saturating_sub(s.mem.used))),
                ("Reserved by programs", used_of(s.mem.committed, s.mem.commit_limit)),
            ];
            for m in &s.info.firmware.sticks {
                rows.push(("Memory stick", format!("{:.0} GB {} at {} MT/s", m.size_gb, m.kind, m.speed)));
            }
            facts(ui, &rows);
        });

        card(ui, |ui| {
            heading(ui, "Network");
            facts(
                ui,
                &[
                    ("Downloading", bits(s.net.down)),
                    ("Uploading", bits(s.net.up)),
                    ("Downloaded since startup", size(s.net.total_down)),
                    ("Uploaded since startup", size(s.net.total_up)),
                ],
            );
        });

        card(ui, |ui| {
            heading(ui, "About this PC");
            let up = s.info.uptime;
            facts(
                ui,
                &[
                    ("Windows", s.info.windows.clone()),
                    ("Motherboard", s.info.firmware.board.clone()),
                    ("BIOS", s.info.firmware.bios.clone()),
                    ("On for", format!("{} d {} h {} min", up / 86400, up / 3600 % 24, up / 60 % 60)),
                    ("Programs / threads", format!("{} / {}", s.info.processes, s.info.threads)),
                ],
            );
        });
    }

    fn right_cards(&self, ui: &mut Ui) {
        let s = &self.snap;

        for (i, g) in s.gpus.iter().enumerate() {
            card(ui, |ui| {
                let heat = g.temp.map(|t| (self.temp(t as f32), gpu_heat(t as f32)));
                let name = format!("Graphics card{}", number_if_many(i, s.gpus.len()));
                title(ui, &name, &g.name, &format!("{}%", g.usage.unwrap_or(0)), heat);
                if let Some(past) = self.history.gpus.get(i) {
                    chart(ui, past, 100.0, "%");
                }
                let used = used_of(g.mem_used, g.mem_total);
                meter(ui, "Video memory", percent(g.mem_used, g.mem_total), &used, false);
                // Only NVIDIA cards report all of this.
                let mut rows = vec![];
                let mut add = |name, value: Option<String>| rows.extend(value.map(|v| (name, v)));
                let mhz = |m: Option<u32>| m.map(|m| format!("{m} MHz"));
                let data = |k: Option<u32>| k.map(|k| speed(k as f64 * 1024.0));
                let fans: Vec<_> = g.fans.iter().map(|f| format!("{f}%")).collect();
                add("Fan speed", (!fans.is_empty()).then(|| fans.join(", ")));
                add("Speed now", mhz(g.core_mhz));
                add("Highest speed", mhz(g.max_mhz));
                add("Memory speed", mhz(g.mem_mhz));
                add(
                    "Power use",
                    g.watts.map(|w| match g.watt_limit {
                        Some(l) => format!("{w:.0} of {l:.0} W"),
                        None => format!("{w:.0} W"),
                    }),
                );
                add("Recording video", g.encoder.map(|e| format!("{e}%")));
                add("Playing video", g.decoder.map(|e| format!("{e}%")));
                add("Data in", data(g.pcie_rx_kb));
                add("Data out", data(g.pcie_tx_kb));
                add("Connection", g.pcie.map(|(gen_, w)| format!("PCIe {gen_} x{w}")));
                add("Driver", g.temp.map(|_| s.info.driver.clone()));
                facts(ui, &rows);
            });
        }

        for d in &s.drives {
            card(ui, |ui| {
                let heat = d.details.temp.map(|t| (self.temp(t), drive_heat(t)));
                title(ui, &drive_name(d), &d.details.model, &format!("{:.0}% busy", d.active), heat);
                for v in &d.volumes {
                    let p = percent(v.used, v.total);
                    let free = format!("{} free of {}", size(v.total.saturating_sub(v.used)), size(v.total));
                    meter(ui, &format!("{} is {p:.0}% full", v.letter), p, &free, p > 90.0);
                }
                let mut rows = vec![
                    ("Reading", speed(d.read)),
                    ("Writing", speed(d.write)),
                    ("Response time", format!("{:.1} ms", d.latency_ms)),
                ];
                if let Some(h) = &d.details.health {
                    let life = format!("{}% life left", 100u8.saturating_sub(h.life_used));
                    rows.push(("Health", if h.warning { "The drive reports a problem".into() } else { life }));
                    rows.push(("Written in total", format!("{:.1} TB", h.written_tb)));
                    rows.push(("Read in total", format!("{:.1} TB", h.read_tb)));
                    rows.push(("Time switched on", format!("{} hours", h.hours_on)));
                    rows.push(("Times switched on", h.power_cycles.to_string()));
                }
                facts(ui, &rows);
            });
        }

        card(ui, |ui| {
            heading(ui, "Busiest programs");
            ui.label(small("Using the processor most"));
            facts(ui, &s.top_cpu.iter().map(|(n, v)| (n.as_str(), format!("{v:.1}%"))).collect::<Vec<_>>());
            ui.add_space(6.0);
            ui.label(small("Using the most memory"));
            facts(ui, &s.top_mem.iter().map(|(n, v)| (n.as_str(), size(*v))).collect::<Vec<_>>());
        });

        if !s.sensors.is_empty() {
            card(ui, |ui| {
                heading(ui, "Extra sensors");
                ui.label(small("From Afterburner or HWiNFO, while they are open."));
                let mut from = 0;
                while from < s.sensors.len() {
                    let group = &s.sensors[from].group;
                    let len = s.sensors[from..].iter().take_while(|r| &r.group == group).count();
                    let rows = &s.sensors[from..from + len];
                    CollapsingHeader::new(group).id_salt(from).show(ui, |ui| {
                        let value = |r: &crate::external::Reading| format!("{} {}", number(r.value), r.unit);
                        facts(ui, &rows.iter().map(|r| (r.name.as_str(), value(r))).collect::<Vec<_>>());
                    });
                    from += len;
                }
            });
        }
    }

    fn status(&self, ui: &mut Ui) {
        let s = &self.snap;
        let mut notes: Vec<(Heat, String)> = vec![];
        let mut hot = |what: &str, t: f32, h: Heat| {
            if h != Heat::Good {
                notes.push((h, format!("{what} is {} ({})", h.word().to_lowercase(), self.temp(t))));
            }
        };
        if let Some(t) = s.cpu.temp {
            hot("Processor", t, cpu_heat(t));
        }
        for t in s.gpus.iter().filter_map(|g| g.temp) {
            hot("Graphics card", t as f32, gpu_heat(t as f32));
        }
        for d in &s.drives {
            if let Some(t) = d.details.temp {
                hot(&drive_name(d), t, drive_heat(t));
            }
        }
        if percent(s.mem.used, s.mem.total) > 90.0 {
            notes.push((Heat::Warm, "Memory is almost full. Closing programs will help.".into()));
        }
        for d in &s.drives {
            if d.details.health.as_ref().is_some_and(|h| h.warning) {
                notes.push((Heat::Hot, format!("{} reports a health problem. Back up your files.", drive_name(d))));
            }
            for v in d.volumes.iter().filter(|v| percent(v.used, v.total) > 90.0) {
                notes.push((
                    Heat::Warm,
                    format!("{} is almost full ({} free)", v.letter, size(v.total.saturating_sub(v.used))),
                ));
            }
        }
        if s.tick == 0 {
            ui.label("Reading your PC…");
            return;
        }
        if notes.is_empty() {
            let unknown = if s.cpu.temp.is_none() { " (processor temperature not checked)" } else { "" };
            notes.push((Heat::Good, format!("Everything looks normal{unknown}")));
        }
        for (h, t) in notes {
            ui.horizontal(|ui| {
                dot(ui, h.color());
                ui.label(bold(t, 16.0));
            });
        }
        ui.add_space(4.0);
    }
}

impl eframe::App for Monitor {
    fn clear_color(&self, _: &Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.take_new_readings();
        if self.config.check_updates && self.last_update_check.elapsed() > UPDATE_EVERY {
            self.last_update_check = std::time::Instant::now();
            check_for_updates(&ctx);
        }
        if update::status() == update::Status::Ready && !self.restarting {
            self.restarting = true;
            self.config.save();
            update::restart();
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        let pressed = self.keys.pressed.swap(0, Ordering::Relaxed);
        if pressed & KEY_VIEW != 0 {
            self.set_view(&ctx, !self.config.full);
        }
        if pressed & KEY_LOCK != 0 {
            self.set_lock(&ctx, !self.locked);
        }
        if pressed & KEY_LEVEL != 0 {
            let next = if self.config.full { self.config.level.max(1) } else { (self.config.level + 1) % 5 };
            self.set_level(&ctx, next);
        }

        let full = self.config.full;
        let level = self.config.level;
        DETAILS_SHOWN.store(full, Ordering::Relaxed);
        if !full && level == 0 {
            // A tiny window with nothing drawn. A truly hidden one would stop hearing the hotkey.
            self.fit(&ctx, vec2(16.0, 16.0));
            return;
        }
        let area = ui.max_rect();
        let slim = !full && level < 3;
        let margin = if slim { vec2(10.0, 5.0) } else { vec2(12.0, 10.0) };
        let a = (self.config.opacity * 255.0) as u8;
        ui.painter().rect_filled(area, 8.0, Color32::from_rgba_unmultiplied(BACK.r(), BACK.g(), BACK.b(), a));
        if slim {
            let grab = ui.interact(area, Id::unique("grab"), Sense::click_and_drag());
            if grab.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
            if grab.double_clicked() {
                self.set_level(&ctx, 3);
            }
        }
        let mut inside = area.shrink2(margin);
        if !full {
            // Room to measure the contents, whatever size the window has now.
            inside.max.y = inside.min.y + 4000.0;
            inside.max.x = inside.min.x + if slim { 2000.0 } else { COMPACT_WIDTH - 2.0 * margin.x };
        }
        let mut ui = ui.new_child(UiBuilder::new().max_rect(inside).layout(Layout::top_down(Align::Min)));
        let ui = &mut ui;

        if slim {
            ui.style_mut().interaction.selectable_labels = false;
            if level == 1 { self.just_fps(ui) } else { self.slim(ui) }
        } else {
            self.header(ui);
            if self.settings {
                self.settings_panel(ui);
            }
            self.update_button(ui);
            self.setup_help(ui);
        }
        if full {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.full(ui));
            self.resize_grip(ui, area);
        } else if self.config.full || self.config.level != level {
            ctx.request_repaint(); // changed just now, so measure on the next pass
        } else {
            if !slim {
                self.compact(ui, level == 4);
            }
            let used = ui.min_rect().max - area.min + margin;
            self.fit(&ctx, if slim { used } else { vec2(COMPACT_WIDTH, used.y) });
        }

        let placed = ctx.input(|i| (i.viewport().outer_rect, i.viewport().minimized, i.pointer.any_down()));
        if let (Some(r), false) = (placed.0, placed.1.unwrap_or(false)) {
            self.config.pos = Some([r.left() * self.config.zoom, r.top() * self.config.zoom]);
        }
        if !placed.2 && self.config != self.saved {
            self.config.save();
            self.saved = self.config.clone();
        }
    }
}

impl Monitor {
    /// Resizes the window to what the overlay shows.
    fn fit(&mut self, ctx: &Context, size: Vec2) {
        if (size - self.fitted).abs().max_elem() > 1.0 {
            self.fitted = size;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        }
    }

    fn resize_grip(&mut self, ui: &mut Ui, area: Rect) {
        let r = Rect::from_min_max(area.max - vec2(18.0, 18.0), area.max);
        let grip = ui.interact(r, Id::unique("grip"), Sense::drag()).on_hover_cursor(CursorIcon::ResizeNwSe);
        if grip.drag_started() {
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(ResizeDirection::SouthEast));
        }
        for i in [5.0, 10.0] {
            ui.painter()
                .line_segment([r.max - vec2(i + 3.0, 4.0), r.max - vec2(4.0, i + 3.0)], Stroke::new(1.5, MUTED));
        }
        if area.width() > 420.0 {
            self.config.full_size = area.size().into();
        }
    }
}

// ---- What counts as warm or hot ----

#[derive(Clone, Copy, PartialEq, Debug)]
enum Heat {
    Good,
    Warm,
    Hot,
}

impl Heat {
    fn at(t: f32, warm: f32, hot: f32) -> Self {
        if t >= hot {
            Heat::Hot
        } else if t >= warm {
            Heat::Warm
        } else {
            Heat::Good
        }
    }
    fn word(self) -> &'static str {
        match self {
            Heat::Good => "Good",
            Heat::Warm => "Warm",
            Heat::Hot => "Too hot",
        }
    }
    fn color(self) -> Color32 {
        match self {
            Heat::Good => GOOD,
            Heat::Warm => WARN,
            Heat::Hot => BAD,
        }
    }
}

fn cpu_heat(t: f32) -> Heat {
    Heat::at(t, 80.0, 90.0)
}
fn gpu_heat(t: f32) -> Heat {
    Heat::at(t, 78.0, 86.0)
}
fn drive_heat(t: f32) -> Heat {
    Heat::at(t, 65.0, 75.0)
}

// ---- Drawing helpers ----

fn bold_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}
fn bold(t: impl Into<String>, size: f32) -> RichText {
    RichText::new(t).font(bold_font(size))
}
fn small(t: impl Into<String>) -> RichText {
    RichText::new(t).size(13.0).color(MUTED)
}

/// Sets the look once. Flat colours only: no shadows, blur or animation, so drawing stays cheap.
fn style(ctx: &Context) {
    ctx.all_styles_mut(|s| {
        s.animation_time = 0.0;
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(8.0, 4.0);
        s.text_styles.insert(TextStyle::Body, FontId::proportional(15.0));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(15.0));
        let v = &mut s.visuals;
        v.override_text_color = Some(TEXT);
        v.popup_shadow = Shadow::NONE;
        v.window_shadow = Shadow::NONE;
        v.selection.bg_fill = BUTTON;
        v.widgets.inactive.bg_fill = TRACK; // checkbox and slider
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(120, 120, 114));
        for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] {
            w.corner_radius = 6.into();
            w.expansion = 0.0;
        }
    });
}

fn divider(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, TRACK);
}

/// A full-width button for something the user should do.
fn action(ui: &mut Ui, text: &str, tip: &str) -> bool {
    let b = Button::new(bold(text, 14.0)).fill(BUTTON).min_size(vec2(ui.available_width(), 30.0));
    ui.add(b).on_hover_text(tip).clicked()
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    Frame::new().fill(CARD).corner_radius(8).inner_margin(14).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    ui.add_space(2.0);
}

fn heading(ui: &mut Ui, name: &str) {
    ui.label(bold(name, 17.0));
}

/// Card heading: the name and model on the left, the numbers that matter on the right.
fn title(ui: &mut Ui, name: &str, about: &str, value: &str, heat: Option<(String, Heat)>) {
    ui.horizontal(|ui| {
        heading(ui, name);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some((t, h)) = heat {
                ui.label(bold(t, 20.0));
                dot(ui, h.color()).on_hover_text(h.word());
                ui.add_space(4.0);
            }
            ui.label(bold(value, 20.0));
        });
    });
    if !about.is_empty() {
        ui.add(Label::new(small(about)).truncate());
    }
}

fn dot(ui: &mut Ui, color: Color32) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 4.5, color);
    resp
}

fn paint_bar(ui: &Ui, r: Rect, percent: f32, color: Color32) {
    let round = r.height() / 2.0;
    ui.painter().rect_filled(r, round, TRACK);
    let w = r.width() * (percent / 100.0).clamp(0.0, 1.0);
    if w >= 1.0 {
        ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(w, r.height())), round, color);
    }
}

/// Where the "in use" column of the overlay ends. Temperatures sit to the right of it.
const USE_COLUMN: f32 = 76.0;

fn column_names(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 13.0), Sense::hover());
    let f = FontId::proportional(12.5);
    let y = r.center().y;
    ui.painter().text(pos2(r.right() - USE_COLUMN, y), Align2::RIGHT_CENTER, "In use", f.clone(), MUTED);
    ui.painter().text(pos2(r.right(), y), Align2::RIGHT_CENTER, "Temp", f, MUTED);
}

/// One overlay line: name and a short note, how busy it is, its temperature, and a bar underneath.
fn row(ui: &mut Ui, name: &str, note: &str, percent: f32, heat: Option<(String, Heat)>, warn: bool) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 31.0), Sense::hover());
    let y = r.top() + 11.0;
    let p = ui.painter();
    let n = p.text(pos2(r.left(), y), Align2::LEFT_CENTER, name, FontId::proportional(16.0), TEXT);
    p.text(pos2(n.right() + 8.0, y + 1.0), Align2::LEFT_CENTER, note, FontId::proportional(12.5), MUTED);
    let value = format!("{percent:.0}%");
    p.text(pos2(r.right() - USE_COLUMN, y), Align2::RIGHT_CENTER, value, bold_font(17.0), TEXT);
    if let Some((t, h)) = heat {
        let t = p.text(pos2(r.right(), y), Align2::RIGHT_CENTER, t, bold_font(17.0), TEXT);
        p.circle_filled(pos2(t.left() - 9.0, y + 1.0), 4.0, h.color());
        resp.on_hover_text(format!("Temperature: {}", h.word()));
    }
    let bar = Rect::from_min_size(pos2(r.left(), r.bottom() - 5.0), vec2(r.width(), 4.0));
    paint_bar(ui, bar, percent, if warn { WARN } else { BLUE });
}

/// How busy each processor thread is, in two columns.
fn threads(ui: &mut Ui, all: &[(f32, f32)]) {
    let half = all.len().div_ceil(2);
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), half as f32 * 18.0), Sense::hover());
    let width = (area.width() - 20.0) / 2.0;
    let f = FontId::proportional(13.0);
    for (i, (usage, _)) in all.iter().enumerate() {
        let x = area.left() + (i / half) as f32 * (width + 20.0);
        let y = area.top() + (i % half) as f32 * 18.0 + 9.0;
        let p = ui.painter();
        p.text(pos2(x, y), Align2::LEFT_CENTER, i + 1, f.clone(), MUTED);
        p.text(pos2(x + width, y), Align2::RIGHT_CENTER, format!("{usage:.0}%"), f.clone(), TEXT);
        paint_bar(ui, Rect::from_x_y_ranges(x + 22.0..=x + width - 40.0, y - 2.5..=y + 2.5), *usage, BLUE);
    }
}

fn meter(ui: &mut Ui, name: &str, percent: f32, value: &str, warn: bool) {
    ui.horizontal(|ui| {
        ui.label(name);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(value));
    });
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    paint_bar(ui, r, percent, if warn { WARN } else { BLUE });
    ui.add_space(2.0);
}

/// One fact per line: what it is on the left, its value lined up on the right.
fn facts(ui: &mut Ui, rows: &[(&str, String)]) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        for (name, value) in rows {
            ui.horizontal(|ui| {
                ui.label(RichText::new(*name).color(MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.add(Label::new(value).truncate()));
            });
        }
    });
}

/// The last two minutes of one reading. Point at it to see a past value.
fn chart(ui: &mut Ui, data: &VecDeque<f32>, max: f32, unit: &str) {
    let (area, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
    ui.painter().rect_filled(area, 4.0, BACK);
    let r = area.shrink2(vec2(4.0, 5.0));
    let p = ui.painter_at(area);
    let step = r.width() / (HISTORY - 1) as f32;
    let at = |i: usize| {
        let x = r.right() - (data.len() - 1 - i) as f32 * step;
        pos2(x, r.bottom() - (data[i] / max).clamp(0.0, 1.0) * r.height())
    };
    if data.len() < HISTORY / 2 {
        p.text(r.left_top(), Align2::LEFT_TOP, "Last 2 minutes", FontId::proportional(12.0), MUTED);
    }
    if data.len() > 1 {
        p.add(Shape::line((0..data.len()).map(at).collect(), Stroke::new(2.0, BLUE)));
    }
    if let Some(m) = resp.hover_pos() {
        let ago = ((r.right() - m.x) / step).round().max(0.0) as usize;
        if ago < data.len() {
            let i = data.len() - 1 - ago;
            p.vline(at(i).x, r.y_range(), Stroke::new(1.0, MUTED));
            p.circle_filled(at(i), 4.0, BLUE);
            resp.on_hover_text_at_pointer(format!("{:.0}{unit}, {ago} seconds ago", data[i]));
        }
    }
}

// ---- Plain-language numbers ----

fn number_if_many(i: usize, count: usize) -> String {
    if count > 1 { format!(" {}", i + 1) } else { String::new() }
}
fn used_of(used: u64, total: u64) -> String {
    format!("{} of {}", gb(used), gb_unit(total))
}
fn drive_name(d: &Drive) -> String {
    if d.volumes.is_empty() {
        format!("Drive {}", d.index)
    } else {
        format!("Drive {}", d.volumes.iter().map(|v| v.letter.as_str()).collect::<Vec<_>>().join(" "))
    }
}
fn percent(used: u64, total: u64) -> f32 {
    if total == 0 { 0.0 } else { used as f32 / total as f32 * 100.0 }
}
fn gb(b: u64) -> String {
    format!("{:.1}", b as f64 / (1u64 << 30) as f64)
}
fn gb_unit(b: u64) -> String {
    format!("{} GB", gb(b))
}
fn ghz(mhz: f32) -> String {
    format!("{:.2} GHz", mhz / 1000.0)
}
fn size(b: u64) -> String {
    let g = b as f64 / (1u64 << 30) as f64;
    if g >= 1024.0 {
        format!("{:.2} TB", g / 1024.0)
    } else if g >= 1.0 {
        format!("{g:.1} GB")
    } else {
        format!("{:.0} MB", g * 1024.0)
    }
}
fn speed(bytes: f64) -> String {
    let m = bytes / (1 << 20) as f64;
    if m >= 1024.0 { format!("{:.1} GB/s", m / 1024.0) } else { format!("{m:.1} MB/s") }
}
fn bits(bytes: f64) -> String {
    format!("{:.1} Mbps", bytes * 8.0 / 1e6)
}
fn number(v: f64) -> String {
    if v.abs() >= 100.0 || v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v:.2}") }
}
