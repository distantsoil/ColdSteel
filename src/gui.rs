//! Native desktop window. Temporary web panel stays for development only.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use crate::app::{App, AppSnapshot};
use crate::config::{DialMode, CHANNELS};
use crate::mixer;
use crate::player;
use crate::presets;
use crate::profiles::{self, Profile, ProfileDevice};
use crate::protocol::{
    BT_CALL_LABELS, DIM_LABELS, EQ_PRESET_LABELS, NOISE_MODES, SIDETONE_LABELS,
};
use crate::replay::{self, ReplayStatus};
use crate::sonar::{self, ChannelFx, EqFilter, FilterType};
use crate::update::{self, ReleaseInfo};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn FreeConsole() -> i32;
}

const BG_CANVAS: Color32 = Color32::from_rgb(17, 20, 25);
const BG_SIDEBAR: Color32 = Color32::from_rgb(21, 25, 32);
const BG_SURFACE: Color32 = Color32::from_rgb(27, 32, 40);
const BG_ELEVATED: Color32 = Color32::from_rgb(35, 41, 51);
const BG_HOVER: Color32 = Color32::from_rgb(44, 52, 66);
const BG_RECESSED: Color32 = Color32::from_rgb(16, 19, 24);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(38, 45, 56);
const BORDER_CONTROL: Color32 = Color32::from_rgb(54, 63, 78);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(238, 241, 246);
const TEXT_MUTED: Color32 = Color32::from_rgb(148, 155, 166);
const ACCENT: Color32 = Color32::from_rgb(255, 77, 0);
const ACCENT_TINT: Color32 = Color32::from_rgb(51, 27, 18);
const ACCENT_INK: Color32 = Color32::from_rgb(17, 20, 25);
const ACCENT_TEXT: Color32 = Color32::from_rgb(255, 212, 188);
const GOOD: Color32 = Color32::from_rgb(61, 220, 132);
const BAD: Color32 = Color32::from_rgb(242, 116, 116);
const WARN: Color32 = Color32::from_rgb(245, 166, 35);
const EQ_STACK_WARNING: &str = "Software EQ and headset hardware EQ are both active. They stack; set hardware EQ to Flat for predictable tuning.";
const DANGER_BG: Color32 = Color32::from_rgb(59, 26, 30);
const DANGER_STROKE: Color32 = Color32::from_rgb(224, 82, 82);
const CH_MASTER: Color32 = Color32::from_rgb(230, 236, 245);
const CH_GAME: Color32 = Color32::from_rgb(46, 212, 159);
const CH_CHAT: Color32 = Color32::from_rgb(77, 166, 255);
const CH_MEDIA: Color32 = Color32::from_rgb(232, 93, 180);
const CH_AUX: Color32 = Color32::from_rgb(168, 120, 235);
const CH_MIC: Color32 = Color32::from_rgb(245, 166, 35);
const EQ_FREQS: [&str; 10] = [
    "32", "64", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
];
const ICON_PNG: &[u8] = include_bytes!("../assets/linux/coldsteel-256.png");
const GITHUB_URL: &str = "https://github.com/distantsoil/ColdSteel";
const KOFI_URL: &str = "https://ko-fi.com/distantsoil";
const STRIPE_URL: &str = "https://donate.stripe.com/00wfZg3Hhgk3bV5eFw3Je00";

pub fn run(tray: bool) -> Result<(), String> {
    #[cfg(windows)]
    unsafe {
        // Launched from Explorer/autostart the process is console-subsystem;
        // detach so no black console window sits behind the GUI.
        let _ = FreeConsole();
    }
    let desktop_cfg = crate::desktop::load_config();
    #[cfg(target_os = "linux")]
    let start_hidden = tray && desktop_cfg.tray_enabled;
    #[cfg(not(target_os = "linux"))]
    let start_hidden = {
        let _ = tray;
        false
    };
    let allow_close = Arc::new(AtomicBool::new(false));
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([1180.0, 760.0])
        .with_app_id("coldsteel")
        .with_visible(!start_hidden);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(ICON_PNG) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "ColdSteel",
        options,
        Box::new(move |cc| {
            apply_theme(&cc.egui_ctx);
            Ok(Box::new(Gui::new(
                &cc.egui_ctx,
                desktop_cfg,
                allow_close,
                start_hidden,
            )))
        }),
    )
    .map_err(|e| e.to_string())
}

fn load_icon(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG).ok()?;
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    Some(ctx.load_texture("coldsteel-icon", image, egui::TextureOptions::LINEAR))
}

fn apply_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_SURFACE;
    visuals.extreme_bg_color = BG_RECESSED;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.weak_text_color = Some(TEXT_MUTED);
    visuals.hyperlink_color = ACCENT;
    visuals.error_fg_color = BAD;
    visuals.warn_fg_color = ACCENT;
    visuals.selection.bg_fill = ACCENT_TINT;
    visuals.selection.stroke = egui::Stroke::new(1.0, ACCENT_TEXT);
    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.weak_bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.inactive.bg_fill = BG_RECESSED;
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, BORDER_CONTROL);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, BORDER_CONTROL);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.active.bg_fill = ACCENT_TINT;
    visuals.widgets.active.weak_bg_fill = ACCENT_TINT;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, ACCENT);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, ACCENT_TEXT);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);
    visuals.widgets.open.bg_fill = BG_SURFACE;
    visuals.widgets.open.weak_bg_fill = BG_SURFACE;
    visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0, BORDER_CONTROL);
    visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.open.corner_radius = egui::CornerRadius::same(6);
    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.interact_size = egui::vec2(40.0, 28.0);
        style.spacing.combo_width = 140.0;
        let _ = style
            .text_styles
            .insert(egui::TextStyle::Small, egui::FontId::proportional(11.0));
        let _ = style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(13.0));
        let _ = style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(13.0));
        let _ = style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(22.0));
        let _ = style.text_styles.insert(
            egui::TextStyle::Monospace,
            egui::FontId::monospace(13.0),
        );
    });
    ctx.set_theme(egui::Theme::Dark);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Engine,
    Sonar,
    Replay,
    Profiles,
    Setups,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EngineTab {
    Audio,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSection {
    General,
    Desktop,
    Devices,
    About,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SonarTab {
    Mixer,
    Game,
    Chat,
    Media,
    Aux,
    Mic,
}

impl SonarTab {
    fn channel(self) -> Option<&'static str> {
        match self {
            Self::Mixer => None,
            Self::Game => Some("game"),
            Self::Chat => Some("chat"),
            Self::Media => Some("media"),
            Self::Aux => Some("aux"),
            Self::Mic => Some("mic"),
        }
    }
}

type DeviceReply = Box<dyn FnOnce(&mut Gui) + Send>;
type DeviceJob = Box<dyn FnOnce(&mut App, mpsc::Sender<DeviceReply>) + Send>;

struct DeviceWorker {
    jobs: Option<mpsc::Sender<DeviceJob>>,
    replies: Receiver<DeviceReply>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DeviceWorker {
    fn spawn() -> Self {
        let (jobs, job_rx) = mpsc::channel::<DeviceJob>();
        let (reply_tx, replies) = mpsc::channel::<DeviceReply>();
        let thread = std::thread::Builder::new()
            .name("coldsteel-device-worker".into())
            .spawn(move || {
                let mut app = App::new();
                while let Ok(job) = job_rx.recv() {
                    job(&mut app, reply_tx.clone());
                }
            })
            .ok();
        Self {
            jobs: Some(jobs),
            replies,
            thread,
        }
    }

    fn enqueue(&self, job: DeviceJob) -> bool {
        self.jobs
            .as_ref()
            .map(|jobs| jobs.send(job).is_ok())
            .unwrap_or(false)
    }

    fn try_recv(&self) -> Option<DeviceReply> {
        self.replies.try_recv().ok()
    }
}

impl Drop for DeviceWorker {
    fn drop(&mut self) {
        // Close the queue and let queued HID writes finish before exit.
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn library_preset_names(lib: &presets::PresetLibrary, channel: &str) -> Vec<String> {
    let mut names: Vec<String> = sonar::preset_names(channel)
        .into_iter()
        .map(String::from)
        .collect();
    if let Some(map) = lib.channel(channel) {
        for name in map.keys() {
            if !names.iter().any(|n| n == name) {
                names.push(name.clone());
            }
        }
    }
    names
}

fn library_has_user_preset(lib: &presets::PresetLibrary, channel: &str, name: &str) -> bool {
    if presets::is_builtin_preset(channel, name) {
        return false;
    }
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    lib.channel(channel).map_or(false, |map| map.contains_key(name))
}

struct Gui {
    app: App,
    snap: AppSnapshot,
    snap_rx: Receiver<AppSnapshot>,
    device_worker: DeviceWorker,
    pending_device_jobs: usize,
    device_sync_guard: Option<Instant>,
    last_refresh: Instant,
    last_replay_refresh: Instant,
    #[cfg(target_os = "linux")]
    last_tray_refresh: Instant,
    presets_cache: Option<(Option<std::time::SystemTime>, presets::PresetLibrary)>,
    message: String,
    page: Page,
    engine_tab: EngineTab,
    sonar_tab: SonarTab,
    sonar_edit: Option<ChannelFx>,
    // Cached headset values; synchronized from device readback (0x20) when not editing.
    volume_percent: u8,
    sidetone: u8,
    mic_gain: u8,
    high_gain: bool,
    eq_preset: u8,
    eq_bands: [f64; 10],
    sidetone_sent: bool,
    mic_gain_sent: bool,
    eq_sent: bool,
    oled_text: String,
    oled_scale: u32,
    oled_invert: bool,
    oled_brightness: u8,
    led_brightness: u8,
    auto_off: u8,
    oled_dim: u8,
    homescreen_simple: bool,
    bluetooth_default: bool,
    bluetooth_call: u8,
    wireless_range: bool,
    selected_config: String,
    engine_editing: bool,
    chatmix_reporting: bool,
    sonar_icon: bool,
    profile_name: String,
    profile_description: String,
    profile_match: String,
    profile_overwrite: bool,
    editing_profile: Option<String>,
    include_device: bool,
    running_apps: Vec<String>,
    last_app_scan: Instant,
    last_active_profile: Option<String>,
    import_path: String,
    import_overwrite: bool,
    profiles_channel: String,
    preset_selected: String,
    preset_draft: ChannelFx,
    preset_dirty: bool,
    preset_filter: usize,
    preset_name: String,
    preset_overwrite: bool,
    preset_rename: String,
    preset_delete_confirm: bool,
    preset_import_path: String,
    preset_import_overwrite: bool,
    preset_creating: bool,
    preset_row_delete: Option<String>,
    icon: Option<egui::TextureHandle>,
    master_restore: u8,
    channel_restore: [i32; 4],
    mic_restore: u8,
    drag_master: Option<u8>,
    drag_channel: [Option<i32>; 4],
    drag_mic: Option<u8>,
    meters: crate::meters::Meters,
    meter_display: [f32; 5],
    toast: Option<(String, Instant)>,
    last_channel_mute: [bool; 4],
    last_master_mute: bool,
    last_mic_mute: bool,
    last_hw_mic_mute: Option<bool>,
    last_noise_control: Option<u8>,
    anc_guard: Option<Instant>,
    selected_filter: usize,
    settings_section: SettingsSection,
    desktop_cfg: crate::desktop::DesktopConfig,
    allow_close: Arc<AtomicBool>,
    pending_hide: bool,
    #[cfg(target_os = "linux")]
    tray_handle: Option<crate::tray::TrayHandle>,
    gamesense_handle: Option<crate::gamesense::GameSenseHandle>,
    gamesense_error: Option<String>,
    gamesense_port_text: String,
    detected_devices: Vec<crate::devices::SteelSeriesDevice>,
    last_device_scan: Instant,
    confirm_delete: Option<String>,
    shown_message: String,
    replay: ReplayStatus,
    replay_start_error: Option<String>,
    replay_seconds: u32,
    replay_post_seconds: u32,
    replay_fps: u32,
    replay_audio: bool,
    replay_dir: String,
    replay_clips: Vec<replay::SavedClip>,
    player: Option<player::Player>,
    player_texture: Option<egui::TextureHandle>,
    player_clip: Option<PathBuf>,
    player_pos: f64,
    player_audio: bool,
    player_error: Option<String>,
    player_frame_size: [usize; 2],
    player_scrubbing: bool,
    update_status: String,
    update_release: Option<ReleaseInfo>,
    update_rx: Option<Receiver<Result<UpdateEvent, String>>>,
}

enum UpdateEvent {
    Checked(ReleaseInfo),
    Installed(String),
}

struct StreamDrag {
    index: u32,
    name: String,
    app_key: Option<String>,
}

fn anc_label(mode: &str) -> &'static str {
    match mode {
        "anc" => "ANC on",
        "transparency" => "Transparency",
        _ => "ANC off",
    }
}

fn replay_status() -> ReplayStatus {
    #[cfg(target_os = "linux")]
    {
        replay::status()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut status = replay::status();
        status.available = false;
        status.running = false;
        status.ready = false;
        status.error = Some(
            "Instant replay is only available on Linux with gpu-screen-recorder.".into(),
        );
        status
    }
}

fn mixer_unavailable_message(error: Option<&str>) -> String {
    #[cfg(target_os = "linux")]
    {
        error
            .unwrap_or("PipeWire mixer status unavailable")
            .to_string()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = error;
        "The PipeWire audio mixer is only available on Linux.".into()
    }
}

impl Gui {
    fn new(
        ctx: &egui::Context,
        mut desktop_cfg: crate::desktop::DesktopConfig,
        allow_close: Arc<AtomicBool>,
        start_hidden: bool,
    ) -> Self {
        desktop_cfg.autostart_enabled = crate::desktop::autostart_is_enabled();
        let mut app = App::new();
        let snap = app.snapshot();
        let initial_active_profile = snap.active_profile.clone();
        let replay_cfg = replay::load_config();
        let gamesense_port_text = desktop_cfg.gamesense_port.to_string();
        let chatmix_reporting = desktop_cfg.chatmix_reporting;
        let sonar_icon = desktop_cfg.sonar_icon;
        let (snap_tx, snap_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut app = App::new();
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let snapshot = app.snapshot();
                if snap_tx.send(snapshot).is_err() {
                    break;
                }
            }
        });
        let mut gui = Self {
            app,
            snap,
            snap_rx,
            device_worker: DeviceWorker::spawn(),
            pending_device_jobs: 0,
            device_sync_guard: None,
            last_refresh: Instant::now(),
            last_replay_refresh: Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now),
            #[cfg(target_os = "linux")]
            last_tray_refresh: Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now),
            presets_cache: None,
            message: String::new(),
            page: Page::Home,
            engine_tab: EngineTab::Audio,
            sonar_tab: SonarTab::Mixer,
            sonar_edit: None,
            volume_percent: 80,
            sidetone: 0,
            mic_gain: 5,
            high_gain: true,
            eq_preset: 4,
            eq_bands: [0.0; 10],
            sidetone_sent: false,
            mic_gain_sent: false,
            eq_sent: false,
            oled_text: "COLDSTEEL".into(),
            oled_scale: 2,
            oled_invert: false,
            oled_brightness: 7,
            led_brightness: 7,
            auto_off: 5,
            oled_dim: 2,
            homescreen_simple: false,
            bluetooth_default: false,
            bluetooth_call: 0,
            wireless_range: true,
            selected_config: "default".into(),
            engine_editing: false,
            chatmix_reporting,
            sonar_icon,
            profile_name: String::new(),
            profile_description: String::new(),
            profile_match: String::new(),
            profile_overwrite: false,
            editing_profile: None,
            include_device: false,
            running_apps: Vec::new(),
            last_app_scan: Instant::now(),
            last_active_profile: initial_active_profile,
            import_path: String::new(),
            import_overwrite: false,
            profiles_channel: "game".into(),
            preset_selected: "Flat".into(),
            preset_draft: ChannelFx::flat(),
            preset_dirty: false,
            preset_filter: 0,
            preset_name: String::new(),
            preset_overwrite: false,
            preset_rename: String::new(),
            preset_delete_confirm: false,
            preset_import_path: String::new(),
            preset_import_overwrite: false,
            preset_creating: false,
            preset_row_delete: None,
            icon: load_icon(ctx),
            master_restore: 80,
            channel_restore: [100; 4],
            mic_restore: 100,
            drag_master: None,
            drag_channel: [None; 4],
            drag_mic: None,
            meters: crate::meters::Meters::spawn(),
            meter_display: [0.0; 5],
            toast: None,
            last_channel_mute: [false; 4],
            last_master_mute: false,
            last_mic_mute: false,
            last_hw_mic_mute: None,
            last_noise_control: None,
            anc_guard: None,
            selected_filter: 0,
            settings_section: SettingsSection::General,
            desktop_cfg,
            allow_close,
            pending_hide: start_hidden,
            #[cfg(target_os = "linux")]
            tray_handle: None,
            gamesense_handle: None,
            gamesense_error: None,
            gamesense_port_text,
            detected_devices: Vec::new(),
            last_device_scan: Instant::now(),
            confirm_delete: None,
            shown_message: String::new(),
            replay: replay_status(),
            replay_start_error: None,
            replay_seconds: replay_cfg.seconds,
            replay_post_seconds: replay_cfg.post_seconds,
            replay_fps: replay_cfg.fps,
            replay_audio: replay_cfg.audio,
            replay_dir: replay_cfg.dir.clone().unwrap_or_default(),
            replay_clips: Vec::new(),
            player: None,
            player_texture: None,
            player_clip: None,
            player_pos: 0.0,
            player_audio: true,
            player_error: None,
            player_frame_size: [0, 0],
            player_scrubbing: false,
            update_status: String::new(),
            update_release: None,
            update_rx: None,
        };
        #[cfg(target_os = "linux")]
        if gui.replay.enabled && !gui.replay.running {
            let error = replay::start().err();
            gui.replay = replay_status();
            if let Some(e) = error {
                gui.replay.error = Some(e.clone());
                gui.replay_start_error = Some(e);
            }
        }
        gui.sync_engine_from_device();
        gui.remember_mute_state();
        gui.load_current_channel_preset();
        if let Ok(page) = std::env::var("COLDSTEEL_GUI_PAGE") {
            match page.as_str() {
                "engine" => gui.page = Page::Engine,
                "replay" => gui.page = Page::Replay,
                "profiles" => gui.page = Page::Profiles,
                "setups" => gui.page = Page::Setups,
                "audio" | "sonar" => {
                    gui.page = Page::Sonar;
                    gui.sonar_tab = SonarTab::Mixer;
                }
                "game" => {
                    gui.page = Page::Sonar;
                    gui.sonar_tab = SonarTab::Game;
                }
                "chat" => {
                    gui.page = Page::Sonar;
                    gui.sonar_tab = SonarTab::Chat;
                }
                "media" => {
                    gui.page = Page::Sonar;
                    gui.sonar_tab = SonarTab::Media;
                }
                "settings" | "about" | "desktop" | "devices" => {
                    gui.page = Page::Settings;
                    gui.settings_section = match page.as_str() {
                        "about" => SettingsSection::About,
                        "desktop" => SettingsSection::Desktop,
                        "devices" => SettingsSection::Devices,
                        _ => SettingsSection::General,
                    };
                }
                _ => {}
            }
        }
        #[cfg(target_os = "linux")]
        if gui.desktop_cfg.tray_enabled {
            match crate::tray::TrayHandle::start(ctx.clone(), gui.allow_close.clone()) {
                Ok(handle) => gui.tray_handle = Some(handle),
                Err(e) => {
                    gui.message = e;
                    gui.pending_hide = false;
                    crate::tray::show_main_window(ctx);
                }
            }
        }
        if gui.desktop_cfg.gamesense_enabled {
            match crate::gamesense::spawn(gui.desktop_cfg.gamesense_port) {
                Ok(handle) => gui.gamesense_handle = Some(handle),
                Err(e) => gui.gamesense_error = Some(e),
            }
        }
        gui.detected_devices = crate::devices::detect();
        gui
    }

    fn tray_active(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.tray_handle.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    fn hide_main_window(&self, ctx: &egui::Context) {
        #[cfg(target_os = "linux")]
        if self.pending_hide {
            crate::tray::hide_main_window_startup(ctx);
        } else {
            crate::tray::hide_main_window(ctx);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = ctx;
        }
    }

    fn replay_controls_enabled(&self) -> bool {
        // Preserve Linux's ability to edit replay settings before the backend is installed.
        cfg!(target_os = "linux") || self.replay.available
    }

    fn refresh(&mut self) {
        if self.pull_snapshot() {
            self.sync_engine_from_device();
            self.watch_mute_toasts();
            self.watch_setup_toast();
        }
        self.last_refresh = Instant::now();
        if self.last_replay_refresh.elapsed() >= Duration::from_secs(1) {
            self.last_replay_refresh = Instant::now();
            self.replay = replay_status();
            if self.replay.error.is_none() && !self.replay.running {
                self.replay.error = self.replay_start_error.clone();
            }
            if self.page == Page::Replay {
                self.replay_clips = replay::list_clips();
            }
        }
        self.poll_update();
        #[cfg(target_os = "linux")]
        if self.last_tray_refresh.elapsed() >= Duration::from_secs(1) {
            self.last_tray_refresh = Instant::now();
            if let Some(handle) = &self.tray_handle {
                handle.refresh();
            }
        }
        if self.page == Page::Settings
            && self.settings_section == SettingsSection::Devices
            && self.last_device_scan.elapsed() >= Duration::from_secs(2)
        {
            self.detected_devices = crate::devices::detect();
            self.last_device_scan = Instant::now();
        }
    }

    fn pull_snapshot(&mut self) -> bool {
        let mut latest = None;
        loop {
            match self.snap_rx.try_recv() {
                Ok(snapshot) => latest = Some(snapshot),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if let Some(snapshot) = latest {
            self.snap = snapshot;
            true
        } else {
            false
        }
    }

    fn poll_update(&mut self) {
        let Some(rx) = &self.update_rx else { return };
        match rx.try_recv() {
            Ok(Ok(UpdateEvent::Checked(release))) => {
                self.update_status = if release.newer {
                    format!("Update {} is available", release.version)
                } else {
                    format!("ColdSteel {} is current", update::current_version())
                };
                self.update_release = Some(release);
                self.update_rx = None;
            }
            Ok(Ok(UpdateEvent::Installed(message))) => {
                self.update_status = message;
                self.update_rx = None;
            }
            Ok(Err(e)) => {
                self.update_status = e;
                self.update_rx = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.update_status = "update check stopped".into();
                self.update_rx = None;
            }
        }
    }

    fn start_update_check(&mut self) {
        if self.update_rx.is_some() {
            return;
        }
        self.update_status = "Checking GitHub releases…".into();
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(update::check().map(UpdateEvent::Checked));
        });
    }

    fn start_update_install(&mut self) {
        let Some(release) = self.update_release.clone() else {
            self.update_status = "Check for updates first".into();
            return;
        };
        if self.update_rx.is_some() {
            return;
        }
        self.update_status = format!("Installing {}…", release.version);
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(update::install(&release).map(UpdateEvent::Installed));
        });
    }

    fn remember_mute_state(&mut self) {
        for (i, _) in CHANNELS.iter().enumerate() {
            self.last_channel_mute[i] = self.channel_volume(i) == 0;
        }
        self.last_master_mute = self.master_volume() == 0;
        self.last_mic_mute = self.mic_volume() == 0;
        self.last_hw_mic_mute = self.snap.device.status.map(|s| s.mic_muted);
    }

    fn watch_mute_toasts(&mut self) {
        for (i, channel) in CHANNELS.iter().enumerate() {
            let muted = self.channel_volume(i) == 0;
            if muted != self.last_channel_mute[i] {
                self.push_toast(if muted {
                    format!("{} muted", channel_title(channel))
                } else {
                    format!("{} unmuted", channel_title(channel))
                });
                self.last_channel_mute[i] = muted;
            }
        }
        let master_mute = self.master_volume() == 0;
        if master_mute != self.last_master_mute {
            self.push_toast(if master_mute {
                "Master muted".into()
            } else {
                "Master unmuted".into()
            });
            self.last_master_mute = master_mute;
        }
        let mic_mute = self.mic_volume() == 0;
        if mic_mute != self.last_mic_mute {
            self.push_toast(if mic_mute {
                "Microphone muted".into()
            } else {
                "Microphone unmuted".into()
            });
            self.last_mic_mute = mic_mute;
        }
        if let Some(hw) = self.snap.device.status.map(|s| s.mic_muted) {
            if self.last_hw_mic_mute != Some(hw) {
                if self.last_hw_mic_mute.is_some() {
                    self.push_toast(if hw {
                        "Headset microphone muted".into()
                    } else {
                        "Headset microphone unmuted".into()
                    });
                }
                self.last_hw_mic_mute = Some(hw);
            }
        }
        if let Some(noise) = self.snap.device.status.map(|s| s.noise_control) {
            if self.pending_device_jobs > 0
                || self
                    .anc_guard
                    .map(|t| t.elapsed() < Duration::from_secs(3))
                    .unwrap_or(false)
            {
                // Ignore snapshots taken before a GUI ANC write lands.
            } else {
                self.anc_guard = None;
                if self.last_noise_control != Some(noise) {
                    if self.last_noise_control.is_some() {
                        let label = NOISE_MODES
                            .get(noise as usize)
                            .copied()
                            .map(anc_label)
                            .unwrap_or("ANC off");
                        self.notify_anc(label);
                    }
                    self.last_noise_control = Some(noise);
                }
            }
        }
    }

    fn watch_setup_toast(&mut self) {
        let active = self.snap.active_profile.clone();
        if self.last_active_profile == active {
            return;
        }
        match &active {
            Some(slug) => {
                let name = self
                    .snap
                    .profiles
                    .iter()
                    .find(|(s, _)| s == slug)
                    .map(|(_, profile)| profile.name.clone())
                    .unwrap_or_else(|| slug.clone());
                self.push_toast(format!("Switched to setup: {name}"));
            }
            None => self.push_toast("Back to your previous levels".into()),
        }
        self.last_active_profile = active;
    }

    fn push_toast(&mut self, text: String) {
        self.push_toast_for(text, 4);
    }

    fn push_toast_for(&mut self, text: String, secs: u64) {
        self.shown_message = text.clone();
        self.message = text.clone();
        self.toast = Some((text, Instant::now() + Duration::from_secs(secs)));
    }

    fn notify_anc(&mut self, label: &str) {
        #[cfg(target_os = "linux")]
        {
            let spawned = std::process::Command::new("notify-send")
                .args([
                    "-a",
                    "ColdSteel",
                    "-u",
                    "low",
                    "-t",
                    "2500",
                    "-i",
                    "coldsteel",
                    "-h",
                    "string:desktop-entry:coldsteel",
                    label,
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            if let Ok(mut child) = spawned {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                self.shown_message = label.to_string();
                self.message = label.to_string();
                return;
            }
        }
        self.push_toast(label.to_string());
    }

    fn show_toast(&mut self, ctx: &egui::Context) {
        let Some((text, until)) = self.toast.clone() else {
            return;
        };
        if Instant::now() >= until {
            self.toast = None;
            return;
        }
        egui::Area::new(egui::Id::unique("coldsteel-toast"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-20.0, 88.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let response = egui::Frame::new()
                    .fill(Color32::from_rgb(11, 12, 14))
                    .stroke(egui::Stroke::new(1.0, Color32::from_rgb(48, 52, 60)))
                    .inner_margin(egui::Margin {
                        left: 28,
                        right: 20,
                        top: 14,
                        bottom: 14,
                    })
                    .corner_radius(10.0)
                    .show(ui, |ui| {
                        ui.set_width(300.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(text)
                                    .size(14.0)
                                    .color(Color32::from_rgb(240, 242, 246)),
                            )
                            .wrap(),
                        );
                    });
                let rect = response.response.rect;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(rect.left() + 10.0, rect.top() + 12.0),
                        egui::pos2(rect.left() + 14.0, rect.bottom() - 12.0),
                    ),
                    2.0,
                    ACCENT,
                );
            });
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn sync_engine_from_device(&mut self) {
        if self.pending_device_jobs > 0 {
            return;
        }
        if self
            .device_sync_guard
            .map(|t| t.elapsed() < Duration::from_secs(2))
            .unwrap_or(false)
        {
            return;
        }
        if let Some(status) = self.snap.device.status {
            self.bluetooth_default = status.bluetooth_default;
            self.bluetooth_call = status.bluetooth_call;
            self.wireless_range = status.wireless_mode == 1;
            self.auto_off = status.auto_off.min(6);
            self.led_brightness = status.brightness.max(1);
        }
        if self.engine_editing {
            return;
        }
        if let Some(audio) = self.snap.device.audio {
            self.high_gain = audio.gain_high;
            self.eq_preset = audio.eq_preset;
            self.eq_bands = audio.eq_bands;
            self.mic_gain = audio.mic_volume;
            self.sidetone = audio.sidetone;
            self.volume_percent = mixer::volume_percent_from_attenuation(audio.volume_attenuation);
            self.sidetone_sent = true;
            self.mic_gain_sent = true;
            self.eq_sent = true;
        }
        if let Some(ux) = self.snap.device.ux {
            self.oled_brightness = ux.oled_brightness;
            self.oled_dim = ux.dim_timer;
            self.homescreen_simple = ux.homescreen == 1;
        }
    }

    fn note(&mut self, result: Result<(), String>, ok: &str) {
        match result {
            Ok(()) => {
                self.message = ok.to_string();
                self.device_sync_guard = Some(Instant::now());
            }
            Err(e) => self.message = e,
        }
    }

    fn device_ok(&self) -> bool {
        self.snap.device.connected
    }

    fn poll_device_replies(&mut self, ctx: &egui::Context) {
        let mut any = false;
        loop {
            let reply = match self.device_worker.try_recv() {
                Some(reply) => reply,
                None => break,
            };
            reply(self);
            any = true;
        }
        if any {
            ctx.request_repaint();
        }
    }

    fn device_job_with<T: Send + 'static>(
        &mut self,
        run: impl FnOnce(&mut App) -> Result<T, String> + Send + 'static,
        reply: impl FnOnce(&mut Gui, Result<T, String>) + Send + 'static,
    ) {
        self.pending_device_jobs += 1;
        let queued = self.device_worker.enqueue(Box::new(move |app, replies| {
            let result = run(app);
            let _ = replies.send(Box::new(move |gui: &mut Gui| {
                gui.pending_device_jobs = gui.pending_device_jobs.saturating_sub(1);
                reply(gui, result);
            }));
        }));
        if !queued {
            self.pending_device_jobs = self.pending_device_jobs.saturating_sub(1);
            self.message = "device worker stopped; HID controls unavailable".into();
        }
    }

    fn device_set(
        &mut self,
        run: impl FnOnce(&mut App) -> Result<(), String> + Send + 'static,
        ok: &'static str,
    ) {
        self.device_job_with(run, move |gui, result| gui.note(result, ok));
    }

    fn set_anc(&mut self, mode: &str) {
        let label = anc_label(mode);
        let noise = NOISE_MODES.iter().position(|m| *m == mode).map(|idx| idx as u8);
        let mode = mode.to_string();
        self.device_job_with(
            move |app| app.with_device(|d| d.set_noise_control(&mode)),
            move |gui, result| match result {
                Ok(()) => {
                    gui.last_noise_control = noise.or(gui.last_noise_control);
                    gui.anc_guard = Some(Instant::now());
                    gui.notify_anc(label);
                    gui.device_sync_guard = Some(Instant::now());
                }
                Err(e) => gui.message = e,
            },
        );
    }

    fn apply_profile(&mut self, name: &str) {
        let name = name.to_string();
        let reply_name = name.clone();
        self.device_job_with(
            move |app| app.apply_profile(&name).map_err(|e| e.to_string()),
            move |gui, result| match result {
                Ok(applied) => {
                    let display = gui
                        .snap
                        .profiles
                        .iter()
                        .find(|(slug, _)| slug == reply_name.as_str())
                        .map(|(_, profile)| profile.name.clone())
                        .unwrap_or_else(|| reply_name.clone());
                    gui.snap.mixer.state = applied.state;
                    gui.selected_config = reply_name;
                    let warning = applied.warning;
                    let msg = match &warning {
                        Some(warning) => format!("Applied custom setup: {display} ({warning})"),
                        None => format!("Applied custom setup: {display}"),
                    };
                    gui.push_toast_for(msg, if warning.is_some() { 6 } else { 4 });
                    gui.device_sync_guard = Some(Instant::now());
                }
                Err(e) => gui.message = e,
            },
        );
    }

    fn preset_lib(&mut self) -> &presets::PresetLibrary {
        let path = presets::presets_path();
        let modified = fs::metadata(&path).and_then(|m| m.modified()).ok();
        let stale = match &self.presets_cache {
            Some((m, _)) => *m != modified,
            None => true,
        };
        if stale {
            self.presets_cache = Some((modified, presets::load(&path)));
        }
        &self.presets_cache.as_ref().expect("preset cache loaded").1
    }

    fn active_profile_slug(&self) -> Option<&str> {
        active_profile_slug(self.snap.active_profile.as_deref(), &self.selected_config)
    }
}

impl Drop for Gui {
    fn drop(&mut self) {
        if let Some(handle) = self.gamesense_handle.take() {
            handle.stop();
        }
        #[cfg(target_os = "linux")]
        if let Some(handle) = self.tray_handle.take() {
            handle.shutdown();
        }
    }
}

impl eframe::App for Gui {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.pending_hide {
            self.hide_main_window(ctx);
            self.pending_hide = false;
            ctx.request_repaint();
        }
        if ctx.input(|i| i.viewport().close_requested())
            && self.tray_active()
            && !self.allow_close.load(Ordering::SeqCst)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_main_window(ctx);
        }
        self.poll_device_replies(ctx);
        self.update_meters();
        self.poll_update();
        self.poll_player(ctx);
        if self.replay_controls_enabled()
            && ctx.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::F10))
        {
            if ctx.input(|i| i.modifiers.shift) {
                let on = !self.replay.running;
                self.replay_start_error = None;
                match replay::set_enabled(on) {
                    Ok(status) => {
                        self.replay = status;
                        self.message = if on { "Replay on".into() } else { "Replay off".into() };
                    }
                    Err(e) => self.message = e,
                }
            } else if self.replay.ready {
                match replay::save() {
                    Ok(msg) => {
                        self.message = if msg.starts_with("Saving clip") {
                            msg
                        } else {
                            format!("Saved {msg}")
                        };
                        self.push_toast("Replay saved".into());
                        self.replay_clips = replay::list_clips();
                    }
                    Err(e) => self.message = e,
                }
            }
        }
        if self.last_refresh.elapsed() >= Duration::from_millis(250) {
            self.refresh();
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.message != self.shown_message {
            self.shown_message = self.message.clone();
            if !self.message.is_empty() {
                self.toast =
                    Some((self.message.clone(), Instant::now() + Duration::from_secs(4)));
            }
        }
        egui::Panel::left("nav")
            .exact_size(200.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show(ui, |ui| self.nav(ui));
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(egui::Margin::symmetric(20, 16)),
            )
            .show(ui, |ui| match self.page {
                Page::Engine => self.engine(ui),
                Page::Sonar if self.sonar_tab == SonarTab::Mixer => self.sonar(ui),
                Page::Home => {
                    egui::ScrollArea::vertical()
                        .id_salt("home-scroll")
                        .show(ui, |ui| self.home(ui));
                }
                Page::Sonar => {
                    egui::ScrollArea::vertical()
                        .id_salt("sonar-scroll")
                        .show(ui, |ui| self.sonar(ui));
                }
                Page::Replay => {
                    egui::ScrollArea::vertical()
                        .id_salt("replay-scroll")
                        .show(ui, |ui| self.replay_page(ui));
                }
                Page::Profiles => {
                    egui::ScrollArea::vertical()
                        .id_salt("profiles-scroll")
                        .show(ui, |ui| self.profiles(ui));
                }
                Page::Setups => {
                    egui::ScrollArea::vertical()
                        .id_salt("setups-scroll")
                        .show(ui, |ui| self.setups(ui));
                }
                Page::Settings => {
                    egui::ScrollArea::vertical()
                        .id_salt("settings-scroll")
                        .show(ui, |ui| self.settings(ui));
                }
            });
        self.show_toast(ui.ctx());
    }
}

impl Gui {
    fn nav(&mut self, ui: &mut egui::Ui) {
        ui.add_space(16.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if let Some(icon) = &self.icon {
                ui.add(
                    egui::Image::new(icon)
                        .fit_to_exact_size(egui::vec2(36.0, 36.0))
                        .corner_radius(9.0),
                );
            } else {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 9.0, ACCENT);
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "CS",
                    egui::FontId::proportional(13.0),
                    ACCENT_INK,
                );
            }
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("ColdSteel")
                        .size(14.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .size(11.0)
                        .color(TEXT_MUTED),
                );
            });
        });
        ui.add_space(18.0);
        for (page, label) in [
            (Page::Home, "Home"),
            (Page::Engine, "Engine"),
            (Page::Sonar, "Audio"),
            (Page::Replay, "Replay"),
            (Page::Profiles, "Profiles"),
            (Page::Setups, "Setups"),
        ] {
            self.nav_item(ui, page, label);
            ui.add_space(4.0);
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.add_space(14.0);
            self.sidebar_status(ui);
            ui.add_space(12.0);
            self.nav_item(ui, Page::Settings, "Settings");
            ui.add_space(4.0);
        });
    }

    fn nav_item(&mut self, ui: &mut egui::Ui, page: Page, label: &str) {
        let active = self.page == page;
        if nav_row(ui, label, nav_icon(page), active).clicked() {
            self.page = page;
        }
    }

    fn sidebar_status(&self, ui: &mut egui::Ui) {
        let device_ok = self.device_ok();
        let device_name = self.snap.device.description.clone();
        let headset = self.snap.device.status;
        let mixer_available = self.snap.mixer.available;
        let mixer_running = self
            .snap
            .mixer
            .info
            .as_ref()
            .map(|info| info.running)
            .unwrap_or(false);
        egui::Frame::new()
            .fill(BG_SURFACE)
            .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(12.0)
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    status_dot(ui, device_ok);
                    ui.label(
                        RichText::new(if device_ok { "Connected" } else { "Disconnected" })
                            .size(12.5)
                            .strong()
                            .color(if device_ok { GOOD } else { BAD }),
                    );
                });
                let avail = ui.available_width();
                let name = ellipsize(ui, &device_name, avail, 11.0);
                ui.label(RichText::new(name).size(11.0).color(TEXT_MUTED));
                ui.horizontal(|ui| {
                    status_dot(ui, mixer_available && mixer_running);
                    let text = if !mixer_available {
                        "Mixer unavailable"
                    } else if mixer_running {
                        "Mixer running"
                    } else {
                        "Mixer stopped"
                    };
                    let max_w = (ui.available_width() - 8.0).max(40.0);
                    let short = ellipsize(ui, text, max_w, 11.0);
                    ui.label(RichText::new(short).size(11.0).color(TEXT_MUTED));
                });
                if let Some(status) = headset {
                    let text = if status.headset.online {
                        format!("Headset {}%", status.headset.percent)
                    } else {
                        "Headset offline".into()
                    };
                    ui.label(
                        RichText::new(text)
                            .size(11.0)
                            .color(if status.headset.online { TEXT_MUTED } else { BAD }),
                    );
                }
            });
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        let connected = self.device_ok();
        let device = self.snap.device.description.clone();
        let status = self.snap.device.status;
        let headset = status.and_then(|s| s.headset.online.then_some(s.headset.percent));
        let spare = status.map(|s| s.spare.percent);
        let (headset_text, headset_ok) = match headset {
            Some(percent) => (format!("{percent}%"), percent >= 20),
            None => ("--".to_string(), false),
        };
        let spare_text = match spare {
            Some(percent) => format!("{percent}%"),
            None => "--".to_string(),
        };
        let spare_ok = spare.map(|percent| percent >= 20).unwrap_or(false);
        page_header(ui, "Home", "Your Arctis at a glance", |ui| {
            status_pill(
                ui,
                if connected { "Connected" } else { "Disconnected" },
                if connected { GOOD } else { BAD },
            );
        });

        egui::Frame::new()
            .fill(BG_SURFACE)
            .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(14.0)
            .inner_margin(egui::Margin::same(20))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(96.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        eyebrow_pill(ui, "OVERVIEW");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&headset_text)
                                    .size(36.0)
                                    .strong()
                                    .color(if headset_ok { TEXT_PRIMARY } else { BAD }),
                            );
                            ui.label(RichText::new("Headset").size(18.0).color(TEXT_MUTED));
                        });
                        let base = if connected {
                            "Base station connected"
                        } else {
                            "Base station not connected"
                        };
                        ui.label(
                            RichText::new(format!("{device} · {base}"))
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        stat_tile(
                            ui,
                            "Spare",
                            &spare_text,
                            116.0,
                            72.0,
                            if spare_ok { TEXT_PRIMARY } else { BAD },
                        );
                        stat_tile(
                            ui,
                            "Headset",
                            &headset_text,
                            116.0,
                            72.0,
                            if headset_ok { TEXT_PRIMARY } else { BAD },
                        );
                    });
                });
            });
        ui.add_space(14.0);

        let mixer_running = self
            .snap
            .mixer
            .info
            .as_ref()
            .map(|info| info.running)
            .unwrap_or(false);
        let mixer_available = self.snap.mixer.available;
        let volume = self.volume_percent;
        let replay_state = if !self.replay_controls_enabled() {
            "Unavailable"
        } else if self.replay.ready {
            "On"
        } else if self.replay.running {
            "Starting"
        } else {
            "Off"
        };
        let replay_caption = format!("Instant replay · {}s clip", self.replay.seconds);
        let tile_w = ((ui.available_width() - 28.0) / 3.0).floor().max(120.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            stat_card(ui, tile_w, "Engine", &format!("{volume}%"), ACCENT);
            stat_card(
                ui,
                tile_w,
                "Audio",
                if mixer_running { "Running" } else { "Stopped" },
                CH_GAME,
            );
            stat_card(ui, tile_w, &replay_caption, replay_state, CH_CHAT);
        });
        ui.add_space(14.0);

        let mixer_target = self
            .snap
            .mixer
            .info
            .as_ref()
            .and_then(|info| info.target.clone())
            .unwrap_or_else(|| "auto".into());
        let mixer_target_short = short_device(&mixer_target);
        let mixer_dial = self
            .snap
            .mixer
            .info
            .as_ref()
            .map(|info| mixer::dial_mode_name(info.state.dial_mode))
            .unwrap_or("ChatMix");
        let col_w = ((ui.available_width() - 14.0) / 2.0).floor().max(160.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.vertical(|ui| {
                ui.set_width(col_w);
                card(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.set_min_height(140.0);
                    card_header(ui, "NOISE CONTROL", |ui| {
                        let label = status
                            .map(|s| match NOISE_MODES.get(s.noise_control as usize).copied() {
                                Some("anc") => "ANC active",
                                Some("transparency") => "Transparency",
                                _ => "Off",
                            })
                            .unwrap_or("Unavailable");
                        status_pill(ui, label, if connected { GOOD } else { TEXT_MUTED });
                    });
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Switch ANC or transparency straight from Home.")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(12.0);
                    let seg_w = ui.available_width().min(320.0);
                    self.noise_control_segmented(ui, seg_w);
                });
            });
            ui.vertical(|ui| {
                ui.set_width(col_w);
                card(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.set_min_height(140.0);
                    card_header(ui, "AUDIO MIXER", |ui| {
                        let text = if mixer_running {
                            "Running"
                        } else if mixer_available {
                            "Stopped"
                        } else {
                            "Unavailable"
                        };
                        status_pill(
                            ui,
                            text,
                            if mixer_running {
                                GOOD
                            } else if mixer_available {
                                TEXT_MUTED
                            } else {
                                BAD
                            },
                        );
                        if button(ui, "Open Audio", BtnKind::Secondary).clicked() {
                            self.page = Page::Sonar;
                            self.sonar_tab = SonarTab::Mixer;
                        }
                    });
                    ui.add_space(8.0);
                    let inner = ui.available_width();
                    let ch_gap = 6.0;
                    let tile_w = ((inner - ch_gap * 5.0) / 6.0).floor().max(44.0);
                    let master = self.master_volume() as i32;
                    let game = self.channel_volume(0);
                    let chat = self.channel_volume(1);
                    let media = self.channel_volume(2);
                    let aux = self.channel_volume(3);
                    let mic = self.mic_volume() as i32;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ch_gap;
                        for (label, value, color) in [
                            ("Master", master, CH_MASTER),
                            ("Game", game, CH_GAME),
                            ("Chat", chat, CH_CHAT),
                            ("Media", media, CH_MEDIA),
                            ("Aux", aux, CH_AUX),
                            ("Mic", mic, CH_MIC),
                        ] {
                            channel_mini_tile(ui, tile_w, label, &format!("{value}%"), color);
                        }
                    });
                    ui.add_space(6.0);
                    let info = format!("Output: {mixer_target_short} · Dial: {mixer_dial}");
                    let info = ellipsize(ui, &info, inner, 11.5);
                    ui.label(RichText::new(info).size(11.5).color(TEXT_MUTED));
                });
            });
        });
        ui.add_space(14.0);

        let active_name = match self.active_profile_slug().map(str::to_owned) {
            None => "Default".to_string(),
            Some(slug) => self
                .snap
                .profiles
                .iter()
                .find(|(s, _)| s.as_str() == slug.as_str())
                .map(|(_, profile)| profile.name.clone())
                .unwrap_or(slug),
        };
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("ACTIVE SETUP")
                            .size(11.5)
                            .strong()
                            .color(TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(&active_name)
                            .size(14.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, "Manage Setups", BtnKind::Secondary).clicked() {
                        self.page = Page::Setups;
                    }
                });
            });
        });
        ui.add_space(14.0);

        let replay_controls = self.replay_controls_enabled();
        let replay_state = if !replay_controls {
            "Unavailable"
        } else if self.replay.ready {
            "Ready"
        } else if self.replay.running {
            "Starting"
        } else {
            "Off"
        };
        let replay_color = if self.replay.ready && replay_controls {
            GOOD
        } else if self.replay.running && replay_controls {
            ACCENT
        } else {
            TEXT_MUTED
        };
        let replay_error = self.replay.error.clone();
        let replay_seconds = self.replay_seconds;
        let replay_post_seconds = self.replay_post_seconds;
        card(ui, |ui| {
            card_header(ui, "INSTANT REPLAY", |ui| {
                status_pill(ui, replay_state, replay_color);
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{replay_seconds}s before + {replay_post_seconds}s after · Alt+F10 saves a clip"
                        ))
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    if let Some(error) = replay_error {
                        ui.label(RichText::new(error).size(11.5).color(BAD));
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if button(ui, "Open Replay", BtnKind::Secondary).clicked() {
                        self.page = Page::Replay;
                    }
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let toggle_label = if self.replay.running { "Turn off" } else { "Turn on" };
                let toggle_kind = if self.replay.running {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                };
                if ui
                    .add_enabled_ui(replay_controls, |ui| {
                        button(ui, toggle_label, toggle_kind)
                    })
                    .inner
                    .clicked()
                {
                    self.replay_start_error = None;
                    match replay::set_enabled(!self.replay.running) {
                        Ok(status) => self.replay = status,
                        Err(e) => self.message = e,
                    }
                    self.replay_clips = replay::list_clips();
                }
                let ready = self.replay.ready && replay_controls;
                let save_clicked = ui
                    .add_enabled_ui(ready, |ui| button(ui, "Save clip", BtnKind::Secondary))
                    .inner
                    .clicked();
                if save_clicked {
                    match replay::save() {
                        Ok(msg) => {
                            self.message = if msg.starts_with("Saving clip") {
                                msg
                            } else {
                                format!("Saved {msg}")
                            };
                        }
                        Err(e) => self.message = e,
                    }
                    self.replay_clips = replay::list_clips();
                }
            });
        });
    }

    fn apply_replay_settings(&mut self) {
        self.replay_start_error = None;
        let result = replay::configure(
            Some(self.replay_seconds),
            Some(self.replay_post_seconds),
            Some(self.replay_fps),
            Some(self.replay_audio),
            Some(self.replay_dir.clone()),
        );
        match result {
            Ok(status) => {
                self.replay = status;
                self.message = "Replay settings saved".into();
                self.replay_clips = replay::list_clips();
            }
            Err(e) => self.message = e,
        }
    }

    fn poll_player(&mut self, ctx: &egui::Context) {
        let on_page = self.page == Page::Replay;
        let scrubbing = self.player_scrubbing;
        let mut latest_frame = None;
        let Some(player) = self.player.as_mut() else {
            return;
        };
        if !on_page {
            if player.is_playing() {
                player.stop();
            }
            self.player_pos = 0.0;
            self.player_texture = None;
            self.player_frame_size = [0, 0];
            return;
        }
        while let Some(frame) = player.poll_frame() {
            latest_frame = Some(frame);
        }
        let playing = player.is_playing();
        if !scrubbing && !playing {
            self.player_pos = player.position();
        }
        if let Some(frame) = latest_frame {
            self.player_frame_size = [frame.width as usize, frame.height as usize];
            let image = egui::ColorImage::from_rgba_unmultiplied(
                self.player_frame_size,
                &frame.rgba,
            );
            if self.player_texture.is_some() {
                if let Some(texture) = self.player_texture.as_mut() {
                    texture.set(image, egui::TextureOptions::LINEAR);
                }
            } else {
                self.player_texture = Some(ctx.load_texture(
                    "replay-frame",
                    image,
                    egui::TextureOptions::LINEAR,
                ));
            }
            if !scrubbing {
                self.player_pos = frame.time;
            }
        }
        if playing {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn open_clip(&mut self, path: &Path) {
        if let Some(player) = self.player.as_mut() {
            player.stop();
        }
        self.player = None;
        self.player_texture = None;
        self.player_clip = Some(path.to_path_buf());
        self.player_pos = 0.0;
        self.player_error = None;
        self.player_frame_size = [0, 0];
        self.player_scrubbing = false;
        match player::Player::open(path) {
            Ok(player) => self.player = Some(player),
            Err(e) => self.player_error = Some(e),
        }
    }

    fn replay_page(&mut self, ui: &mut egui::Ui) {
        let replay_controls = self.replay_controls_enabled();
        let replay_state = if !replay_controls {
            "Unavailable"
        } else if self.replay.ready {
            "Ready"
        } else if self.replay.running {
            "Starting"
        } else {
            "Off"
        };
        let replay_color = if self.replay.ready && replay_controls {
            GOOD
        } else if self.replay.running && replay_controls {
            ACCENT
        } else {
            TEXT_MUTED
        };
        page_header(ui, "Replay", "Instant replay, clips and playback", |ui| {
            status_pill(ui, replay_state, replay_color);
        });
        let replay_error = self.replay.error.clone();
        let replay_dir = if self.replay.dir.as_os_str().is_empty() {
            "Default folder".to_string()
        } else {
            self.replay.dir.display().to_string()
        };
        card(ui, |ui| {
            card_header(ui, "REPLAY BUFFER", |ui| {
                status_pill(ui, replay_state, replay_color);
            });
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Alt+F10 saves a clip · Alt+Shift+F10 toggles the buffer while this window is focused. For a global shortcut, bind `coldsteel replay save` in your desktop's keyboard settings.",
                )
                .size(11.5)
                .color(TEXT_MUTED),
            );
            if let Some(error) = replay_error {
                ui.add_space(8.0);
                egui::Frame::new()
                    .fill(DANGER_BG)
                    .stroke(egui::Stroke::new(1.0, DANGER_STROKE))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(RichText::new(error).size(12.0).color(BAD));
                    });
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let toggle_label = if self.replay.running { "Turn off" } else { "Turn on" };
                let toggle_kind = if self.replay.running {
                    BtnKind::Primary
                } else {
                    BtnKind::Secondary
                };
                if ui
                    .add_enabled_ui(replay_controls, |ui| {
                        button(ui, toggle_label, toggle_kind)
                    })
                    .inner
                    .clicked()
                {
                    self.replay_start_error = None;
                    match replay::set_enabled(!self.replay.running) {
                        Ok(status) => self.replay = status,
                        Err(e) => self.message = e,
                    }
                    self.replay_clips = replay::list_clips();
                }
                let ready = self.replay.ready && replay_controls;
                let save_clicked = ui
                    .add_enabled_ui(ready, |ui| button(ui, "Save clip", BtnKind::Secondary))
                    .inner
                    .clicked();
                if save_clicked {
                    match replay::save() {
                        Ok(msg) => {
                            self.message = if msg.starts_with("Saving clip") {
                                msg
                            } else {
                                format!("Saved {msg}")
                            };
                        }
                        Err(e) => self.message = e,
                    }
                    self.replay_clips = replay::list_clips();
                }
            });
            ui.add_space(10.0);
            let mut seconds = self.replay_seconds as f64;
            let mut post_seconds = self.replay_post_seconds as f64;
            let mut fps = self.replay_fps as f64;
            let (sec_resp, post_resp, fps_resp) = ui
                .add_enabled_ui(replay_controls, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(RichText::new("Before").size(12.0).color(TEXT_MUTED));
                        let r1 = h_slider(ui, &mut seconds, 5.0..=120.0, 5.0, false, 180.0, ACCENT);
                        ui.label(
                            RichText::new(format!("{} s", seconds.round() as u32))
                                .monospace()
                                .size(12.0)
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(12.0);
                        ui.label(RichText::new("After").size(12.0).color(TEXT_MUTED));
                        let r2 = h_slider(ui, &mut post_seconds, 0.0..=30.0, 5.0, false, 140.0, ACCENT);
                        ui.label(
                            RichText::new(format!("{} s", post_seconds.round() as u32))
                                .monospace()
                                .size(12.0)
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(12.0);
                        ui.label(RichText::new("FPS").size(12.0).color(TEXT_MUTED));
                        let r3 = h_slider(ui, &mut fps, 15.0..=144.0, 1.0, false, 120.0, ACCENT);
                        ui.label(
                            RichText::new(format!("{}", fps.round() as u32))
                                .monospace()
                                .size(12.0)
                                .color(TEXT_PRIMARY),
                        );
                        (r1, r2, r3)
                    })
                    .inner
                })
                .inner;
            self.replay_seconds = seconds.round().clamp(5.0, 120.0) as u32;
            self.replay_post_seconds = post_seconds.round().clamp(0.0, 30.0) as u32;
            self.replay_fps = fps.round().clamp(15.0, 144.0) as u32;
            if slider_released(&sec_resp)
                || slider_released(&post_resp)
                || slider_released(&fps_resp)
            {
                self.apply_replay_settings();
            }
            ui.add_space(8.0);
            ui.add_enabled_ui(replay_controls, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui.checkbox(&mut self.replay_audio, "Record audio").changed() {
                        self.apply_replay_settings();
                    }
                    ui.label(RichText::new("Folder").size(12.0).color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.replay_dir)
                            .desired_width(280.0)
                            .hint_text("Default"),
                    );
                    if button(ui, "Apply", BtnKind::Secondary).clicked() {
                        self.apply_replay_settings();
                    }
                    if button(ui, "Open folder", BtnKind::Secondary).clicked() {
                        if let Err(e) = replay::open_folder() {
                            self.message = e;
                        }
                    }
                });
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Saves to {replay_dir}"))
                    .size(11.0)
                    .color(TEXT_MUTED),
            );
        });
        ui.add_space(14.0);

        let avail = ui.available_width();
        let gap = 14.0;
        let list_w = (avail * 0.36).clamp(220.0, 340.0);
        let player_w = (avail - list_w - gap).max(260.0);
        let clips = self.replay_clips.clone();
        let current_clip = self.player_clip.clone();
        let mut picked_clip: Option<PathBuf> = None;
        let mut refresh = false;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(list_w);
                card(ui, |ui| {
                    card_header(ui, &format!("SAVED CLIPS ({})", clips.len()), |ui| {
                        if button(ui, "Refresh", BtnKind::Secondary).clicked() {
                            refresh = true;
                        }
                    });
                    ui.add_space(6.0);
                    if clips.is_empty() {
                        ui.label(
                            RichText::new("No clips yet — turn replay on and press Save clip.")
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("replay-clip-list")
                            .max_height(460.0)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 4.0;
                                for clip in &clips {
                                    let selected =
                                        current_clip.as_deref() == Some(clip.path.as_path());
                                    let clip_w = ui.available_width();
                                    if clip_row(ui, clip, selected, clip_w).clicked()
                                    {
                                        picked_clip = Some(clip.path.clone());
                                    }
                                }
                            });
                    }
                });
            });
            ui.vertical(|ui| {
                ui.set_width(player_w);
                self.replay_player_panel(ui);
            });
        });
        if refresh {
            self.replay_clips = replay::list_clips();
        }
        if let Some(path) = picked_clip {
            self.open_clip(&path);
        }
    }

    fn replay_player_panel(&mut self, ui: &mut egui::Ui) {
        let replay_controls = self.replay_controls_enabled();
        card(ui, |ui| {
            let clip_name = self
                .player_clip
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned());
            card_header(ui, "PLAYER", |ui| {
                if let Some(name) = &clip_name {
                    let shown = ellipsize(ui, name, 260.0, 11.5);
                    ui.label(RichText::new(shown).size(11.5).color(TEXT_MUTED));
                }
            });
            ui.add_space(8.0);
            let frame_w = ui.available_width().min(640.0);
            if let Some(texture) = &self.player_texture {
                let tex_size = texture.resolution_vec2();
                let max_h = 380.0;
                let scale = (frame_w / tex_size.x.max(1.0))
                    .min(max_h / tex_size.y.max(1.0))
                    .min(1.0);
                let size = tex_size * scale.max(0.01);
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new(texture).fit_to_exact_size(size));
                });
            } else {
                let placeholder_h = (frame_w * 9.0 / 16.0).min(360.0);
                ui.vertical_centered(|ui| {
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(frame_w, placeholder_h),
                        egui::Sense::hover(),
                    );
                    if ui.is_rect_visible(rect) {
                        let painter = ui.painter();
                        painter.rect(
                            rect,
                            8.0,
                            BG_RECESSED,
                            egui::Stroke::new(1.0, BORDER_SUBTLE),
                            egui::StrokeKind::Inside,
                        );
                        let message = if self.player_error.is_some() {
                            "Clip could not be loaded"
                        } else if self.player_clip.is_some() {
                            "Press Play to preview"
                        } else {
                            "Select a clip to preview"
                        };
                        painter.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            message,
                            egui::FontId::proportional(12.5),
                            TEXT_MUTED,
                        );
                    }
                });
            }
            if let Some(error) = self.player_error.clone() {
                ui.add_space(8.0);
                egui::Frame::new()
                    .fill(DANGER_BG)
                    .stroke(egui::Stroke::new(1.0, DANGER_STROKE))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(RichText::new(error).size(12.0).color(BAD));
                    });
            }
            if let Some(player) = &self.player {
                let meta = player.meta();
                let dims = if self.player_frame_size[0] > 0 {
                    format!(
                        "{}×{} frame",
                        self.player_frame_size[0], self.player_frame_size[1]
                    )
                } else {
                    format!("{}×{}", meta.width, meta.height)
                };
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("{dims} · {:.1}s", meta.duration))
                        .size(11.0)
                        .color(TEXT_MUTED),
                );
            }
            ui.add_space(8.0);
            let playing = self
                .player
                .as_ref()
                .map(|player| player.is_playing())
                .unwrap_or(false);
            let duration = self
                .player
                .as_ref()
                .map(|player| player.meta().duration)
                .unwrap_or(0.0);
            let has_player = self.player.is_some();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let play_label = if playing { "Pause" } else { "Play" };
                let play_clicked = ui
                    .add_enabled_ui(has_player, |ui| {
                        button(ui, play_label, BtnKind::Primary)
                    })
                    .inner
                    .clicked();
                if play_clicked {
                    if let Some(player) = self.player.as_mut() {
                        if playing {
                            player.pause();
                        } else {
                            let mut from = self.player_pos;
                            if from >= player.meta().duration - 0.05 {
                                from = 0.0;
                            }
                            match player.play(from, self.player_audio) {
                                Ok(()) => {
                                    self.player_error = None;
                                    self.player_pos = from;
                                }
                                Err(e) => self.player_error = Some(e),
                            }
                        }
                    }
                }
                let stop_clicked = ui
                    .add_enabled_ui(has_player, |ui| {
                        button(ui, "Stop", BtnKind::Secondary)
                    })
                    .inner
                    .clicked();
                if stop_clicked {
                    if let Some(player) = self.player.as_mut() {
                        player.stop();
                    }
                    self.player_pos = 0.0;
                    self.player_texture = None;
                    self.player_frame_size = [0, 0];
                    self.player_scrubbing = false;
                }
                let audio_changed = ui.checkbox(&mut self.player_audio, "Audio").changed();
                if audio_changed && playing {
                    if let Some(player) = self.player.as_mut() {
                        let from = self.player_pos;
                        match player.play(from, self.player_audio) {
                            Ok(()) => self.player_error = None,
                            Err(e) => self.player_error = Some(e),
                        }
                    }
                }
            });
            ui.add_space(6.0);
            let mut pos = self.player_pos;
            let mut seek_to: Option<f64> = None;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let slider_w = (ui.available_width() - 130.0).max(120.0);
                let resp = ui
                    .add_enabled_ui(has_player && duration > 0.0, |ui| {
                        h_slider(
                            ui,
                            &mut pos,
                            0.0..=duration.max(0.1),
                            0.05,
                            false,
                            slider_w,
                            ACCENT,
                        )
                    })
                    .inner;
                if resp.changed() && resp.dragged() {
                    self.player_pos = pos;
                    self.player_scrubbing = true;
                }
                if slider_released(&resp) {
                    self.player_scrubbing = false;
                    seek_to = Some(pos);
                }
                ui.label(
                    RichText::new(format!("{:.1} / {:.1} s", self.player_pos, duration))
                        .monospace()
                        .size(11.5)
                        .color(TEXT_MUTED),
                );
            });
            if let Some(pos) = seek_to {
                if let Some(player) = self.player.as_mut() {
                    let from = pos.clamp(0.0, (player.meta().duration - 0.05).max(0.0));
                    match player.play(from, self.player_audio) {
                        Ok(()) => {
                            self.player_error = None;
                            self.player_pos = from;
                        }
                        Err(e) => self.player_error = Some(e),
                    }
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let has_clip = self.player_clip.is_some();
                let open_clicked = ui
                    .add_enabled_ui(has_clip && replay_controls, |ui| {
                        button(ui, "Open in system player", BtnKind::Secondary)
                    })
                    .inner
                    .clicked();
                if open_clicked {
                    if let Some(path) = self.player_clip.clone() {
                        if let Err(e) = replay::open_path(&path) {
                            self.message = e;
                        }
                    }
                }
                if ui
                    .add_enabled_ui(replay_controls, |ui| {
                        button(ui, "Open folder", BtnKind::Secondary)
                    })
                    .inner
                    .clicked()
                {
                    if let Err(e) = replay::open_folder() {
                        self.message = e;
                    }
                }
            });
        });
    }

    fn engine(&mut self, ui: &mut egui::Ui) {
        let device = self.snap.device.description.clone();
        let device_ok = self.device_ok();
        let audio_tab = self.engine_tab == EngineTab::Audio;
        page_header(
            ui,
            "Engine",
            &format!("{device} · audio and headset settings"),
            |ui| {
                if audio_tab {
                    let save = ui
                        .add_enabled_ui(device_ok, |ui| {
                            button_sized(ui, "Save", BtnKind::Primary, 96.0, 36.0)
                        })
                        .inner;
                    if save.clicked() {
                        self.save_engine_audio();
                    }
                } else {
                    status_pill(ui, "Live settings", TEXT_MUTED);
                }
            },
        );
        let tab_idx = if audio_tab { 0 } else { 1 };
        ui.horizontal(|ui| {
            if let Some(idx) = pill_tabs(ui, &["Audio", "Settings"], tab_idx, 92.0) {
                self.engine_tab = if idx == 0 {
                    EngineTab::Audio
                } else {
                    EngineTab::Settings
                };
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                status_pill(
                    ui,
                    if device_ok {
                        "Base connected"
                    } else {
                        "Base offline"
                    },
                    if device_ok { GOOD } else { BAD },
                );
            });
        });
        ui.add_space(12.0);
        let height = ui.available_height().max(120.0);
        let width = ui.available_width();
        let gap = 12.0;
        let configs_w = 172.0;
        let controls_w = (width * 0.46).clamp(440.0, 640.0);
        let stage_w = (width - configs_w - controls_w - gap * 2.0).max(280.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            self.engine_configs(ui, configs_w, height);
            self.engine_stage(ui, stage_w, height);
            self.engine_controls(ui, controls_w, height);
        });
    }

    fn engine_configs(&mut self, ui: &mut egui::Ui, width: f32, height: f32) {
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.set_min_height((height - 26.0).max(140.0));
                        ui.label(
                            RichText::new("CONFIGURATIONS")
                                .size(11.5)
                                .strong()
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(8.0);
                        let row_w = (ui.available_width() - 10.0).max(80.0);
                        let scroll_h = (height - 96.0).max(100.0);
                        egui::ScrollArea::vertical()
                            .id_salt("engine-configs")
                            .max_height(scroll_h)
                            .show(ui, |ui| {
                                ui.set_min_width(row_w);
                                ui.spacing_mut().item_spacing.y = 6.0;
                                if config_row(
                                    ui,
                                    "Default",
                                    self.selected_config == "default",
                                    row_w,
                                )
                                .clicked()
                                {
                                    self.selected_config = "default".into();
                                }
                                let profiles = self.snap.profiles.clone();
                                for (slug, profile) in profiles {
                                    let selected = self.selected_config == slug;
                                    if config_row(ui, &profile.name, selected, row_w).clicked() {
                                        self.selected_config = slug.clone();
                                        self.apply_profile(&slug);
                                    }
                                }
                            });
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                            if button_sized(ui, "+ New", BtnKind::Secondary, row_w, 30.0).clicked()
                            {
                                self.page = Page::Setups;
                            }
                        });
                    });
            },
        );
    }

    fn engine_stage(&mut self, ui: &mut egui::Ui, width: f32, height: f32) {
        let device_title = self.snap.device.description.to_uppercase();
        let status = self.snap.device.status;
        let online = status.map(|s| s.headset.online).unwrap_or(false);
        let muted = self.mic_volume() == 0;
        let tab = self.engine_tab;
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::same(16))
                    .show(ui, |ui| {
                        let inner_w = ui.available_width();
                        ui.set_min_width(inner_w);
                        ui.set_min_height((height - 34.0).max(180.0));
                        ui.horizontal(|ui| {
                            let title = ellipsize(ui, &device_title, (inner_w - 110.0).max(80.0), 15.0);
                            ui.label(RichText::new(title).size(15.0).strong().color(TEXT_PRIMARY));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    status_pill(
                                        ui,
                                        if online { "Online" } else { "Offline" },
                                        if online { GOOD } else { BAD },
                                    );
                                },
                            );
                        });
                        ui.add_space(6.0);
                        let bottom_h = if status.is_some() { 70.0 } else { 24.0 };
                        let art_h = (ui.available_height() - bottom_h - 10.0).max(120.0);
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(inner_w, art_h),
                            egui::Sense::hover(),
                        );
                        if ui.is_rect_visible(rect) {
                            if tab == EngineTab::Audio {
                                draw_headset(ui.painter(), rect, online, muted);
                            } else {
                                draw_dac(ui.painter(), rect);
                            }
                        }
                        if let Some(status) = status {
                            ui.add_space(8.0);
                            let tile_w = ((inner_w - 10.0) / 2.0).max(80.0);
                            let headset_text = if status.headset.online {
                                format!("{}%", status.headset.percent)
                            } else {
                                "Offline".to_string()
                            };
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                stat_tile(
                                    ui,
                                    "Headset battery",
                                    &headset_text,
                                    tile_w,
                                    54.0,
                                    if status.headset.online && status.headset.percent >= 20 {
                                        TEXT_PRIMARY
                                    } else {
                                        BAD
                                    },
                                );
                                stat_tile(
                                    ui,
                                    "Spare battery",
                                    &format!("{}%", status.spare.percent),
                                    tile_w,
                                    54.0,
                                    if status.spare.percent >= 20 {
                                        TEXT_PRIMARY
                                    } else {
                                        BAD
                                    },
                                );
                            });
                        } else {
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Base station not connected")
                                    .size(12.0)
                                    .color(BAD),
                            );
                        }
                    });
            },
        );
    }

    fn engine_controls(&mut self, ui: &mut egui::Ui, width: f32, height: f32) {
        let device_ok = self.device_ok();
        let tab = self.engine_tab;
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                if !device_ok {
                    ui.label(
                        RichText::new("Connect the base station to change headset settings.")
                            .size(12.0)
                            .color(BAD),
                    );
                    ui.add_space(6.0);
                }
                let inner_w = (width - 12.0).max(120.0);
                let scroll_h = (height - if device_ok { 0.0 } else { 30.0 }).max(120.0);
                egui::ScrollArea::vertical()
                    .id_salt("engine-controls")
                    .max_height(scroll_h)
                    .show(ui, |ui| {
                        ui.set_min_width(inner_w);
                        ui.add_enabled_ui(device_ok, |ui| match tab {
                            EngineTab::Audio => self.engine_audio(ui),
                            EngineTab::Settings => self.engine_settings(ui),
                        });
                    });
            },
        );
    }

    fn engine_audio(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_header(ui, "EQUALIZER", |ui| {
                let mut preset = self.eq_preset;
                egui::ComboBox::from_id_salt("eq-preset")
                    .selected_text(eq_preset_label(preset))
                    .width(160.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        for i in 0..=18 {
                            ui.selectable_value(&mut preset, i, eq_preset_label(i));
                        }
                    });
                if preset != self.eq_preset {
                    self.eq_preset = preset;
                    self.device_job_with(
                        move |app| app.with_device(|d| d.set_eq_preset(preset)),
                        |gui, result| {
                            if result.is_ok() {
                                gui.eq_sent = true;
                            }
                            gui.note(result, "EQ preset sent");
                        },
                    );
                }
                ui.label(RichText::new("PRESET").size(11.0).color(TEXT_MUTED));
            });
            ui.add_space(12.0);
            let band_w = ((ui.available_width() - 18.0) / 10.0).floor().max(34.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (i, freq) in EQ_FREQS.iter().enumerate() {
                    ui.allocate_ui_with_layout(
                        egui::vec2(band_w, 238.0),
                        egui::Layout::top_down(egui::Align::Center),
                        |ui| {
                            let mut band = self.eq_bands[i] as f32;
                            ui.label(
                                RichText::new(format!("{band:+.1}"))
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                            );
                            let response = eq_fader(ui, &mut band, 190.0, ACCENT);
                            ui.label(RichText::new(*freq).size(11.0).color(TEXT_MUTED));
                            if response.dragged() {
                                self.engine_editing = true;
                            }
                            if response.changed() {
                                self.eq_bands[i] = (band * 2.0).round() as f64 / 2.0;
                                self.eq_preset = 4;
                            }
                            if slider_released(&response) {
                                self.engine_editing = false;
                                let bands = self.eq_bands;
                                self.device_job_with(
                                    move |app| app.with_device(|d| d.set_eq(&bands)),
                                    |gui, result| {
                                        if result.is_ok() {
                                            gui.eq_sent = true;
                                            gui.eq_preset = 4;
                                        }
                                        gui.note(result, "Custom EQ sent");
                                    },
                                );
                            }
                        },
                    );
                }
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new(
                    "Headset hardware EQ runs after software per-channel FX and stacks with it. Game, Chat, Media, Aux and Mic processing lives on the Audio page.",
                )
                .size(11.0)
                .color(TEXT_MUTED),
            );
            if hw_eq_non_flat(self.eq_preset, &self.eq_bands)
                && any_software_eq_active(&self.snap.mixer.state.sonar)
            {
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(245, 166, 35, 24))
                    .stroke(egui::Stroke::new(1.0, WARN.gamma_multiply(0.55)))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new(EQ_STACK_WARNING)
                                .size(11.5)
                                .color(WARN),
                        );
                        ui.add_space(6.0);
                        if button(ui, "Flatten hardware EQ", BtnKind::Secondary).clicked() {
                            self.device_job_with(
                                |app| app.with_device(|d| d.flatten_eq()),
                                |gui, result| {
                                    if result.is_ok() {
                                        gui.eq_preset = 0;
                                        gui.eq_bands = [0.0; 10];
                                        gui.eq_sent = true;
                                    }
                                    gui.note(result, "Hardware EQ set to Flat");
                                },
                            );
                        }
                    });
            }
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            card_header(ui, "AUDIO", |_ui| {});
            ui.add_space(10.0);
            let value_text = format!("{}%", self.volume_percent);
            let response = engine_slider_row(ui, "Volume", &value_text, |ui, width| {
                let mut volume = self.volume_percent as f64;
                let response = h_slider(ui, &mut volume, 0.0..=100.0, 1.0, false, width, ACCENT);
                let next = volume.round().clamp(0.0, 100.0) as u8;
                if next != self.volume_percent {
                    self.volume_percent = next;
                }
                if response.dragged() {
                    self.engine_editing = true;
                }
                response
            });
            if slider_released(&response) {
                self.engine_editing = false;
                let attenuation = mixer::attenuation_from_volume_percent(self.volume_percent);
                self.device_set(
                    move |app| app.with_device(|d| d.set_volume_attenuation(attenuation)),
                    "Volume sent",
                );
            }
            let gain = engine_row(ui, "Gain", |ui| {
                let selected = if self.high_gain { 1 } else { 0 };
                segmented(ui, &["Low", "High"], selected, 168.0)
            });
            if let Some(idx) = gain {
                let high = idx == 1;
                if high != self.high_gain {
                    self.high_gain = high;
                    self.device_set(
                        move |app| app.with_device(|d| d.set_gain_high(high)),
                        "Gain sent",
                    );
                }
            }
            let value_text = SIDETONE_LABELS[self.sidetone.min(3) as usize].to_string();
            let response = engine_slider_row(ui, "Sidetone", &value_text, |ui, width| {
                let mut sidetone = self.sidetone as f64;
                let response = h_slider(ui, &mut sidetone, 0.0..=3.0, 1.0, false, width, ACCENT);
                let next = sidetone.round().clamp(0.0, 3.0) as u8;
                if next != self.sidetone {
                    self.sidetone = next;
                }
                if response.dragged() {
                    self.engine_editing = true;
                }
                response
            });
            if slider_released(&response) {
                self.engine_editing = false;
                let sidetone = self.sidetone;
                self.device_job_with(
                    move |app| app.with_device(|d| d.set_sidetone(sidetone)),
                    |gui, result| {
                        if result.is_ok() {
                            gui.sidetone_sent = true;
                        }
                        gui.note(result, "Sidetone sent");
                    },
                );
            }
            let value_text = format!("{}", self.mic_gain);
            let response = engine_slider_row(ui, "Microphone", &value_text, |ui, width| {
                let mut mic = self.mic_gain as f64;
                let response = h_slider(ui, &mut mic, 1.0..=10.0, 1.0, false, width, ACCENT);
                let next = mic.round().clamp(1.0, 10.0) as u8;
                if next != self.mic_gain {
                    self.mic_gain = next;
                }
                if response.dragged() {
                    self.engine_editing = true;
                }
                response
            });
            if slider_released(&response) {
                self.engine_editing = false;
                let mic_gain = self.mic_gain;
                self.device_job_with(
                    move |app| app.with_device(|d| d.set_mic_gain(mic_gain)),
                    |gui, result| {
                        if result.is_ok() {
                            gui.mic_gain_sent = true;
                        }
                        gui.note(result, "Microphone volume sent");
                    },
                );
            }
        });
    }

    fn save_engine_audio(&mut self) {
        let bands = self.eq_bands;
        let preset = self.eq_preset;
        let attenuation = mixer::attenuation_from_volume_percent(self.volume_percent);
        let sidetone = self.sidetone;
        let mic_gain = self.mic_gain;
        let high_gain = self.high_gain;
        self.device_job_with(
            move |app| {
                app.with_device(|d| {
                    if preset == 4 {
                        d.set_eq(&bands)?;
                    } else {
                        d.set_eq_preset(preset)?;
                    }
                    d.set_volume_attenuation(attenuation)?;
                    d.set_gain_high(high_gain)?;
                    d.set_sidetone(sidetone)?;
                    d.set_mic_gain(mic_gain)?;
                    Ok(())
                })
            },
            |gui, result| {
                if result.is_ok() {
                    gui.eq_sent = true;
                    gui.sidetone_sent = true;
                    gui.mic_gain_sent = true;
                }
                gui.note(result, "Headset audio saved");
            },
        );
    }

    fn engine_settings(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_header(ui, "POWER & DISPLAY", |_ui| {});
            ui.add_space(10.0);
            engine_row(ui, "Auto power-off", |ui| {
                let current = self.auto_off.min(6);
                let mut auto_off = current;
                egui::ComboBox::from_id_salt("auto-off")
                    .selected_text(auto_off_label(auto_off))
                    .width(160.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        for i in 0..=6 {
                            ui.selectable_value(&mut auto_off, i, auto_off_label(i));
                        }
                    });
                if auto_off != current {
                    self.auto_off = auto_off;
                    self.device_set(
                        move |app| app.with_device(|d| d.set_auto_off(auto_off)),
                        "Auto power-off updated",
                    );
                }
            });
            let value_text = format!("{}", self.led_brightness);
            let response = engine_slider_row(ui, "Mic LED brightness", &value_text, |ui, width| {
                let mut value = self.led_brightness as f64;
                let response = h_slider(ui, &mut value, 1.0..=10.0, 1.0, false, width, ACCENT);
                let next = value.round().clamp(1.0, 10.0) as u8;
                if next != self.led_brightness {
                    self.led_brightness = next;
                }
                if response.dragged() {
                    self.engine_editing = true;
                }
                response
            });
            if slider_released(&response) {
                self.engine_editing = false;
                let brightness = self.led_brightness;
                self.device_set(
                    move |app| app.with_device(|d| d.set_brightness(brightness)),
                    "Mic LED brightness updated",
                );
            }
            let value_text = format!("{}", self.oled_brightness);
            let response = engine_slider_row(ui, "OLED brightness", &value_text, |ui, width| {
                let mut value = self.oled_brightness as f64;
                let response = h_slider(ui, &mut value, 1.0..=10.0, 1.0, false, width, ACCENT);
                let next = value.round().clamp(1.0, 10.0) as u8;
                if next != self.oled_brightness {
                    self.oled_brightness = next;
                }
                if response.dragged() {
                    self.engine_editing = true;
                }
                response
            });
            if slider_released(&response) {
                self.engine_editing = false;
                let brightness = self.oled_brightness;
                self.device_set(
                    move |app| app.with_device(|d| d.set_oled_brightness(brightness)),
                    "OLED brightness sent",
                );
            }
            engine_row(ui, "OLED dim timeout", |ui| {
                let mut dim = self.oled_dim.min(6);
                egui::ComboBox::from_id_salt("oled-dim")
                    .selected_text(DIM_LABELS[dim as usize])
                    .width(160.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        for (i, label) in DIM_LABELS.iter().enumerate() {
                            ui.selectable_value(&mut dim, i as u8, *label);
                        }
                    });
                if dim != self.oled_dim {
                    self.oled_dim = dim;
                    self.device_set(
                        move |app| app.with_device(|d| d.set_oled_dim(dim)),
                        "OLED dim timeout sent",
                    );
                }
            });
            engine_row(ui, "OLED homescreen", |ui| {
                let mut simple = self.homescreen_simple;
                egui::ComboBox::from_id_salt("oled-home")
                    .selected_text(if simple { "Simple" } else { "Detailed" })
                    .width(160.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut simple, false, "Detailed");
                        ui.selectable_value(&mut simple, true, "Simple");
                    });
                if simple != self.homescreen_simple {
                    self.homescreen_simple = simple;
                    self.device_set(
                        move |app| app.with_device(|d| d.set_oled_homescreen(simple)),
                        "OLED homescreen sent",
                    );
                }
            });
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            card_header(ui, "WIRELESS & BLUETOOTH", |_ui| {});
            ui.add_space(10.0);
            engine_row(ui, "2.4G mode", |ui| {
                let mut range = self.wireless_range;
                egui::ComboBox::from_id_salt("wireless-mode")
                    .selected_text(if range { "Range" } else { "Speed" })
                    .width(160.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut range, false, "Speed");
                        ui.selectable_value(&mut range, true, "Range");
                    });
                if range != self.wireless_range {
                    self.wireless_range = range;
                    self.device_set(
                        move |app| app.with_device(|d| d.set_wireless_mode(range)),
                        "2.4G mode sent",
                    );
                }
            });
            engine_row(ui, "Bluetooth on power-on", |ui| {
                let mut enabled = self.bluetooth_default;
                let label = if enabled { "Enabled" } else { "Disabled" };
                if ui.checkbox(&mut enabled, label).changed() {
                    self.bluetooth_default = enabled;
                    self.device_set(
                        move |app| app.with_device(|d| d.set_bluetooth_default(enabled)),
                        "Bluetooth default sent",
                    );
                }
            });
            ui.label(
                RichText::new("Bluetooth call behavior")
                    .size(12.5)
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new("Choose what happens to game volume when you start a Bluetooth voice call.")
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            let mut mode = self.bluetooth_call.min(2);
            for (i, label) in BT_CALL_LABELS.iter().enumerate() {
                ui.radio_value(&mut mode, i as u8, *label);
            }
            if mode != self.bluetooth_call {
                self.bluetooth_call = mode;
                self.device_set(
                    move |app| app.with_device(|d| d.set_bluetooth_call(mode)),
                    "Bluetooth call behavior sent",
                );
            }
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            card_header(ui, "BASE STATION OLED", |_ui| {});
            ui.add_space(10.0);
            ui.label(RichText::new("OLED text").size(11.5).color(TEXT_MUTED));
            ui.add(
                egui::TextEdit::singleline(&mut self.oled_text)
                    .desired_width(ui.available_width())
                    .hint_text("COLDSTEEL"),
            );
            ui.add_space(8.0);
            let value_text = format!("{}x", self.oled_scale);
            let _ = engine_slider_row(ui, "Scale", &value_text, |ui, width| {
                let mut scale = self.oled_scale as f64;
                let response = h_slider(ui, &mut scale, 1.0..=4.0, 1.0, false, width, ACCENT);
                let next = scale.round().clamp(1.0, 4.0) as u32;
                if next != self.oled_scale {
                    self.oled_scale = next;
                }
                response
            });
            engine_row(ui, "Invert", |ui| {
                ui.checkbox(&mut self.oled_invert, "Invert OLED text");
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if button(ui, "Send to OLED", BtnKind::Primary).clicked() {
                    let text = self.oled_text.clone();
                    let scale = self.oled_scale;
                    let invert = self.oled_invert;
                    self.device_set(
                        move |app| {
                            app.with_device(|d| d.display_text_centered(&text, scale, invert))
                        },
                        "OLED updated",
                    );
                }
                if button(ui, "Restore SteelSeries UI", BtnKind::Secondary).clicked() {
                    self.device_set(|app| app.with_device(|d| d.return_to_ui()), "OLED restored");
                }
            });
            ui.add_space(8.0);
            let mixer_owns_dial = self
                .snap
                .mixer
                .info
                .as_ref()
                .map(|info| info.running)
                .unwrap_or(false);
            if mixer_owns_dial {
                ui.label(
                    RichText::new(
                        "mix run owns ChatMix reporting and the base-station icon while it is running.",
                    )
                    .size(11.0)
                    .color(TEXT_MUTED),
                );
            } else {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.chatmix_reporting, "ChatMix dial reporting");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button_sized(ui, "Apply", BtnKind::Secondary, 72.0, 28.0).clicked() {
                            let on = self.chatmix_reporting;
                            self.device_job_with(
                                move |app| app.with_device(|d| d.set_chatmix_reporting(on)),
                                move |gui, result| {
                                    let saved = if result.is_ok() {
                                        gui.desktop_cfg.chatmix_reporting = on;
                                        crate::desktop::save_config(&gui.desktop_cfg)
                                    } else {
                                        Ok(())
                                    };
                                    gui.note(result.and(saved), "ChatMix reporting sent");
                                },
                            );
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.sonar_icon, "Base-station icon");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button_sized(ui, "Apply", BtnKind::Secondary, 72.0, 28.0).clicked() {
                            let on = self.sonar_icon;
                            self.device_job_with(
                                move |app| app.with_device(|d| d.set_sonar_icon(on)),
                                move |gui, result| {
                                    let saved = if result.is_ok() {
                                        gui.desktop_cfg.sonar_icon = on;
                                        crate::desktop::save_config(&gui.desktop_cfg)
                                    } else {
                                        Ok(())
                                    };
                                    gui.note(result.and(saved), "Base-station icon state sent");
                                },
                            );
                        }
                    });
                });
            }
        });
    }

    fn sonar(&mut self, ui: &mut egui::Ui) {
        let mixer_available = self.snap.mixer.available;
        let mixer_running = self
            .snap
            .mixer
            .info
            .as_ref()
            .map(|info| info.running)
            .unwrap_or(false);
        let status_text = if !mixer_available {
            "Mixer unavailable"
        } else if mixer_running {
            "Mixer running"
        } else {
            "Mixer stopped"
        };
        let status_color = if !mixer_available {
            BAD
        } else if mixer_running {
            GOOD
        } else {
            TEXT_MUTED
        };
        page_header(ui, "Audio", "Mixer, EQ and sound modes", |ui| {
            status_pill(ui, status_text, status_color);
        });
        let tab_idx = match self.sonar_tab {
            SonarTab::Mixer => 0,
            SonarTab::Game => 1,
            SonarTab::Chat => 2,
            SonarTab::Media => 3,
            SonarTab::Aux => 4,
            SonarTab::Mic => 5,
        };
        let target = self
            .snap
            .mixer
            .info
            .as_ref()
            .and_then(|info| info.target.clone())
            .unwrap_or_else(|| "auto".into());
        let target_label = format!("Output: {}", short_device(&target));
        let mut picked = None;
        ui.horizontal(|ui| {
            picked = pill_tabs(
                ui,
                &["Mixer", "Game", "Chat", "Media", "Aux", "Mic"],
                tab_idx,
                86.0,
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(&target_label).size(11.5).color(TEXT_MUTED));
            });
        });
        if let Some(idx) = picked {
            self.sonar_tab = match idx {
                0 => SonarTab::Mixer,
                1 => SonarTab::Game,
                2 => SonarTab::Chat,
                3 => SonarTab::Media,
                4 => SonarTab::Aux,
                _ => SonarTab::Mic,
            };
            self.sonar_edit = None;
        }
        ui.add_space(10.0);
        if !mixer_available {
            let message = mixer_unavailable_message(self.snap.mixer.error.as_deref());
            ui.label(RichText::new(message).size(12.0).color(BAD));
            ui.add_space(6.0);
        }
        let mixer_controls = cfg!(target_os = "linux") || mixer_available;
        ui.add_enabled_ui(mixer_controls, |ui| match self.sonar_tab {
            SonarTab::Mixer => self.sonar_mixer(ui),
            tab => {
                if let Some(channel) = tab.channel() {
                    self.sonar_channel_page(ui, channel);
                }
            }
        });
    }

    fn update_meters(&mut self) {
        let raw = self.meters.levels();
        let mut vols = [0.0f32; 5];
        for (i, v) in vols.iter_mut().take(4).enumerate() {
            *v = self.channel_volume(i) as f32 / 100.0;
        }
        vols[4] = self.mic_volume() as f32 / 100.0;
        for i in 0..5 {
            let raw = raw[i];
            let norm = if raw > 0.0005 {
                ((20.0 * raw.log10() + 60.0) / 60.0).clamp(0.0, 1.0) * vols[i]
            } else {
                0.0
            };
            let shown = &mut self.meter_display[i];
            if norm > *shown {
                *shown = norm;
            } else {
                *shown = *shown * 0.80 + norm * 0.20;
            }
            if *shown < 0.004 {
                *shown = 0.0;
            }
        }
    }

    fn sonar_mixer(&mut self, ui: &mut egui::Ui) {
        #[cfg(target_os = "linux")]
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        let total_w = ui.available_width();
        let available_h = ui.available_height().max(320.0);
        let gap = 8.0;
        let strip_w = ((total_w - gap * 5.0) / 6.0).floor().max(140.0);
        let footer_h = 64.0;
        let strip_h = (available_h - footer_h - 28.0).max(320.0);
        let inner_h = (strip_h - 22.0).max(280.0);
        let fader_h = (strip_h - 332.0).clamp(220.0, 300.0);
        let apps_h = (inner_h - 146.0 - fader_h - 12.0).max(48.0);
        let master_level = self.meter_display[..4]
            .iter()
            .cloned()
            .fold(0.0f32, f32::max)
            * (self.master_volume() as f32 / 100.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            self.master_strip(ui, strip_w, strip_h, apps_h, fader_h, master_level);
            for (index, channel) in CHANNELS.iter().enumerate() {
                self.channel_strip(
                    ui,
                    index,
                    *channel,
                    strip_w,
                    strip_h,
                    apps_h,
                    fader_h,
                    self.meter_display[index],
                );
            }
            self.mic_strip(ui, strip_w, strip_h, apps_h, fader_h, self.meter_display[4]);
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(strip_w + gap);
            self.chatmix_bar(ui, strip_w * 2.0 + gap, footer_h);
            ui.add_space(gap);
            let controls_w =
                (total_w - (strip_w + gap) - (strip_w * 2.0 + gap) - gap).max(180.0);
            self.sonar_footer_controls(ui, controls_w, footer_h);
        });
    }

    fn master_strip(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        apps_h: f32,
        fader_h: f32,
        level: f32,
    ) {
        let color = CH_MASTER;
        let volume = self.master_volume() as i32;
        let muted = volume == 0;
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        let inner_w = ui.available_width();
                        ui.set_min_size(egui::vec2(inner_w, (height - 22.0).max(0.0)));
                        ui.set_max_width(inner_w);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.allocate_ui_with_layout(
                            egui::vec2(inner_w, 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                channel_dot(ui, color);
                                ui.label(RichText::new("MASTER").size(12.0).strong().color(color));
                            },
                        );
                        ui.add_space(8.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(inner_w, 32.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), 32.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect(
                                    rect,
                                    6.0,
                                    BG_RECESSED,
                                    egui::Stroke::new(1.0, BORDER_SUBTLE),
                                    egui::StrokeKind::Inside,
                                );
                                ui.painter().text(
                                    egui::pos2(rect.left() + 8.0, rect.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    "Headset mix",
                                    egui::FontId::proportional(11.5),
                                    TEXT_MUTED,
                                );
                            },
                        );
                        ui.add_space(6.0);
                        self.strip_device_row(ui, None, inner_w, volume);
                        ui.add_space(8.0);
                        let mut fader_value = volume;
                        let response = ui
                            .allocate_ui_with_layout(
                                egui::vec2(inner_w, fader_h),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| {
                                    volume_fader(
                                        ui,
                                        &mut fader_value,
                                        fader_h,
                                        color,
                                        muted,
                                        80,
                                        level,
                                    )
                                },
                            )
                            .inner;
                        if response.changed() {
                            self.drag_master = Some(fader_value as u8);
                            if let Some(target) = self
                                .snap
                                .mixer
                                .info
                                .as_ref()
                                .and_then(|info| info.target.clone())
                            {
                                if let Err(e) =
                                    self.app.set_sink_volume(&target, fader_value as u8)
                                {
                                    self.message = e.to_string();
                                } else if let Some(info) = self.snap.mixer.info.as_mut() {
                                    info.target_volume = Some(fader_value as u8);
                                }
                            }
                        }
                        if slider_released(&response) {
                            self.drag_master = None;
                            self.message = "Output volume updated".into();
                        }
                        if fader_value > 0 {
                            self.master_restore = fader_value as u8;
                        }
                        ui.add_space(8.0);
                        let mute_label = if muted { "Muted" } else { "Mute" };
                        let mute_kind = if muted {
                            BtnKind::Danger
                        } else {
                            BtnKind::Secondary
                        };
                        let mute_clicked = ui
                            .allocate_ui_with_layout(
                                egui::vec2(inner_w, 28.0),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| button_sized(ui, mute_label, mute_kind, 76.0, 28.0),
                            )
                            .inner
                            .clicked();
                        if mute_clicked {
                            let next = if fader_value == 0 {
                                self.master_restore.max(1)
                            } else {
                                0
                            };
                            if let Some(target) = self
                                .snap
                                .mixer
                                .info
                                .as_ref()
                                .and_then(|info| info.target.clone())
                            {
                                match self.app.set_sink_volume(&target, next) {
                                    Ok(()) => {
                                        if let Some(info) = self.snap.mixer.info.as_mut() {
                                            info.target_volume = Some(next);
                                        }
                                        self.push_toast(if next == 0 {
                                            "Master muted".into()
                                        } else {
                                            "Master unmuted".into()
                                        });
                                        self.last_master_mute = next == 0;
                                    }
                                    Err(e) => self.message = e.to_string(),
                                }
                            }
                        }
                        ui.add_space(8.0);
                        self.apps_box(ui, "master", inner_w, apps_h, color);
                    });
            },
        );
    }

    fn channel_strip(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        channel: &str,
        width: f32,
        height: f32,
        apps_h: f32,
        fader_h: f32,
        level: f32,
    ) {
        let color = channel_color(channel);
        let title = channel_title(channel);
        let volume = self.channel_volume(index);
        let muted = volume == 0;
        let tab = sonar_tab_for_channel(channel);
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                let strip_response = egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        let inner_w = ui.available_width();
                        ui.set_min_size(egui::vec2(inner_w, (height - 22.0).max(0.0)));
                        ui.set_max_width(inner_w);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.allocate_ui_with_layout(
                            egui::vec2(inner_w, 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                channel_dot(ui, color);
                                ui.label(RichText::new(title).size(12.0).strong().color(color));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if button_sized(ui, "EQ", BtnKind::Ghost, 34.0, 22.0)
                                            .clicked()
                                        {
                                            self.sonar_tab = tab;
                                            self.sonar_edit = None;
                                        }
                                    },
                                );
                            },
                        );
                        ui.add_space(8.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(inner_w, 32.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| self.preset_combo(ui, channel, (inner_w - 8.0).max(40.0)),
                        );
                        ui.add_space(6.0);
                        self.strip_device_row(ui, Some(channel), inner_w, volume);
                        ui.add_space(8.0);
                        let mut fader_value = volume;
                        let response = ui
                            .allocate_ui_with_layout(
                                egui::vec2(inner_w, fader_h),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| {
                                    volume_fader(
                                        ui,
                                        &mut fader_value,
                                        fader_h,
                                        color,
                                        muted,
                                        100,
                                        level,
                                    )
                                },
                            )
                            .inner;
                        if response.changed() {
                            self.drag_channel[index] = Some(fader_value);
                            match self.app.set_channel_volume(channel, fader_value) {
                                Ok(state) => {
                                    self.snap.mixer.state = state;
                                    self.message =
                                        format!("{} volume {fader_value}%", channel_title(channel));
                                }
                                Err(e) => self.message = e.to_string(),
                            }
                        }
                        if slider_released(&response) {
                            self.drag_channel[index] = None;
                        }
                        if fader_value > 0 {
                            self.channel_restore[index] = fader_value;
                        }
                        ui.add_space(8.0);
                        let mute_label = if muted { "Muted" } else { "Mute" };
                        let mute_kind = if muted {
                            BtnKind::Danger
                        } else {
                            BtnKind::Secondary
                        };
                        let mute_clicked = ui
                            .allocate_ui_with_layout(
                                egui::vec2(inner_w, 28.0),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| button_sized(ui, mute_label, mute_kind, 76.0, 28.0),
                            )
                            .inner
                            .clicked();
                        if mute_clicked {
                            let next = if fader_value == 0 {
                                self.channel_restore[index].max(1)
                            } else {
                                0
                            };
                            match self.app.set_channel_volume(channel, next) {
                                Ok(state) => {
                                    self.snap.mixer.state = state;
                                    self.push_toast(if next == 0 {
                                        format!("{} muted", channel_title(channel))
                                    } else {
                                        format!("{} unmuted", channel_title(channel))
                                    });
                                    self.last_channel_mute[index] = next == 0;
                                }
                                Err(e) => self.message = e.to_string(),
                            }
                        }
                        ui.add_space(8.0);
                        self.apps_box(ui, channel, inner_w, apps_h, color);
                    });
                let rect = strip_response.response.rect;
                if let Some(drag) = egui::DragAndDrop::payload::<StreamDrag>(ui.ctx()) {
                    let over = ui
                        .input(|i| i.pointer.hover_pos())
                        .map(|pos| rect.contains(pos))
                        .unwrap_or(false);
                    if over {
                        ui.painter().rect_stroke(
                            rect,
                            10.0,
                            egui::Stroke::new(2.0, color),
                            egui::StrokeKind::Inside,
                        );
                        if ui.input(|i| i.pointer.any_released()) {
                            egui::DragAndDrop::take_payload::<StreamDrag>(ui.ctx());
                            self.route_stream(
                                drag.index,
                                &drag.name,
                                drag.app_key.as_deref(),
                                channel,
                            );
                        }
                    }
                }
            },
        );
    }

    fn mic_strip(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        height: f32,
        apps_h: f32,
        fader_h: f32,
        level: f32,
    ) {
        let color = CH_MIC;
        let volume = self.mic_volume() as i32;
        let muted = volume == 0;
        let has_source = self
            .snap
            .mixer
            .info
            .as_ref()
            .and_then(|info| info.mic_source.as_ref())
            .is_some();
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        let inner_w = ui.available_width();
                        ui.set_min_size(egui::vec2(inner_w, (height - 22.0).max(0.0)));
                        ui.set_max_width(inner_w);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.allocate_ui_with_layout(
                            egui::vec2(inner_w, 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                channel_dot(ui, color);
                                ui.label(RichText::new("MIC").size(12.0).strong().color(color));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if button_sized(ui, "EQ", BtnKind::Ghost, 34.0, 22.0)
                                            .clicked()
                                        {
                                            self.sonar_tab = SonarTab::Mic;
                                            self.sonar_edit = None;
                                        }
                                    },
                                );
                            },
                        );
                        ui.add_space(8.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(inner_w, 32.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| self.preset_combo(ui, "mic", (inner_w - 8.0).max(40.0)),
                        );
                        ui.add_space(6.0);
                        self.strip_device_row(ui, Some("mic"), inner_w, volume);
                        ui.add_space(8.0);
                        let mut fader_value = volume;
                        let response = ui
                            .add_enabled_ui(has_source, |ui| {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(inner_w, fader_h),
                                    egui::Layout::top_down(egui::Align::Center),
                                    |ui| {
                                        volume_fader(
                                            ui,
                                            &mut fader_value,
                                            fader_h,
                                            color,
                                            muted,
                                            100,
                                            level,
                                        )
                                    },
                                )
                                .inner
                            })
                            .inner;
                        if response.changed() {
                            self.drag_mic = Some(fader_value as u8);
                            if let Some(source) = self
                                .snap
                                .mixer
                                .info
                                .as_ref()
                                .and_then(|info| info.mic_source.clone())
                            {
                                if let Err(e) =
                                    self.app.set_source_volume(&source, fader_value as u8)
                                {
                                    self.message = e.to_string();
                                } else if let Some(info) = self.snap.mixer.info.as_mut() {
                                    info.mic_volume = Some(fader_value as u8);
                                }
                            }
                        }
                        if slider_released(&response) {
                            self.drag_mic = None;
                            self.message = "Microphone volume updated".into();
                        }
                        if fader_value > 0 {
                            self.mic_restore = fader_value as u8;
                        }
                        ui.add_space(8.0);
                        let mute_label = if muted { "Muted" } else { "Mute" };
                        let mute_kind = if muted {
                            BtnKind::Danger
                        } else {
                            BtnKind::Secondary
                        };
                        let mute_clicked = ui
                            .add_enabled_ui(has_source, |ui| {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(inner_w, 28.0),
                                    egui::Layout::top_down(egui::Align::Center),
                                    |ui| button_sized(ui, mute_label, mute_kind, 76.0, 28.0),
                                )
                                .inner
                            })
                            .inner
                            .clicked();
                        if mute_clicked {
                            let next = if fader_value == 0 {
                                self.mic_restore.max(1)
                            } else {
                                0
                            };
                            if let Some(source) = self
                                .snap
                                .mixer
                                .info
                                .as_ref()
                                .and_then(|info| info.mic_source.clone())
                            {
                                match self.app.set_source_volume(&source, next) {
                                    Ok(()) => {
                                        if let Some(info) = self.snap.mixer.info.as_mut() {
                                            info.mic_volume = Some(next);
                                        }
                                        self.push_toast(if next == 0 {
                                            "Microphone muted".into()
                                        } else {
                                            "Microphone unmuted".into()
                                        });
                                        self.last_mic_mute = next == 0;
                                    }
                                    Err(e) => self.message = e.to_string(),
                                }
                            }
                        }
                        ui.add_space(8.0);
                        self.apps_box(ui, "mic", inner_w, apps_h, color);
                    });
            },
        );
    }

    fn strip_device_row(
        &mut self,
        ui: &mut egui::Ui,
        channel: Option<&str>,
        width: f32,
        volume: i32,
    ) {
        let combo_w = (width - 54.0).max(44.0);
        ui.allocate_ui_with_layout(
            egui::vec2(width, 32.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                match channel {
                    None => {
                        let target = self
                            .snap
                            .mixer
                            .info
                            .as_ref()
                            .and_then(|info| info.target.clone())
                            .unwrap_or_else(|| "auto".into());
                        let name = short_device(&target);
                        let label = ellipsize(ui, &name, combo_w - 14.0, 12.0);
                        let (rect, _) = ui
                            .allocate_exact_size(egui::vec2(combo_w, 32.0), egui::Sense::hover());
                        ui.painter().rect(
                            rect,
                            6.0,
                            BG_ELEVATED,
                            egui::Stroke::new(1.0, BORDER_SUBTLE),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            egui::pos2(rect.left() + 8.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            label,
                            egui::FontId::proportional(12.0),
                            TEXT_MUTED,
                        );
                    }
                    Some("mic") => {
                        ui.allocate_ui_with_layout(
                            egui::vec2(combo_w, 32.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_min_width(combo_w);
                                ui.set_max_width(combo_w);
                                self.mic_device_combo(ui, combo_w);
                            },
                        );
                    }
                    Some(name) => {
                        ui.allocate_ui_with_layout(
                            egui::vec2(combo_w, 32.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_min_width(combo_w);
                                ui.set_max_width(combo_w);
                                self.channel_device_combo(ui, name, combo_w);
                            },
                        );
                    }
                }
                let pct_color = if volume == 0 { BAD } else { TEXT_PRIMARY };
                ui.allocate_ui_with_layout(
                    egui::vec2(38.0, 32.0),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(format!("{volume}%"))
                                .size(12.5)
                                .strong()
                                .monospace()
                                .color(pct_color),
                        );
                    },
                );
            },
        );
    }

    fn apps_box(
        &mut self,
        ui: &mut egui::Ui,
        scope: &str,
        width: f32,
        height: f32,
        color: Color32,
    ) {
        let streams = self
            .snap
            .mixer
            .info
            .as_ref()
            .map(|info| info.streams.clone())
            .unwrap_or_default();
        let filtered: Vec<mixer::StreamInfo> = streams
            .into_iter()
            .filter(|stream| {
                if scope == "master" {
                    stream.channel.is_none()
                } else {
                    stream.channel.as_deref() == Some(scope)
                }
            })
            .collect();
        let title = if scope == "master" { "TO ROUTE" } else { "APPS" };
        egui::Frame::new()
            .fill(BG_RECESSED)
            .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                let inner_w = (width - 18.0).max(40.0);
                let inner_h = (height - 18.0).max(40.0);
                ui.set_min_size(egui::vec2(inner_w, inner_h));
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(
                    RichText::new(title)
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                let scroll_h = (inner_h - 22.0).max(16.0);
                egui::ScrollArea::vertical()
                    .id_salt(format!("apps-{scope}"))
                    .max_height(scroll_h)
                    .show(ui, |ui| {
                        let chip_w = (inner_w - 8.0).max(40.0);
                        ui.set_min_width(chip_w);
                        if filtered.is_empty() {
                            ui.label(
                                RichText::new(if scope == "master" {
                                    "All routed"
                                } else {
                                    "No apps"
                                })
                                .size(11.0)
                                .color(TEXT_MUTED),
                            );
                        } else {
                            for stream in &filtered {
                                self.stream_chip(ui, stream, scope, chip_w, color);
                            }
                        }
                    });
            });
    }

    fn stream_chip(
        &mut self,
        ui: &mut egui::Ui,
        stream: &mixer::StreamInfo,
        scope: &str,
        width: f32,
        color: Color32,
    ) {
        let index = stream.index;
        let title = stream.name.clone();
        let app_key = stream.app_key.clone();
        let current = stream.channel.clone();
        let mut chosen = current.clone();
        let name = ellipsize(ui, &stream.name, (width - 16.0).max(24.0), 12.0);
        let text_color = if scope == "master" { TEXT_MUTED } else { color };
        let drag = StreamDrag {
            index,
            name: title.clone(),
            app_key: app_key.clone(),
        };
        let drag_response = ui.dnd_drag_source(egui::Id::unique(("stream-drag", index)), drag, |ui| {
            egui::ComboBox::from_id_salt(format!("stream-{}", index))
                .selected_text(RichText::new(name).size(12.0).color(text_color))
                .width(width)
                .truncate()
                .show_ui(ui, |ui| {
                    for channel in CHANNELS {
                        let label = format!("Route to {}", channel_title(channel));
                        ui.selectable_value(&mut chosen, Some((*channel).to_string()), label);
                    }
                });
        });
        drag_response.response.on_hover_text("Drag to a channel strip, or click to route");
        if chosen != current {
            if let Some(channel) = &chosen {
                self.route_stream(index, &title, app_key.as_deref(), channel);
            }
        }
    }

    fn route_stream(
        &mut self,
        index: u32,
        name: &str,
        app_key: Option<&str>,
        channel: &str,
    ) {
        let current = self
            .snap
            .mixer
            .info
            .as_ref()
            .and_then(|info| info.streams.iter().find(|s| s.index == index))
            .and_then(|s| s.channel.clone());
        if current.as_deref() == Some(channel) {
            return;
        }
        match self.app.move_stream(index, channel) {
            Ok(()) => {
                if let Some(info) = self.snap.mixer.info.as_mut() {
                    if let Some(item) = info.streams.iter_mut().find(|s| s.index == index) {
                        item.channel = Some(channel.to_string());
                    }
                }
                let app_key = app_key.filter(|key| !key.is_empty());
                let saved = match app_key {
                    Some(app_key) => match self.app.set_app_route(app_key, channel) {
                        Ok(state) => {
                            self.snap.mixer.state = state;
                            Ok(())
                        }
                        Err(e) => Err(e.to_string()),
                    },
                    None => Ok(()),
                };
                match saved {
                    Ok(()) => {
                        self.message = format!("{} routed to {}", name, channel_title(channel));
                    }
                    Err(e) => self.message = e,
                }
            }
            Err(e) => self.message = e.to_string(),
        }
    }

    fn sonar_channel_page(&mut self, ui: &mut egui::Ui, channel: &str) {
        let color = channel_color(channel);
        let mut fx = self
            .sonar_edit
            .clone()
            .or_else(|| self.snap.mixer.state.sonar.get(channel).cloned())
            .unwrap_or_else(ChannelFx::flat);
        if matches!(channel, "game" | "media" | "aux") {
            card(ui, |ui| {
                card_header(ui, "SPATIAL AUDIO", |ui| {
                    status_pill(
                        ui,
                        if fx.spatial { "On" } else { "Off" },
                        if fx.spatial { GOOD } else { TEXT_MUTED },
                    );
                    status_pill(
                        ui,
                        if spatial_azimuths_default(&fx.spatial_azimuth) {
                            "Default"
                        } else {
                            "Custom"
                        },
                        TEXT_MUTED,
                    );
                });
                ui.add_space(8.0);
                let mut spatial = fx.spatial;
                if ui.checkbox(&mut spatial, "Enable Spatial Audio").changed() {
                    fx.spatial = spatial;
                    self.apply_spatial(channel, &fx);
                }
                if fx.spatial {
                    ui.label(
                        RichText::new("7 virtual speakers · 0° front, 90° left")
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);
                    let inner_w = ui.available_width();
                    let col_w = ((inner_w - 14.0) / 2.0).floor().max(110.0);
                    let mut spatial_changed = false;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        let r1 = slider_field(
                            ui,
                            "Distance",
                            &mut fx.spatial_distance,
                            0.2,
                            8.0,
                            true,
                            0.1,
                            1,
                            " m",
                            col_w,
                            color,
                        );
                        spatial_changed |= slider_released(&r1);
                        let r2 = slider_field(
                            ui,
                            "Immersion",
                            &mut fx.spatial_immersion,
                            0.0,
                            1.0,
                            false,
                            0.01,
                            2,
                            "",
                            col_w,
                            color,
                        );
                        spatial_changed |= slider_released(&r2);
                    });
                    if spatial_changed {
                        self.apply_spatial(channel, &fx);
                    }
                    ui.add_space(4.0);
                    let mut moved = false;
                    let mut reset = false;
                    egui::CollapsingHeader::new("Speaker azimuths")
                        .id_salt(format!("spatial-speakers-{channel}"))
                        .default_open(false)
                        .show(ui, |ui| {
                            moved |= spatial_group_row(
                                ui,
                                "Front",
                                &mut fx.spatial_azimuth,
                                &[0, 2, 1],
                                color,
                            );
                            moved |= spatial_group_row(
                                ui,
                                "Sides",
                                &mut fx.spatial_azimuth,
                                &[5, 6],
                                color,
                            );
                            moved |= spatial_group_row(
                                ui,
                                "Rear",
                                &mut fx.spatial_azimuth,
                                &[3, 4],
                                color,
                            );
                            if button(ui, "Reset to defaults", BtnKind::Secondary).clicked() {
                                reset = true;
                            }
                        });
                    if reset {
                        fx.spatial_azimuth = sonar::default_spatial_azimuth();
                        self.apply_channel_fx(channel, &fx);
                    } else if moved {
                        self.apply_channel_fx(channel, &fx);
                    }
                } else {
                    ui.label(
                        RichText::new("Enable for HRTF positional audio on this channel.")
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                }
            });
            ui.add_space(12.0);
        }
        if channel == "mic" {
            card(ui, |ui| {
                card_header(ui, "MICROPHONE PROCESSING", |_ui| {});
                ui.add_space(8.0);
                let mut suppression = self.snap.mixer.state.mic_noise_suppression;
                if ui
                    .checkbox(&mut suppression, "Noise suppression (RNNoise)")
                    .changed()
                {
                    match self.app.set_mic_noise_suppression(suppression) {
                        Ok(state) => {
                            self.snap.mixer.state = state;
                            self.message = if suppression {
                                "Noise suppression enabled".into()
                            } else {
                                "Noise suppression disabled".into()
                            };
                        }
                        Err(e) => self.message = e.to_string(),
                    }
                }
                if !mixer::rnnoise_ladspa_available() {
                    ui.label(
                        RichText::new("Install noise-suppression-for-voice to enable RNNoise.")
                            .size(11.0)
                            .color(TEXT_MUTED),
                    );
                }
            });
            ui.add_space(12.0);
        }
        card(ui, |ui| {
            card_header(ui, "PRESET", |_ui| {});
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                self.preset_combo(ui, channel, 260.0);
                if button(ui, "Manage on Profiles page", BtnKind::Secondary).clicked() {
                    self.open_profiles_for_channel(channel);
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Built-in and custom per-channel sound presets. Edit, save, rename, or delete them on the Profiles page; whole mixer/headset setups live on the Setups page.",
                )
                .size(11.0)
                .color(TEXT_MUTED),
            );
        });
        ui.add_space(12.0);
        if channel != "mic" {
            card(ui, |ui| {
                card_header(ui, "SOUND MODE", |_ui| {});
                ui.add_space(10.0);
                let col_w = ((ui.available_width() - 28.0) / 3.0).floor().max(100.0);
                let mut apply = false;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    let r1 = slider_field(
                        ui,
                        "Bass",
                        &mut fx.bass,
                        -12.0,
                        12.0,
                        false,
                        0.5,
                        1,
                        " dB",
                        col_w,
                        color,
                    );
                    apply |= slider_released(&r1);
                    let r2 = slider_field(
                        ui,
                        "Voice",
                        &mut fx.voice,
                        -12.0,
                        12.0,
                        false,
                        0.5,
                        1,
                        " dB",
                        col_w,
                        color,
                    );
                    apply |= slider_released(&r2);
                    let r3 = slider_field(
                        ui,
                        "Treble",
                        &mut fx.treble,
                        -12.0,
                        12.0,
                        false,
                        0.5,
                        1,
                        " dB",
                        col_w,
                        color,
                    );
                    apply |= slider_released(&r3);
                });
                if apply {
                    fx.preset = "Custom".into();
                    self.apply_channel_fx(channel, &fx);
                }
            });
            ui.add_space(12.0);
        }
        card(ui, |ui| {
            card_header(ui, "EQUALIZER", |ui| {
                status_pill(
                    ui,
                    &format!("Filter {}", self.selected_filter + 1),
                    TEXT_MUTED,
                );
            });
            ui.add_space(10.0);
            let mut eq_apply = draw_eq_curve_edit(ui, &mut fx, color, &mut self.selected_filter);
            ui.add_space(4.0);
            ui.label(
                RichText::new("Drag points to adjust. Click the curve to add a band.")
                    .size(11.0)
                    .color(TEXT_MUTED),
            );
            if hw_eq_non_flat(self.eq_preset, &self.eq_bands) && fx_has_software_eq(&fx) {
                ui.add_space(6.0);
                ui.label(RichText::new(EQ_STACK_WARNING).size(11.0).color(WARN));
            }
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for (i, filter) in fx.filters.iter().enumerate() {
                    let selected = self.selected_filter == i;
                    let label = if filter.enabled {
                        format!("{}  {:.0} Hz", i + 1, filter.freq)
                    } else {
                        format!("{}  off", i + 1)
                    };
                    if filter_chip(ui, &label, selected, color).clicked() {
                        self.selected_filter = i;
                    }
                }
            });
            ui.add_space(10.0);
            if let Some(filter) = fx.filters.get_mut(self.selected_filter) {
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut filter.enabled, "Enabled").changed() {
                        eq_apply = true;
                    }
                    egui::ComboBox::from_id_salt(format!("ftype-{channel}"))
                        .selected_text(filter.kind.label())
                        .width(150.0)
                        .truncate()
                        .show_ui(ui, |ui| {
                            for kind in [
                                FilterType::Peaking,
                                FilterType::LowShelf,
                                FilterType::HighShelf,
                                FilterType::LowPass,
                                FilterType::HighPass,
                                FilterType::Notch,
                            ] {
                                if ui
                                    .selectable_value(&mut filter.kind, kind, kind.label())
                                    .changed()
                                {
                                    eq_apply = true;
                                }
                            }
                        });
                });
                ui.add_space(8.0);
                let col_w = ((ui.available_width() - 28.0) / 3.0).floor().max(100.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    let r1 = slider_field(
                        ui,
                        "Frequency",
                        &mut filter.freq,
                        20.0,
                        20000.0,
                        true,
                        0.0,
                        0,
                        " Hz",
                        col_w,
                        color,
                    );
                    if slider_released(&r1) {
                        eq_apply = true;
                    }
                    let r2 = slider_field(
                        ui,
                        "Gain",
                        &mut filter.gain,
                        -12.0,
                        12.0,
                        false,
                        0.0,
                        1,
                        " dB",
                        col_w,
                        color,
                    );
                    if slider_released(&r2) {
                        eq_apply = true;
                    }
                    let r3 = slider_field(
                        ui,
                        "Q",
                        &mut filter.q,
                        0.5,
                        10.0,
                        false,
                        0.0,
                        2,
                        "",
                        col_w,
                        color,
                    );
                    if slider_released(&r3) {
                        eq_apply = true;
                    }
                });
            }
            if eq_apply {
                fx.preset = "Custom".into();
                self.apply_channel_fx(channel, &fx);
            }
        });
        self.sonar_edit = Some(fx);
    }

    fn apply_channel_fx(&mut self, channel: &str, fx: &ChannelFx) {
        match self.app.set_channel_fx(channel, fx.clone()) {
            Ok(state) => {
                self.snap.mixer.state = state;
                self.sonar_edit = Some(fx.clone());
                self.note(Ok(()), "Channel audio updated");
            }
            Err(e) => self.message = e.to_string(),
        }
    }

    fn apply_spatial(&mut self, channel: &str, fx: &ChannelFx) {
        match self.app.set_channel_spatial(
            channel,
            fx.spatial,
            Some(fx.spatial_distance),
            Some(fx.spatial_immersion),
        ) {
            Ok(state) => {
                self.snap.mixer.state = state;
                self.sonar_edit = Some(fx.clone());
                self.message = "Spatial audio updated".into();
            }
            Err(e) => self.message = e.to_string(),
        }
    }

    fn preset_combo(&mut self, ui: &mut egui::Ui, channel: &str, width: f32) {
        let current = self
            .snap
            .mixer
            .state
            .sonar
            .get(channel)
            .map(|fx| fx.preset.clone())
            .unwrap_or_else(|| "Flat".into());
        let names = {
            let lib = self.preset_lib();
            library_preset_names(lib, channel)
        };
        let mut chosen = current.clone();
        egui::ComboBox::from_id_salt(format!("preset-{channel}"))
            .selected_text(&current)
            .width(width)
            .truncate()
            .show_ui(ui, |ui| {
                for name in names {
                    let label = name.clone();
                    ui.selectable_value(&mut chosen, name, label);
                }
            });
        if chosen != current {
            match self.app.set_channel_preset(channel, &chosen) {
                Ok(state) => {
                    self.snap.mixer.state = state;
                    self.sonar_edit = self.snap.mixer.state.sonar.get(channel).cloned();
                    self.note(Ok(()), "Channel preset applied");
                }
                Err(e) => self.message = e.to_string(),
            }
        }
    }

    fn channel_device_combo(&mut self, ui: &mut egui::Ui, channel: &str, width: f32) {
        let current = self
            .snap
            .mixer
            .state
            .channel_targets
            .get(channel)
            .map(|s| s.to_string())
            .unwrap_or_else(|| "follow".into());
        let mut chosen = current.clone();
        let selected = if current == "follow" {
            let resolved = self
                .snap
                .mixer
                .info
                .as_ref()
                .and_then(|info| info.channel_targets.get(channel).cloned())
                .or_else(|| self.snap.mixer.state.target.clone())
                .unwrap_or_else(|| "auto".into());
            format!("Master · {}", short_device(&resolved))
        } else {
            short_device(&current)
        };
        egui::ComboBox::from_id_salt(format!("device-{channel}"))
            .selected_text(selected)
            .width(width)
            .truncate()
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut chosen, "follow".into(), "Follow master");
                for sink in &self.snap.mixer.sinks {
                    ui.selectable_value(&mut chosen, sink.clone(), short_device(sink));
                }
            });
        if chosen != current {
            let sink = if chosen == "follow" {
                None
            } else {
                Some(chosen.as_str())
            };
            match self.app.set_channel_target(channel, sink) {
                Ok(state) => {
                    self.snap.mixer.state = state;
                    self.note(Ok(()), "Channel output saved");
                }
                Err(e) => self.message = e.to_string(),
            }
        }
    }

    fn mic_device_combo(&mut self, ui: &mut egui::Ui, width: f32) {
        let current = self
            .snap
            .mixer
            .info
            .as_ref()
            .and_then(|i| i.mic_source.clone())
            .unwrap_or_else(|| "No microphone".into());
        let mut chosen = current.clone();
        egui::ComboBox::from_id_salt("mic-source-page")
            .selected_text(short_device(&current))
            .width(width)
            .truncate()
            .show_ui(ui, |ui| {
                if let Some(info) = &self.snap.mixer.info {
                    for source in &info.sources {
                        ui.selectable_value(&mut chosen, source.clone(), short_device(source));
                    }
                }
            });
        if chosen != current && chosen != "No microphone" {
            let result = self
                .app
                .set_default_source(&chosen)
                .map_err(|e| e.to_string());
            self.note(result, "Microphone source updated");
        }
    }

    fn chatmix_bar(&mut self, ui: &mut egui::Ui, width: f32, height: f32) {
        let game = self.snap.mixer.state.channels.game.clamp(0, 100) as u8;
        let chat = self.snap.mixer.state.channels.chat.clamp(0, 100) as u8;
        let mut balance = mixer::balance_from_levels(game, chat);
        let mut response = None;
        let inner_w = (width - 22.0).max(80.0);
        let inner_h = (height - 22.0).max(30.0);
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_size(egui::vec2(inner_w, inner_h));
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.allocate_ui_with_layout(
                            egui::vec2(inner_w, 16.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.label(RichText::new("Game").size(11.5).strong().color(CH_GAME));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new("Chat")
                                                .size(11.5)
                                                .strong()
                                                .color(CH_CHAT),
                                        );
                                    },
                                );
                            },
                        );
                        let resp = chatmix_slider(ui, &mut balance, inner_w);
                        response = Some(resp);
                    });
            },
        );
        if let Some(resp) = response {
            if resp.changed() {
                match self.app.set_balance(balance) {
                    Ok((state, _, _)) => {
                        self.snap.mixer.state = state;
                        self.message = "ChatMix updated".into();
                    }
                    Err(e) => self.message = e.to_string(),
                }
            }
        }
    }

    fn sonar_footer_controls(&mut self, ui: &mut egui::Ui, width: f32, height: f32) {
        let mode = self.snap.mixer.state.dial_mode;
        let selected = if matches!(mode, DialMode::Chatmix) { 0 } else { 1 };
        let target = self
            .snap
            .mixer
            .info
            .as_ref()
            .and_then(|info| info.target.clone())
            .unwrap_or_else(|| "auto".into());
        let mut picked = None;
        let inner_w = (width - 22.0).max(80.0);
        let inner_h = (height - 22.0).max(30.0);
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::Frame::new()
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_size(egui::vec2(inner_w, inner_h));
                        ui.with_layout(
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(RichText::new("Dial mode").size(12.0).color(TEXT_MUTED));
                                picked = segmented(ui, &["ChatMix", "Volume"], selected, 168.0);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let max_w = (ui.available_width() - 4.0).max(40.0);
                                        let out = format!("Output: {}", short_device(&target));
                                        let shown = ellipsize(ui, &out, max_w, 12.0);
                                        ui.label(
                                            RichText::new(shown).size(12.0).color(TEXT_MUTED),
                                        );
                                    },
                                );
                            },
                        );
                    });
            },
        );
        if let Some(idx) = picked {
            let new_mode = if idx == 0 {
                DialMode::Chatmix
            } else {
                DialMode::Volume
            };
            match self.app.set_dial_mode(new_mode) {
                Ok(state) => {
                    self.snap.mixer.state = state;
                    self.message = "Dial mode updated".into();
                }
                Err(e) => self.message = e.to_string(),
            }
        }
    }

    fn master_volume(&self) -> u8 {
        self.drag_master.unwrap_or_else(|| {
            self.snap
                .mixer
                .info
                .as_ref()
                .and_then(|i| i.target_volume)
                .unwrap_or(0)
        })
    }

    fn channel_volume(&self, index: usize) -> i32 {
        self.drag_channel[index].unwrap_or_else(|| {
            CHANNELS
                .get(index)
                .and_then(|channel| self.snap.mixer.state.channels.get(channel))
                .unwrap_or(100)
        })
    }

    fn mic_volume(&self) -> u8 {
        self.drag_mic.unwrap_or_else(|| {
            self.snap
                .mixer
                .info
                .as_ref()
                .and_then(|i| i.mic_volume)
                .unwrap_or(0)
        })
    }


    fn open_profiles_for_channel(&mut self, channel: &str) {
        self.page = Page::Profiles;
        self.profiles_channel = channel.to_string();
        self.load_current_channel_preset();
    }

    fn load_current_channel_preset(&mut self) {
        let channel = self.profiles_channel.clone();
        let lib_path = presets::presets_path();
        let current = self
            .snap
            .mixer
            .state
            .sonar
            .get(&channel)
            .map(|fx| fx.preset.clone())
            .unwrap_or_else(|| "Flat".into());
        let names = presets::preset_names(&channel, &lib_path);
        let selected = if names.iter().any(|name| name == &current) {
            current
        } else {
            "Flat".to_string()
        };
        self.load_preset_draft(&selected);
    }

    fn load_preset_draft(&mut self, name: &str) {
        let channel = self.profiles_channel.clone();
        let lib_path = presets::presets_path();
        let fx = if name == "Custom" {
            self.snap
                .mixer
                .state
                .sonar
                .get(&channel)
                .cloned()
                .unwrap_or_else(ChannelFx::flat)
        } else {
            presets::lookup(&channel, name, &lib_path).unwrap_or_else(ChannelFx::flat)
        };
        self.preset_selected = name.to_string();
        self.preset_draft = fx;
        self.preset_dirty = false;
        self.preset_filter = self.preset_filter.min(9);
        self.preset_rename.clear();
        self.preset_delete_confirm = false;
        self.preset_creating = false;
        self.preset_row_delete = None;
        if presets::is_builtin_preset(&channel, name) {
            self.preset_name = format!("{name} Custom");
        } else {
            self.preset_name = name.to_string();
        }
    }

    fn start_new_profile(&mut self) {
        self.preset_creating = true;
        self.preset_draft = ChannelFx::flat();
        self.preset_dirty = false;
        self.preset_filter = 0;
        self.preset_name.clear();
        self.preset_rename.clear();
        self.preset_overwrite = false;
        self.preset_delete_confirm = false;
        self.preset_row_delete = None;
    }

    fn cancel_new_profile(&mut self) {
        self.preset_creating = false;
        let channel = self.profiles_channel.clone();
        let lib_path = presets::presets_path();
        let names = presets::preset_names(&channel, &lib_path);
        let selected = if names.iter().any(|name| name == &self.preset_selected) {
            self.preset_selected.clone()
        } else {
            "Flat".to_string()
        };
        self.load_preset_draft(&selected);
    }

    fn delete_profile_preset_row(&mut self, channel: &str, name: &str) {
        let lib_path = presets::presets_path();
        match presets::delete_preset(&lib_path, channel, name) {
            Ok(()) => {
                self.preset_row_delete = None;
                let was_applied = self
                    .snap
                    .mixer
                    .state
                    .sonar
                    .get(channel)
                    .map(|fx| fx.preset.as_str() == name)
                    .unwrap_or(false);
                if was_applied {
                    match self.app.set_channel_preset(channel, "Flat") {
                        Ok(state) => {
                            self.snap.mixer.state = state;
                            self.sonar_edit = self.snap.mixer.state.sonar.get(channel).cloned();
                        }
                        Err(e) => self.message = e.to_string(),
                    }
                }
                self.preset_creating = false;
                self.load_preset_draft("Flat");
                self.note(
                    Ok(()),
                    &format!("Deleted preset \"{name}\" and selected Flat"),
                );
            }
            Err(e) => self.message = e,
        }
    }

    fn apply_profile_draft(&mut self, channel: &str) {
        let selected = self.preset_selected.clone();
        if !self.preset_dirty {
            match self.app.set_channel_preset(channel, &selected) {
                Ok(state) => {
                    self.snap.mixer.state = state;
                    self.sonar_edit = self.snap.mixer.state.sonar.get(channel).cloned();
                    self.note(
                        Ok(()),
                        &format!("Applied preset \"{selected}\" to {}", channel_title(channel)),
                    );
                }
                Err(e) => self.message = e.to_string(),
            }
            return;
        }
        let current = self
            .snap
            .mixer
            .state
            .sonar
            .get(channel)
            .cloned()
            .unwrap_or_else(ChannelFx::flat);
        let mut fx = self.preset_draft.clone();
        fx.spatial = current.spatial;
        fx.spatial_distance = current.spatial_distance;
        fx.spatial_immersion = current.spatial_immersion;
        fx.spatial_azimuth = current.spatial_azimuth;
        fx.preset = "Custom".into();
        match self.app.set_channel_fx(channel, fx) {
            Ok(state) => {
                self.snap.mixer.state = state;
                self.sonar_edit = self.snap.mixer.state.sonar.get(channel).cloned();
                self.note(
                    Ok(()),
                    &format!("Applied modified sound to {}", channel_title(channel)),
                );
            }
            Err(e) => self.message = e.to_string(),
        }
    }

    fn save_profile_custom(&mut self, channel: &str, lib_path: &Path) {
        let name = self.preset_name.trim().to_string();
        if name.is_empty() {
            self.message = "Enter a custom preset name".into();
            return;
        }
        let current = self
            .snap
            .mixer
            .state
            .sonar
            .get(channel)
            .cloned()
            .unwrap_or_else(ChannelFx::flat);
        let mut fx = self.preset_draft.clone();
        fx.spatial = current.spatial;
        fx.spatial_distance = current.spatial_distance;
        fx.spatial_immersion = current.spatial_immersion;
        fx.spatial_azimuth = current.spatial_azimuth;
        match presets::save_preset(lib_path, channel, &name, &fx, self.preset_overwrite) {
            Ok(saved) => match self.app.set_channel_preset(channel, &saved) {
                Ok(state) => {
                    self.snap.mixer.state = state;
                    self.sonar_edit = self.snap.mixer.state.sonar.get(channel).cloned();
                    self.load_preset_draft(&saved);
                    self.note(
                        Ok(()),
                        &format!("Saved and applied custom preset \"{saved}\""),
                    );
                }
                Err(e) => self.message = e.to_string(),
            },
            Err(e) => {
                self.message = if e.contains("already exists") {
                    format!("{e}. Tick Overwrite to replace it.")
                } else {
                    e
                };
            }
        }
    }

    fn save_profile_changes(&mut self, channel: &str, lib_path: &Path) {
        let selected = self.preset_selected.clone();
        let mut fx = self.preset_draft.clone();
        fx.preset = selected.clone();
        match presets::save_preset(lib_path, channel, &selected, &fx, true) {
            Ok(saved) => match self.app.set_channel_preset(channel, &saved) {
                Ok(state) => {
                    self.snap.mixer.state = state;
                    self.sonar_edit = self.snap.mixer.state.sonar.get(channel).cloned();
                    self.load_preset_draft(&saved);
                    self.note(Ok(()), &format!("Saved changes to preset \"{saved}\""));
                }
                Err(e) => self.message = e.to_string(),
            },
            Err(e) => self.message = e,
        }
    }

    fn rename_profile_preset(&mut self, channel: &str, lib_path: &Path) {
        let old = self.preset_selected.clone();
        let new = self.preset_rename.trim().to_string();
        if new.is_empty() {
            self.message = "Enter a new preset name".into();
            return;
        }
        match presets::rename_preset(lib_path, channel, &old, &new) {
            Ok(renamed) => {
                let was_applied = self
                    .snap
                    .mixer
                    .state
                    .sonar
                    .get(channel)
                    .map(|fx| fx.preset.as_str() == old.as_str())
                    .unwrap_or(false);
                self.preset_selected = renamed.clone();
                self.preset_draft.preset = renamed.clone();
                self.preset_name = renamed.clone();
                self.preset_rename.clear();
                if was_applied {
                    match self.app.set_channel_preset(channel, &renamed) {
                        Ok(state) => {
                            self.snap.mixer.state = state;
                            self.sonar_edit = self.snap.mixer.state.sonar.get(channel).cloned();
                        }
                        Err(e) => self.message = e.to_string(),
                    }
                }
                self.note(Ok(()), &format!("Renamed preset to \"{renamed}\""));
            }
            Err(e) => self.message = e,
        }
    }

    fn delete_profile_preset(&mut self, channel: &str, lib_path: &Path) {
        let selected = self.preset_selected.clone();
        match presets::delete_preset(lib_path, channel, &selected) {
            Ok(()) => {
                self.preset_delete_confirm = false;
                let was_applied = self
                    .snap
                    .mixer
                    .state
                    .sonar
                    .get(channel)
                    .map(|fx| fx.preset.as_str() == selected.as_str())
                    .unwrap_or(false);
                if was_applied {
                    match self.app.set_channel_preset(channel, "Flat") {
                        Ok(state) => {
                            self.snap.mixer.state = state;
                            self.sonar_edit = self.snap.mixer.state.sonar.get(channel).cloned();
                        }
                        Err(e) => self.message = e.to_string(),
                    }
                }
                self.load_preset_draft("Flat");
                self.note(
                    Ok(()),
                    &format!("Deleted preset \"{selected}\" and selected Flat"),
                );
            }
            Err(e) => self.message = e,
        }
    }

    fn profiles(&mut self, ui: &mut egui::Ui) {
        let channels = ["game", "chat", "media", "aux", "mic"];
        let tab_idx = channels
            .iter()
            .position(|channel| *channel == self.profiles_channel)
            .unwrap_or(0);
        let header_channel = channels[tab_idx];
        let header_color = channel_color(header_channel);
        let header_applied = self
            .snap
            .mixer
            .state
            .sonar
            .get(header_channel)
            .map(|fx| fx.preset.clone())
            .unwrap_or_else(|| "Flat".into());
        page_header(ui, "Profiles", "Per-channel sound profiles", |ui| {
            status_pill(
                ui,
                &format!("{} · {}", channel_title(header_channel), header_applied),
                header_color,
            );
        });
        ui.label(
            RichText::new(
                "Pick a channel, choose a preset, tweak the sound, then Save as custom, or click + Create new to start from Flat. Built-in profiles are read-only until saved as custom; Spatial Audio stays with the channel.",
            )
            .size(12.0)
            .color(TEXT_MUTED),
        );
        ui.add_space(10.0);
        let mut new_channel: Option<String> = None;
        ui.horizontal(|ui| {
            if let Some(idx) = pill_tabs(
                ui,
                &["Game", "Chat", "Media", "Aux", "Mic"],
                tab_idx,
                92.0,
            ) {
                new_channel = Some(channels[idx].to_string());
            }
        });
        if let Some(channel) = new_channel {
            self.profiles_channel = channel;
            self.load_current_channel_preset();
        }
        ui.add_space(10.0);
        let channel = self.profiles_channel.clone();
        let color = channel_color(&channel);
        let lib_path = presets::presets_path();
        let (names, rows) = {
            let lib = self.preset_lib();
            let names = library_preset_names(lib, &channel);
            let rows: Vec<(String, bool, bool)> = names
                .iter()
                .map(|name| {
                    (
                        name.clone(),
                        presets::is_builtin_preset(&channel, name),
                        library_has_user_preset(lib, &channel, name),
                    )
                })
                .collect();
            (names, rows)
        };
        let applied = self
            .snap
            .mixer
            .state
            .sonar
            .get(&channel)
            .map(|fx| fx.preset.clone())
            .unwrap_or_else(|| "Flat".into());
        let selected_name = self.preset_selected.clone();
        let selected_is_builtin =
            !self.preset_creating && presets::is_builtin_preset(&channel, &selected_name);
        let selected_is_user = !self.preset_creating && {
            let lib = self.preset_lib();
            library_has_user_preset(lib, &channel, &selected_name)
        };
        let creating = self.preset_creating;
        let row_delete = self.preset_row_delete.clone();
        let avail = ui.available_width();
        let gap = 14.0;
        let list_w = (avail * 0.32).clamp(220.0, 320.0);
        let editor_w = (avail - list_w - gap).max(360.0);
        let mut create_new = false;
        let mut picked: Option<String> = None;
        let mut ask_delete_row: Option<String> = None;
        let mut confirm_delete_row: Option<String> = None;
        let mut cancel_delete_row = false;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(list_w);
                card(ui, |ui| {
                    card_header(
                        ui,
                        &format!("{} PRESETS", channel_title(&channel)),
                        |ui| {
                            status_pill(ui, &format!("{}", names.len()), TEXT_MUTED);
                        },
                    );
                    ui.add_space(6.0);
                    let create_w = ui.available_width().max(80.0);
                    if button_sized(ui, "+ Create new", BtnKind::Primary, create_w, 32.0).clicked()
                    {
                        create_new = true;
                    }
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical()
                        .id_salt("profiles-preset-list")
                        .max_height(460.0)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 4.0;
                            for (name, is_builtin, is_user) in &rows {
                                let selected = !creating && name == &selected_name;
                                let is_builtin = *is_builtin;
                                let is_user = *is_user;
                                let badge = if is_builtin {
                                    "Built-in"
                                } else if is_user {
                                    "Custom"
                                } else {
                                    ""
                                };
                                let confirming = row_delete.as_deref() == Some(name.as_str());
                                let row_w = ui.available_width();
                                match preset_row(
                                    ui,
                                    &channel,
                                    name,
                                    badge,
                                    selected,
                                    name == &applied,
                                    is_user,
                                    confirming,
                                    row_w,
                                ) {
                                    PresetRowAction::Select => picked = Some(name.clone()),
                                    PresetRowAction::AskDelete => {
                                        ask_delete_row = Some(name.clone())
                                    }
                                    PresetRowAction::ConfirmDelete => {
                                        confirm_delete_row = Some(name.clone())
                                    }
                                    PresetRowAction::CancelDelete => cancel_delete_row = true,
                                    PresetRowAction::None => {}
                                }
                            }
                        });
                });
                ui.add_space(10.0);
                ui.label(
                    RichText::new(
                        "Example: pick Game, select Cyberpunk 2077, adjust the EQ, then Save as custom. Or use + Create new to start a custom profile from Flat; remove custom presets with ×.",
                    )
                    .size(11.0)
                    .color(TEXT_MUTED),
                );
            });
            ui.vertical(|ui| {
                ui.set_width(editor_w);
                self.profiles_editor(
                    ui,
                    &channel,
                    &lib_path,
                    color,
                    selected_is_builtin,
                    selected_is_user,
                    &applied,
                );
            });
        });
        if create_new {
            self.start_new_profile();
        } else if let Some(name) = picked {
            self.load_preset_draft(&name);
        } else if let Some(name) = ask_delete_row {
            self.preset_row_delete = Some(name);
        } else if cancel_delete_row {
            self.preset_row_delete = None;
        } else if let Some(name) = confirm_delete_row {
            self.delete_profile_preset_row(&channel, &name);
        }
        ui.add_space(14.0);

        let mut import_clicked = false;
        let mut export_clicked = false;
        let current_lib = presets::presets_path();
        card(ui, |ui| {
            card_header(ui, "PRESET LIBRARY", |ui| {
                ui.label(
                    RichText::new(format!("Library: {}", current_lib.display()))
                        .size(11.0)
                        .color(TEXT_MUTED),
                );
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Storage path: ~/.config/coldsteel/presets.json (shown above for this system).",
                )
                .size(11.0)
                .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(RichText::new("Import file").size(11.5).color(TEXT_MUTED));
                ui.add(
                    egui::TextEdit::singleline(&mut self.preset_import_path)
                        .desired_width(320.0)
                        .hint_text("/path/to/presets.json"),
                );
                ui.checkbox(&mut self.preset_import_overwrite, "Overwrite");
                if button(ui, "Import", BtnKind::Secondary).clicked() {
                    import_clicked = true;
                }
                if button(ui, "Export library", BtnKind::Secondary).clicked() {
                    export_clicked = true;
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Overwrite replaces existing custom presets with the same name on save and import. Export writes presets-export.json to the ColdSteel config folder.",
                )
                .size(11.0)
                .color(TEXT_MUTED),
            );
        });
        if import_clicked {
            let raw = self.preset_import_path.trim().to_string();
            if raw.is_empty() {
                self.message = "Enter the path to a presets JSON file".into();
            } else {
                match presets::import_library(
                    &current_lib,
                    Path::new(&raw),
                    self.preset_import_overwrite,
                ) {
                    Ok(count) => {
                        self.preset_import_path.clear();
                        let plural = if count == 1 { "" } else { "s" };
                        self.note(Ok(()), &format!("Imported {count} preset{plural}"));
                    }
                    Err(e) => {
                        self.message = if e.contains("already exists") {
                            format!("{e}. Tick Overwrite to replace it.")
                        } else {
                            e
                        };
                    }
                }
            }
        }
        if export_clicked {
            let dest = crate::config::config_dir().join("presets-export.json");
            match presets::export_library(&current_lib, &dest) {
                Ok(()) => self.note(Ok(()), &format!("Exported presets to {}", dest.display())),
                Err(e) => self.message = e,
            }
        }
    }

    fn profiles_editor(
        &mut self,
        ui: &mut egui::Ui,
        channel: &str,
        lib_path: &Path,
        color: Color32,
        selected_is_builtin: bool,
        selected_is_user: bool,
        applied: &str,
    ) {
        let selected = self.preset_selected.clone();
        let creating = self.preset_creating;
        let selected_is_builtin = selected_is_builtin && !creating;
        let selected_is_user = selected_is_user && !creating;
        let mut apply_clicked = false;
        let mut save_custom_clicked = false;
        let mut save_changes_clicked = false;
        let mut rename_clicked = false;
        let mut ask_delete = false;
        let mut cancel_delete = false;
        let mut confirm_delete = false;
        let mut cancel_create = false;
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if creating {
                    ui.label(
                        RichText::new("New custom profile")
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    status_pill(ui, "New", ACCENT);
                    if self.preset_dirty {
                        status_pill(ui, "Modified", WARN);
                    }
                } else {
                    ui.label(
                        RichText::new(&selected)
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    if selected_is_builtin {
                        status_pill(ui, "Built-in", TEXT_MUTED);
                    } else if selected_is_user {
                        status_pill(ui, "Custom", ACCENT);
                    }
                    if self.preset_dirty {
                        status_pill(ui, "Modified", WARN);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if selected.as_str() == applied {
                            status_pill(ui, "Applied", GOOD);
                        }
                    });
                }
            });
            if creating {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Starting from Flat. Adjust the sound, name it, then Create profile.",
                    )
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
            } else if selected_is_builtin {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Built-in profiles are read-only — modify then Save as custom.",
                    )
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
            }
            ui.add_space(10.0);
            if channel != "mic" {
                let col_w = ((ui.available_width() - 28.0) / 3.0).floor().max(100.0);
                let mut changed = false;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    let r1 = slider_field(
                        ui,
                        "Bass",
                        &mut self.preset_draft.bass,
                        -12.0,
                        12.0,
                        false,
                        0.5,
                        1,
                        " dB",
                        col_w,
                        color,
                    );
                    changed |= slider_released(&r1);
                    let r2 = slider_field(
                        ui,
                        "Voice",
                        &mut self.preset_draft.voice,
                        -12.0,
                        12.0,
                        false,
                        0.5,
                        1,
                        " dB",
                        col_w,
                        color,
                    );
                    changed |= slider_released(&r2);
                    let r3 = slider_field(
                        ui,
                        "Treble",
                        &mut self.preset_draft.treble,
                        -12.0,
                        12.0,
                        false,
                        0.5,
                        1,
                        " dB",
                        col_w,
                        color,
                    );
                    changed |= slider_released(&r3);
                });
                if changed {
                    self.preset_dirty = true;
                }
                ui.add_space(10.0);
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("EQUALIZER")
                        .size(11.5)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    status_pill(
                        ui,
                        &format!("Filter {}", self.preset_filter + 1),
                        TEXT_MUTED,
                    );
                });
            });
            ui.add_space(8.0);
            let mut eq_changed = draw_eq_curve_edit(
                ui,
                &mut self.preset_draft,
                color,
                &mut self.preset_filter,
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new("Drag points to adjust. Click the curve to add a band.")
                    .size(11.0)
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            if eq_changed {
                self.preset_dirty = true;
            }
            let mut chip_picked: Option<usize> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for (i, filter) in self.preset_draft.filters.iter().enumerate() {
                    let selected_chip = self.preset_filter == i;
                    let label = if filter.enabled {
                        format!("{}  {:.0} Hz", i + 1, filter.freq)
                    } else {
                        format!("{}  off", i + 1)
                    };
                    if filter_chip(ui, &label, selected_chip, color).clicked() {
                        chip_picked = Some(i);
                    }
                }
            });
            if let Some(i) = chip_picked {
                self.preset_filter = i;
            }
            ui.add_space(8.0);
            let filter_idx = self.preset_filter;
            if let Some(filter) = self.preset_draft.filters.get_mut(filter_idx) {
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut filter.enabled, "Enabled").changed() {
                        eq_changed = true;
                    }
                    egui::ComboBox::from_id_salt(format!("profiles-ftype-{channel}"))
                        .selected_text(filter.kind.label())
                        .width(150.0)
                        .truncate()
                        .show_ui(ui, |ui| {
                            for kind in [
                                FilterType::Peaking,
                                FilterType::LowShelf,
                                FilterType::HighShelf,
                                FilterType::LowPass,
                                FilterType::HighPass,
                                FilterType::Notch,
                            ] {
                                if ui
                                    .selectable_value(&mut filter.kind, kind, kind.label())
                                    .changed()
                                {
                                    eq_changed = true;
                                }
                            }
                        });
                });
                ui.add_space(8.0);
                let col_w = ((ui.available_width() - 28.0) / 3.0).floor().max(100.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    let r1 = slider_field(
                        ui,
                        "Frequency",
                        &mut filter.freq,
                        20.0,
                        20000.0,
                        true,
                        0.0,
                        0,
                        " Hz",
                        col_w,
                        color,
                    );
                    eq_changed |= slider_released(&r1);
                    let r2 = slider_field(
                        ui,
                        "Gain",
                        &mut filter.gain,
                        -12.0,
                        12.0,
                        false,
                        0.0,
                        1,
                        " dB",
                        col_w,
                        color,
                    );
                    eq_changed |= slider_released(&r2);
                    let r3 = slider_field(
                        ui,
                        "Q",
                        &mut filter.q,
                        0.5,
                        10.0,
                        false,
                        0.0,
                        2,
                        "",
                        col_w,
                        color,
                    );
                    eq_changed |= slider_released(&r3);
                });
            }
            if eq_changed {
                self.preset_dirty = true;
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Spatial Audio stays with the channel and is not part of a sound profile.",
                )
                .size(11.0)
                .color(TEXT_MUTED),
            );
            ui.add_space(12.0);
            if !creating {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                    if button(ui, "Apply to channel", BtnKind::Primary).clicked() {
                        apply_clicked = true;
                    }
                    if selected_is_user {
                        let save_btn = ui
                            .add_enabled_ui(self.preset_dirty, |ui| {
                                button(ui, "Save changes", BtnKind::Secondary)
                            })
                            .inner;
                        if save_btn.clicked() {
                            save_changes_clicked = true;
                        }
                        if self.preset_delete_confirm {
                            if button(ui, "Confirm delete", BtnKind::Danger).clicked() {
                                confirm_delete = true;
                            }
                            if button(ui, "Cancel", BtnKind::Secondary).clicked() {
                                cancel_delete = true;
                            }
                        } else if button(ui, "Delete", BtnKind::Danger).clicked() {
                            ask_delete = true;
                        }
                    }
                });
                ui.add_space(12.0);
                hline(ui);
                ui.add_space(10.0);
            }
            ui.label(
                RichText::new(if creating {
                    "CREATE CUSTOM PROFILE"
                } else {
                    "SAVE AS CUSTOM"
                })
                .size(11.5)
                .strong()
                .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add(
                    egui::TextEdit::singleline(&mut self.preset_name)
                        .desired_width(240.0)
                        .hint_text(if creating {
                            "New custom profile name"
                        } else {
                            "Custom preset name"
                        }),
                );
                ui.checkbox(&mut self.preset_overwrite, "Overwrite");
                let save_label = if creating {
                    "Create profile"
                } else {
                    "Save as custom"
                };
                if button(ui, save_label, BtnKind::Primary).clicked() {
                    save_custom_clicked = true;
                }
                if creating && button(ui, "Cancel", BtnKind::Secondary).clicked() {
                    cancel_create = true;
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(if creating {
                    "Adjust the sound above, name this profile, then Create profile. It will be saved and applied to this channel."
                } else {
                    "Saves the edited sound as a custom profile and applies it to this channel."
                })
                .size(11.0)
                .color(TEXT_MUTED),
            );
            if selected_is_user {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(RichText::new("Rename").size(11.5).color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.preset_rename)
                            .desired_width(200.0)
                            .hint_text("New name"),
                    );
                    if button(ui, "Rename", BtnKind::Secondary).clicked() {
                        rename_clicked = true;
                    }
                });
            }
        });
        if cancel_create {
            self.cancel_new_profile();
            return;
        }
        if ask_delete {
            self.preset_delete_confirm = true;
        }
        if cancel_delete {
            self.preset_delete_confirm = false;
        }
        if apply_clicked {
            self.apply_profile_draft(channel);
        }
        if save_custom_clicked {
            self.save_profile_custom(channel, lib_path);
        }
        if save_changes_clicked {
            self.save_profile_changes(channel, lib_path);
        }
        if rename_clicked {
            self.rename_profile_preset(channel, lib_path);
        }
        if confirm_delete {
            self.delete_profile_preset(channel, lib_path);
        }
    }

    fn setups_how_it_works(
        &self,
        ui: &mut egui::Ui,
        active: Option<&str>,
        auto_switch: bool,
    ) {
        card(ui, |ui| {
            ui.label(
                RichText::new(
                    "A setup is a snapshot of your whole sound: channel volumes, app routing, dial mode and per-channel EQ — plus headset hardware settings if you include them.",
                )
                .size(12.5)
                .color(TEXT_PRIMARY),
            );
            ui.add_space(12.0);
            let gap = 12.0;
            let col_w = ((ui.available_width() - gap * 2.0) / 3.0).floor().max(160.0);
            let steps: [(&str, &str, &str); 3] = [
                (
                    "1",
                    "DIAL IT IN",
                    "Set the volumes and EQ you want on the Audio and Engine pages.",
                ),
                (
                    "2",
                    "SAVE IT HERE",
                    "Name the setup and pick the game or app that should trigger it (optional).",
                ),
                (
                    "3",
                    "PLAY",
                    "When that app opens, ColdSteel switches to the setup. When it closes, your previous levels come back.",
                ),
            ];
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (num, title, body) in steps {
                    ui.allocate_ui_with_layout(
                        egui::vec2(col_w, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            egui::Frame::new()
                                .fill(BG_RECESSED)
                                .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(8.0)
                                .inner_margin(egui::Margin::same(12))
                                .show(ui, |ui| {
                                    ui.set_min_width(col_w - 26.0);
                                    ui.set_min_height(74.0);
                                    ui.horizontal(|ui| {
                                        let (rect, _) = ui.allocate_exact_size(
                                            egui::vec2(20.0, 20.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().circle_filled(rect.center(), 10.0, ACCENT);
                                        ui.painter().text(
                                            rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            num,
                                            egui::FontId::proportional(12.0),
                                            ACCENT_INK,
                                        );
                                        ui.label(
                                            RichText::new(title)
                                                .size(11.5)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        );
                                    });
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(body).size(11.5).color(TEXT_MUTED),
                                    );
                                });
                        },
                    );
                }
            });
            ui.add_space(10.0);
            let (line, color) = match active {
                Some(name) => (
                    format!("Right now: \"{name}\" is active because its app is open."),
                    GOOD,
                ),
                None if auto_switch => (
                    "Right now: no setup is active — your manual levels are in charge. Setups with an app trigger switch in automatically.".to_string(),
                    TEXT_MUTED,
                ),
                None => (
                    "Auto-switch needs the ColdSteel mixer running (coldsteel mix run). Manual \"Use now\" still works.".to_string(),
                    WARN,
                ),
            };
            ui.label(RichText::new(line).size(11.5).color(color));
        });
        ui.add_space(12.0);
    }

    fn setups(&mut self, ui: &mut egui::Ui) {
        if self.last_app_scan.elapsed() >= Duration::from_secs(2) {
            self.last_app_scan = Instant::now();
            self.running_apps = profiles::running_app_names().unwrap_or_default();
        }
        let auto_switch = self.snap.mixer.available
            && self
                .snap
                .mixer
                .info
                .as_ref()
                .map(|info| info.running)
                .unwrap_or(false);
        let count = self.snap.profiles.len();
        let active_label = self.snap.active_profile.as_ref().map(|slug| {
            self.snap
                .profiles
                .iter()
                .find(|(s, _)| s == slug)
                .map(|(_, profile)| profile.name.clone())
                .unwrap_or_else(|| slug.clone())
        });
        let (status, status_color) = match &active_label {
            Some(name) => (
                format!("{count} saved · Active: {name}"),
                if auto_switch { GOOD } else { WARN },
            ),
            None => (
                format!(
                    "{count} saved · Auto-switch {}",
                    if auto_switch {
                        "on"
                    } else {
                        "off: mixer not running"
                    }
                ),
                if auto_switch { GOOD } else { TEXT_MUTED },
            ),
        };
        page_header(
            ui,
            "Setups",
            "One-click sound setups that can follow your games",
            |ui| {
                status_pill(ui, &status, status_color);
            },
        );
        self.setups_how_it_works(ui, active_label.as_deref(), auto_switch);
        ui.add_space(10.0);
        let profiles = self.snap.profiles.clone();
        let avail = ui.available_width();
        let gap = 14.0;
        let left_w = ((avail - gap) * 0.58).max(260.0);
        let right_w = (avail - left_w - gap).max(240.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(left_w);
                if profiles.is_empty() {
                    card(ui, |ui| {
                        ui.label(
                            RichText::new("No saved setups yet.")
                                .size(13.0)
                                .color(TEXT_MUTED),
                        );
                        ui.label(
                            RichText::new(
                                "Save your current mixer and headset settings to switch setups quickly.",
                            )
                            .size(11.5)
                            .color(TEXT_MUTED),
                        );
                    });
                }
                for (slug, profile) in &profiles {
                    self.profile_card(ui, slug, profile);
                    ui.add_space(10.0);
                }
            });
            ui.vertical(|ui| {
                ui.set_width(right_w);
                card(ui, |ui| {
                    let editing = self.editing_profile.is_some();
                    card_header(
                        ui,
                        if editing {
                            "EDIT SETUP"
                        } else {
                            "SAVE CURRENT SETUP"
                        },
                        |_ui| {},
                    );
                    ui.add_space(10.0);
                    if editing {
                        ui.label(
                            RichText::new(format!("Editing: {}", self.profile_name))
                                .size(12.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(
                                "Only the description and app trigger change; saved levels and headset settings are kept.",
                            )
                            .size(11.0)
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(8.0);
                    } else {
                        ui.label(RichText::new("Name").size(11.5).color(TEXT_MUTED));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.profile_name)
                                .desired_width(ui.available_width())
                                .hint_text("Setup name"),
                        );
                        ui.add_space(8.0);
                    }
                    ui.label(RichText::new("Description").size(11.5).color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile_description)
                            .desired_width(ui.available_width())
                            .hint_text("Optional description"),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Switch when this app opens (optional)")
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    let apps = self.running_apps.clone();
                    let mut picked: Option<String> = None;
                    ui.add_enabled_ui(!apps.is_empty(), |ui| {
                        egui::ComboBox::from_id_salt("pick-running-app")
                            .selected_text(if apps.is_empty() {
                                "No open GUI apps detected"
                            } else {
                                "Choose an open app…"
                            })
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for app in &apps {
                                    if ui.selectable_label(false, app).clicked() {
                                        picked = Some(app.clone());
                                    }
                                }
                            });
                    });
                    if let Some(app) = picked {
                        let current = self.profile_match.trim().to_string();
                        let already = current
                            .split(',')
                            .map(str::trim)
                            .any(|p| p.eq_ignore_ascii_case(&app));
                        if current.is_empty() {
                            self.profile_match = app;
                        } else if !already {
                            self.profile_match = format!("{current}, {app}");
                        }
                    }
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.profile_match)
                            .desired_width(ui.available_width())
                            .hint_text("or type a process name, e.g. firefox"),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Choose an open app above or type its process name.")
                            .size(11.0)
                            .color(TEXT_MUTED),
                    );
                    if !auto_switch {
                        ui.label(
                            RichText::new(
                                "Auto-switch is off because coldsteel mix run is not running.",
                            )
                            .size(11.0)
                            .color(WARN),
                        );
                    }
                    if !editing {
                        ui.add_space(8.0);
                        ui.checkbox(
                            &mut self.profile_overwrite,
                            "Replace existing setup with the same name",
                        );
                        ui.add_space(8.0);
                        ui.checkbox(
                            &mut self.include_device,
                            "Include headset settings (ANC, sidetone, mic, EQ)",
                        );
                        ui.label(
                            RichText::new(
                                "Headset settings are applied on switch but are not restored automatically when the app closes; mixer levels are restored.",
                            )
                            .size(11.0)
                            .color(TEXT_MUTED),
                        );
                        if self.include_device && !self.device_ok() {
                            ui.label(
                                RichText::new(
                                    "Headset is offline — hardware settings will not be captured.",
                                )
                                .size(11.0)
                                .color(WARN),
                            );
                        }
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if button(
                            ui,
                            if editing { "Save changes" } else { "Save setup" },
                            BtnKind::Primary,
                        )
                        .clicked()
                        {
                            self.save_profile();
                        }
                        if editing && button(ui, "Cancel", BtnKind::Secondary).clicked() {
                            self.cancel_profile_edit();
                        }
                    });
                });
                ui.add_space(12.0);
                egui::CollapsingHeader::new(RichText::new("Import setup").size(13.0).strong())
                    .id_salt("import-setup")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Import a ColdSteel setup JSON file")
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(6.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.import_path)
                                .desired_width(ui.available_width())
                                .hint_text("/path/to/setup.json"),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Exported setups live in {}",
                                profiles::profiles_dir().display()
                            ))
                            .size(11.0)
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(6.0);
                        ui.checkbox(
                            &mut self.import_overwrite,
                            "Replace an existing setup with the same name",
                        );
                        ui.add_space(6.0);
                        if button(ui, "Import", BtnKind::Secondary).clicked() {
                            self.import_profile();
                        }
                    });
            });
        });
    }

    fn import_profile(&mut self) {
        let raw = self.import_path.trim().to_string();
        if raw.is_empty() {
            self.message = "Enter the path to a setup JSON file".into();
            return;
        }
        let path = PathBuf::from(raw);
        let overwrite = self.import_overwrite;
        match self.app.import_profile(Path::new(&path), None, overwrite) {
            Ok(slug) => {
                self.import_path.clear();
                let ok = format!("Imported {slug}");
                self.note(Ok(()), &ok);
            }
            Err(e) => {
                self.message = if e.to_string().contains("already exists") {
                    "A setup with that name already exists. Tick Replace to overwrite it."
                        .to_string()
                } else {
                    format!("Could not import setup: {e}")
                };
            }
        }
    }

    fn profile_card(&mut self, ui: &mut egui::Ui, slug: &str, profile: &Profile) {
        #[derive(Clone, Copy)]
        enum Action {
            Apply,
            Edit,
            Export,
            Ask,
            Cancel,
            Confirm,
        }
        let active = self.snap.active_profile.as_deref() == Some(slug);
        let in_use =
            !active && self.snap.active_profile.is_none() && self.selected_config == slug;
        let confirming = self.confirm_delete.as_deref() == Some(slug);
        let auto_switch_available = self.snap.mixer.available
            && self
                .snap
                .mixer
                .info
                .as_ref()
                .map(|info| info.running)
                .unwrap_or(false);
        let auto_switch = if profile.match_processes.is_empty() {
            "Manual only".to_string()
        } else if active {
            format!("On now: {} is open", profile.match_processes.join(", "))
        } else if auto_switch_available {
            format!("Waiting for {}", profile.match_processes.join(", "))
        } else {
            "Auto-switch off (mixer not running)".to_string()
        };
        let same_levels =
            !active && !in_use && profile.mixer.channels == self.snap.mixer.state.channels;
        let dial = match profile.mixer.dial_mode {
            DialMode::Chatmix => "ChatMix",
            DialMode::Volume => "Volume",
        };
        let target = short_device(profile.mixer.target.as_deref().unwrap_or("auto"));
        let fx_summary = profile_fx_summary(profile);
        let has_device = !profile.device.is_empty();
        let description = profile.description.trim().to_string();
        let channels = &profile.mixer.channels;
        let mut action: Option<Action> = None;
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&profile.name)
                                .size(14.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        if has_device {
                            status_pill(ui, "Headset settings", ACCENT);
                        }
                    });
                    if !description.is_empty() {
                        ui.label(
                            RichText::new(&description)
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if active {
                        status_pill(ui, "Active", GOOD);
                    } else if in_use {
                        status_pill(ui, "In use", ACCENT);
                    }
                });
            });
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!(
                    "Game {}% · Chat {}% · Media {}% · Aux {}% · Dial {}",
                    channels.game, channels.chat, channels.media, channels.aux, dial
                ))
                .size(11.5)
                .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(format!("Output: {target} · {fx_summary}"))
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
            ui.label(RichText::new(auto_switch).size(11.5).color(if active {
                GOOD
            } else {
                TEXT_MUTED
            }));
            if same_levels {
                ui.label(
                    RichText::new(
                        "Same channel levels as now — change levels before saving to see the switch.",
                    )
                    .size(11.5)
                    .color(WARN),
                );
            }
            ui.add_space(10.0);
            hline(ui);
            ui.add_space(8.0);
            if confirming {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Delete this setup?")
                            .size(12.0)
                            .color(BAD),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "Confirm delete", BtnKind::Danger).clicked() {
                            action = Some(Action::Confirm);
                        }
                        if button(ui, "Cancel", BtnKind::Secondary).clicked() {
                            action = Some(Action::Cancel);
                        }
                    });
                });
            } else {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if button(ui, "Delete", BtnKind::Danger).clicked() {
                            action = Some(Action::Ask);
                        }
                        if button(ui, "Export", BtnKind::Secondary).clicked() {
                            action = Some(Action::Export);
                        }
                        if button(ui, "Edit", BtnKind::Secondary).clicked() {
                            action = Some(Action::Edit);
                        }
                        if button(ui, "Use now", BtnKind::Primary).clicked() {
                            action = Some(Action::Apply);
                        }
                    });
                });
            }
        });
        match action {
            Some(Action::Apply) => {
                self.confirm_delete = None;
                self.apply_profile(slug);
            }
            Some(Action::Edit) => {
                self.confirm_delete = None;
                self.editing_profile = Some(slug.to_string());
                self.profile_name = profile.name.clone();
                self.profile_description = profile.description.clone();
                self.profile_match = profile.match_processes.join(", ");
                self.profile_overwrite = false;
                self.message = format!("Editing {}", profile.name);
            }
            Some(Action::Export) => {
                self.confirm_delete = None;
                self.export_profile(slug);
            }
            Some(Action::Ask) => {
                self.confirm_delete = Some(slug.to_string());
            }
            Some(Action::Cancel) => {
                self.confirm_delete = None;
            }
            Some(Action::Confirm) => {
                self.confirm_delete = None;
                let result = self
                    .app
                    .delete_profile(slug)
                    .map_err(|e| e.to_string());
                if result.is_ok() && self.editing_profile.as_deref() == Some(slug) {
                    self.cancel_profile_edit();
                }
                self.note(result, "Setup deleted");
            }
            None => {}
        }
    }

    fn export_profile(&mut self, slug: &str) {
        match self.app.export_profile(slug) {
            Ok(json) => {
                let path = profiles::profiles_dir().join(format!("{slug}-export.json"));
                match fs::write(&path, json) {
                    Ok(()) => self.push_toast(format!("Exported {}", path.display())),
                    Err(e) => self.message = format!("export {}: {e}", path.display()),
                }
            }
            Err(e) => self.message = e.to_string(),
        }
    }

    fn cancel_profile_edit(&mut self) {
        self.editing_profile = None;
        self.profile_name.clear();
        self.profile_description.clear();
        self.profile_match.clear();
        self.profile_overwrite = false;
    }

    fn save_profile(&mut self) {
        let name = self.profile_name.trim().to_string();
        if name.is_empty() {
            self.message = "Enter a setup name".into();
            return;
        }
        let description = self.profile_description.trim().to_string();
        let matches: Vec<String> = self
            .profile_match
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if let Some(slug) = self.editing_profile.clone() {
            let dir = profiles::profiles_dir();
            let (_, mut profile) = match profiles::load_profile(&dir, &slug) {
                Ok(loaded) => loaded,
                Err(e) => {
                    self.message = e;
                    return;
                }
            };
            profile.description = description;
            profile.match_processes = matches;
            let display = profile.name.clone();
            match self.app.save_profile_data(profile, true) {
                Ok(_) => {
                    self.cancel_profile_edit();
                    self.push_toast(format!("Updated setup: {display}"));
                }
                Err(e) => self.message = e.to_string(),
            }
            return;
        }
        let include_device = self.include_device;
        let force = self.profile_overwrite;
        let overrides = if include_device {
            ProfileDevice {
                noise_control: None,
                sidetone: self.sidetone_sent.then_some(self.sidetone),
                mic_gain: self.mic_gain_sent.then_some(self.mic_gain),
                eq_preset: self.eq_sent.then_some(self.eq_preset),
                eq_bands: (self.eq_sent && self.eq_preset == 4)
                    .then_some(self.eq_bands.to_vec()),
            }
        } else {
            ProfileDevice::default()
        };
        if include_device {
            // Device readback can wait on hid.lock; keep it off the UI thread.
            let name_reply = name.clone();
            let matches_reply = matches.clone();
            self.device_job_with(
                move |app| {
                    app.save_profile(
                        &name,
                        &description,
                        &matches,
                        &overrides,
                        force,
                        true,
                    )
                    .map_err(|e| e.to_string())
                },
                move |gui, result| {
                    gui.finish_save_setup(result, &name_reply, &matches_reply);
                },
            );
        } else {
            let result = self
                .app
                .save_profile(&name, &description, &matches, &overrides, force, false)
                .map_err(|e| e.to_string());
            self.finish_save_setup(result, &name, &matches);
        }
    }

    fn finish_save_setup(
        &mut self,
        result: Result<String, String>,
        name: &str,
        matches: &[String],
    ) {
        match result {
            Ok(_slug) => {
                let toast = if let Some(app) = matches.first() {
                    format!(
                        "Saved setup: {name}. To test: close {app}, set your normal levels, then reopen {app}."
                    )
                } else {
                    format!("Saved setup: {name}")
                };
                let secs = if matches.is_empty() { 4 } else { 6 };
                self.profile_name.clear();
                self.profile_description.clear();
                self.profile_match.clear();
                self.profile_overwrite = false;
                self.push_toast_for(toast, secs);
            }
            Err(e) => {
                self.message = if e.contains("already exists") {
                    "A setup with that name already exists. Tick Replace to overwrite it."
                        .to_string()
                } else {
                    e
                };
            }
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let version = format!("v{}", env!("CARGO_PKG_VERSION"));
        page_header(ui, "Settings", "General, desktop, devices, updates and about", |ui| {
            status_pill(ui, &version, TEXT_MUTED);
        });
        let avail = ui.available_width();
        let content_w = (avail - 180.0 - 25.0 - 12.0).clamp(320.0, 680.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.vertical(|ui| {
                ui.set_width(180.0);
                for (section, label) in [
                    (SettingsSection::General, "General"),
                    (SettingsSection::Desktop, "Desktop"),
                    (SettingsSection::Devices, "Devices"),
                    (SettingsSection::About, "About"),
                ] {
                    if sub_nav_item(ui, label, self.settings_section == section, 160.0).clicked() {
                        self.settings_section = section;
                    }
                    ui.add_space(4.0);
                }
            });
            let frame = egui::Frame::new()
                .inner_margin(egui::Margin {
                    left: 25,
                    right: 0,
                    top: 0,
                    bottom: 0,
                })
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(content_w);
                        match self.settings_section {
                            SettingsSection::General => self.settings_general_content(ui),
                            SettingsSection::Desktop => self.settings_desktop_content(ui),
                            SettingsSection::Devices => self.settings_devices_content(ui),
                            SettingsSection::About => self.settings_about_content(ui),
                        }
                    });
                });
            let rect = frame.response.rect;
            ui.painter().vline(
                rect.left() + 1.0,
                rect.y_range(),
                egui::Stroke::new(1.0, BORDER_SUBTLE),
            );
        });
    }

    fn settings_desktop_content(&mut self, ui: &mut egui::Ui) {
        #[cfg(target_os = "linux")]
        {
            card(ui, |ui| {
                card_header(ui, "SYSTEM TRAY", |_ui| {});
                ui.add_space(10.0);
                let mut tray_enabled = self.desktop_cfg.tray_enabled;
                if ui.checkbox(&mut tray_enabled, "Show system tray icon").changed() {
                    if tray_enabled {
                        match crate::tray::TrayHandle::start(
                            ui.ctx().clone(),
                            self.allow_close.clone(),
                        ) {
                            Ok(handle) => {
                                self.tray_handle = Some(handle);
                                self.desktop_cfg.tray_enabled = true;
                            }
                            Err(e) => {
                                self.desktop_cfg.tray_enabled = false;
                                self.message = e;
                            }
                        }
                    } else {
                        if let Some(handle) = self.tray_handle.take() {
                            handle.shutdown();
                        }
                        self.desktop_cfg.tray_enabled = false;
                    }
                    if let Err(e) = crate::desktop::save_config(&self.desktop_cfg) {
                        self.message = e;
                    }
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Closing the window hides ColdSteel to the tray. Use the tray menu to quit or restore it.",
                    )
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
            });
            ui.add_space(12.0);
        }
        #[cfg(not(target_os = "linux"))]
        {
            card(ui, |ui| {
                card_header(ui, "SYSTEM TRAY", |_ui| {});
                ui.add_space(10.0);
                let mut tray_enabled = false;
                ui.add_enabled_ui(false, |ui| {
                    ui.checkbox(&mut tray_enabled, "Show system tray icon");
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new("System tray integration is only available on Linux.")
                        .size(11.5)
                        .color(TEXT_MUTED),
                );
            });
            ui.add_space(12.0);
        }
        {
            card(ui, |ui| {
                card_header(ui, "AUTOSTART", |_ui| {});
                ui.add_space(10.0);
                let mut autostart = self.desktop_cfg.autostart_enabled;
                let label = if cfg!(target_os = "linux") {
                    "Start ColdSteel at login (minimized to tray)"
                } else {
                    "Start ColdSteel at login"
                };
                if ui.checkbox(&mut autostart, label).changed() {
                    match crate::desktop::set_autostart(autostart) {
                        Ok(()) => {
                            self.desktop_cfg.autostart_enabled = autostart;
                            self.message = if autostart {
                                "Autostart enabled".into()
                            } else {
                                "Autostart disabled".into()
                            };
                            if let Err(e) = crate::desktop::save_config(&self.desktop_cfg) {
                                self.message = e;
                            }
                        }
                        Err(e) => self.message = e,
                    }
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "Autostart entry: {}",
                        crate::desktop::autostart_path().display()
                    ))
                    .size(11.0)
                    .color(TEXT_MUTED),
                );
            });
            ui.add_space(12.0);
        }
        card(ui, |ui| {
            card_header(ui, "GAMESENSE OLED EVENTS", |ui| {
                match (&self.gamesense_handle, &self.gamesense_error) {
                    (Some(_), _) => status_pill(ui, "Listening", GOOD),
                    (None, Some(_)) => status_pill(ui, "Error", BAD),
                    (None, None) => status_pill(ui, "Off", TEXT_MUTED),
                }
            });
            ui.add_space(10.0);
            let mut enabled = self.desktop_cfg.gamesense_enabled;
            if ui
                .checkbox(&mut enabled, "Enable GameSense OLED events")
                .changed()
            {
                if enabled {
                    match crate::gamesense::spawn(self.desktop_cfg.gamesense_port) {
                        Ok(handle) => {
                            self.gamesense_handle = Some(handle);
                            self.gamesense_error = None;
                            self.desktop_cfg.gamesense_enabled = true;
                        }
                        Err(e) => {
                            self.gamesense_error = Some(e.clone());
                            self.desktop_cfg.gamesense_enabled = false;
                            self.message = e;
                        }
                    }
                } else {
                    if let Some(handle) = self.gamesense_handle.take() {
                        handle.stop();
                    }
                    self.gamesense_error = None;
                    self.desktop_cfg.gamesense_enabled = false;
                }
                if let Err(e) = crate::desktop::save_config(&self.desktop_cfg) {
                    self.message = e;
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Port").size(12.0).color(TEXT_MUTED));
                ui.add(
                    egui::TextEdit::singleline(&mut self.gamesense_port_text)
                        .desired_width(72.0),
                );
                if button_sized(ui, "Apply", BtnKind::Secondary, 72.0, 28.0).clicked() {
                    let parsed = self.gamesense_port_text.trim().parse::<u16>();
                    match parsed {
                        Ok(port) if port > 0 => {
                            self.desktop_cfg.gamesense_port = port;
                            self.gamesense_port_text = port.to_string();
                            if self.desktop_cfg.gamesense_enabled {
                                if let Some(handle) = self.gamesense_handle.take() {
                                    handle.stop();
                                }
                                match crate::gamesense::spawn(port) {
                                    Ok(handle) => {
                                        self.gamesense_handle = Some(handle);
                                        self.gamesense_error = None;
                                        self.message =
                                            format!("GameSense listening on http://127.0.0.1:{port}");
                                    }
                                    Err(e) => {
                                        self.gamesense_error = Some(e.clone());
                                        self.message = e;
                                    }
                                }
                            }
                            if let Err(e) = crate::desktop::save_config(&self.desktop_cfg) {
                                self.message = e;
                            }
                        }
                        _ => self.message = "Port must be between 1 and 65535".into(),
                    }
                }
            });
            ui.add_space(8.0);
            if let Some(error) = &self.gamesense_error {
                ui.label(
                    RichText::new(format!("GameSense error: {error}"))
                        .size(11.5)
                        .color(BAD),
                );
            } else if self.desktop_cfg.gamesense_enabled {
                ui.label(
                    RichText::new(format!(
                        "Listening on http://127.0.0.1:{}",
                        self.desktop_cfg.gamesense_port
                    ))
                    .size(11.5)
                    .color(GOOD),
                );
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Game clients POST GameSense JSON to the loopback port above. Events render on the base-station OLED; the SteelSeries UI returns after 30 seconds idle.",
                )
                .size(11.5)
                .color(TEXT_MUTED),
            );
        });
    }

    fn settings_devices_content(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            card_header(ui, "DETECTED STEELSERIES DEVICES", |ui| {
                if button_sized(ui, "Refresh", BtnKind::Secondary, 72.0, 28.0).clicked() {
                    self.detected_devices = crate::devices::detect();
                    self.last_device_scan = Instant::now();
                }
            });
            ui.add_space(10.0);
            if self.detected_devices.is_empty() {
                ui.label(
                    RichText::new("No SteelSeries devices detected.")
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
            } else {
                for device in &self.detected_devices {
                    egui::Frame::new()
                        .fill(BG_RECESSED)
                        .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&device.name)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                status_pill(ui, &format!("0x{:04x}", device.pid), TEXT_MUTED);
                            });
                            ui.label(
                                RichText::new(device.support_label())
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                            );
                            if let Some(hidraw) = &device.hidraw {
                                info_row(ui, "HID", hidraw);
                            }
                            if let Some(sink) = &device.audio_sink {
                                info_row(ui, "Audio sink", sink);
                            }
                        });
                    ui.add_space(8.0);
                }
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Mixer works with any SteelSeries Arctis audio device. HID/OLED controls are currently supported on the Arctis Nova Pro Wireless family; other devices are listed as mixer-only.",
                )
                .size(11.5)
                .color(TEXT_MUTED),
            );
        });
    }

    fn settings_about_content(&mut self, ui: &mut egui::Ui) {
        let version = env!("CARGO_PKG_VERSION");
        card(ui, |ui| {
            card_header(ui, "APPLICATION", |_ui| {});
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                if let Some(icon) = &self.icon {
                    ui.add(
                        egui::Image::new(icon)
                            .fit_to_exact_size(egui::vec2(44.0, 44.0))
                            .corner_radius(10.0),
                    );
                } else {
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 10.0, ACCENT_TINT);
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "CS",
                        egui::FontId::proportional(16.0),
                        ACCENT,
                    );
                }
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("ColdSteel")
                                .size(18.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        status_pill(ui, &format!("v{version}"), TEXT_MUTED);
                    });
                    ui.label(
                        RichText::new(
                            "MIT licensed. Free and open-source companion for SteelSeries Arctis headsets.",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                });
            });
        });
        ui.add_space(12.0);

        let update_status = self.update_status.clone();
        let release = self.update_release.clone();
        let can_install = release
            .as_ref()
            .map(|release| release.newer && release.sha256.is_some())
            .unwrap_or(false);
        let status_color = if release.as_ref().map(|r| r.newer).unwrap_or(false) {
            ACCENT_TEXT
        } else {
            TEXT_MUTED
        };
        card(ui, |ui| {
            card_header(ui, "UPDATES", |_ui| {});
            ui.add_space(10.0);
            ui.label(
                RichText::new("Checks GitHub Releases. A headset is not required.")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if button(ui, "Check for updates", BtnKind::Secondary).clicked() {
                    self.start_update_check();
                }
                let install_clicked = ui
                    .add_enabled_ui(can_install, |ui| {
                        button(ui, "Install update", BtnKind::Primary)
                    })
                    .inner
                    .clicked();
                if install_clicked {
                    self.start_update_install();
                }
            });
            if !update_status.is_empty() {
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(BG_RECESSED)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new(&update_status)
                                .size(12.0)
                                .color(status_color),
                        );
                    });
            }
            if let Some(release) = &release {
                if !release.notes.is_empty() {
                    ui.add_space(10.0);
                    egui::Frame::new()
                        .fill(BG_RECESSED)
                        .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            egui::ScrollArea::vertical()
                                .id_salt("release-notes")
                                .max_height(160.0)
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(&release.notes)
                                            .size(12.0)
                                            .color(TEXT_PRIMARY),
                                    );
                                });
                        });
                }
            }
        });
        ui.add_space(12.0);

        let mut opened: Option<&'static str> = None;
        card(ui, |ui| {
            card_header(ui, "SOURCE & SUPPORT", |_ui| {});
            ui.add_space(10.0);
            ui.label(
                RichText::new("Support is optional.")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                if button(ui, "GitHub Repository", BtnKind::Secondary).clicked() {
                    opened = Some(GITHUB_URL);
                }
                if button(ui, "Support on Ko-fi", BtnKind::Secondary).clicked() {
                    opened = Some(KOFI_URL);
                }
                if button(ui, "Donate via Stripe", BtnKind::Secondary).clicked() {
                    opened = Some(STRIPE_URL);
                }
            });
        });
        if let Some(url) = opened {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }

    fn settings_general_content(&mut self, ui: &mut egui::Ui) {
        let mixer_available = self.snap.mixer.available;
        let running = self.snap.mixer.info.as_ref().map(|info| info.running);
        let target = self
            .snap
            .mixer
            .info
            .as_ref()
            .and_then(|info| info.target.clone());
        let dial = self
            .snap
            .mixer
            .info
            .as_ref()
            .map(|info| mixer::dial_mode_name(info.state.dial_mode));
        let mixer_error = self.snap.mixer.error.clone();
        card(ui, |ui| {
            card_header(ui, "MIXER SERVICE", |ui| {
                match running {
                    Some(running) if running => status_pill(ui, "Running", GOOD),
                    Some(_) => status_pill(ui, "Stopped", TEXT_MUTED),
                    None if mixer_available => status_pill(ui, "Stopped", TEXT_MUTED),
                    None => status_pill(ui, "Unavailable", BAD),
                }
            });
            ui.add_space(10.0);
            match running {
                Some(_) => {
                    let target = target.unwrap_or_else(|| "auto".into());
                    info_row(ui, "Target", &short_device(&target));
                    info_row(ui, "Dial mode", dial.unwrap_or("ChatMix"));
                }
                None => {
                    ui.label(
                        RichText::new(mixer_unavailable_message(mixer_error.as_deref()))
                            .size(12.0)
                            .color(BAD),
                    );
                }
            }
            ui.add_space(10.0);
            #[cfg(target_os = "linux")]
            {
                ui.label(
                    RichText::new(
                        "Start the mixer with the command below or the systemd user service.",
                    )
                    .size(12.0)
                    .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(BG_RECESSED)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new("coldsteel mix run")
                                .monospace()
                                .color(TEXT_PRIMARY),
                        );
                    });
            }
            #[cfg(not(target_os = "linux"))]
            {
                ui.label(
                    RichText::new("PipeWire audio mixing is only available on Linux.")
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
            }
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            card_header(ui, "HEADSET NOISE CONTROL", |_ui| {});
            ui.add_space(10.0);
            ui.label(
                RichText::new("Noise control stays on the base station, same as GG.")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
            ui.add_space(10.0);
            let width = ui.available_width().min(330.0);
            self.noise_control_segmented(ui, width);
        });
    }

    fn noise_control_segmented(&mut self, ui: &mut egui::Ui, width: f32) {
        let current = self
            .snap
            .device
            .status
            .map(|s| (s.noise_control as usize).min(NOISE_MODES.len() - 1))
            .unwrap_or(0);
        let device_ok = self.device_ok();
        let picked = ui
            .add_enabled_ui(device_ok, |ui| {
                segmented(ui, &["Off", "Transparency", "ANC"], current, width)
            })
            .inner;
        if let Some(idx) = picked {
            if idx != current {
                self.set_anc(NOISE_MODES[idx]);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum NavIcon {
    Home,
    Engine,
    Sonar,
    Replay,
    Profiles,
    Setups,
    Settings,
}

fn nav_icon(page: Page) -> NavIcon {
    match page {
        Page::Home => NavIcon::Home,
        Page::Engine => NavIcon::Engine,
        Page::Sonar => NavIcon::Sonar,
        Page::Replay => NavIcon::Replay,
        Page::Profiles => NavIcon::Profiles,
        Page::Setups => NavIcon::Setups,
        Page::Settings => NavIcon::Settings,
    }
}

fn draw_nav_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    icon: NavIcon,
    color: Color32,
    bg: Color32,
) {
    let stroke = egui::Stroke::new(1.6, color);
    let l = rect.left();
    let r = rect.right();
    let t = rect.top();
    let b = rect.bottom();
    let cx = rect.center().x;
    let cy = rect.center().y;
    match icon {
        NavIcon::Home => {
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(l + 1.0, cy),
                    egui::pos2(cx, t + 1.0),
                    egui::pos2(r - 1.0, cy),
                ],
                stroke,
            ));
            painter.line_segment([egui::pos2(l + 3.0, cy), egui::pos2(l + 3.0, b - 1.0)], stroke);
            painter.line_segment([egui::pos2(r - 3.0, cy), egui::pos2(r - 3.0, b - 1.0)], stroke);
            painter.line_segment(
                [egui::pos2(l + 3.0, b - 1.0), egui::pos2(r - 3.0, b - 1.0)],
                stroke,
            );
            painter.rect_stroke(
                egui::Rect::from_min_size(egui::pos2(cx - 2.0, b - 6.0), egui::vec2(4.0, 5.0)),
                1.0,
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        NavIcon::Engine => {
            for (y, kx) in [(t + 4.0, l + 5.0), (cy, r - 5.0), (b - 4.0, cx)] {
                painter.line_segment([egui::pos2(l + 1.0, y), egui::pos2(r - 1.0, y)], stroke);
                painter.circle(egui::pos2(kx, y), 2.4, bg, stroke);
            }
        }
        NavIcon::Sonar => {
            for (x, ky) in [(l + 4.0, t + 5.0), (cx, b - 5.0), (r - 4.0, cy)] {
                painter.line_segment([egui::pos2(x, t + 1.0), egui::pos2(x, b - 1.0)], stroke);
                painter.circle(egui::pos2(x, ky), 2.4, bg, stroke);
            }
        }
        NavIcon::Replay => {
            painter.rect_stroke(
                egui::Rect::from_min_size(
                    egui::pos2(l + 1.0, t + 3.0),
                    egui::vec2(r - l - 2.0, b - t - 6.0),
                ),
                2.0,
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.add(egui::Shape::convex_polygon(
                vec![
                    egui::pos2(cx - 3.0, cy - 4.5),
                    egui::pos2(cx + 4.5, cy),
                    egui::pos2(cx - 3.0, cy + 4.5),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }
        NavIcon::Profiles => {
            let mut points = Vec::with_capacity(11);
            for i in 0..=10 {
                let x = l + 1.0 + (r - l - 2.0) * i as f32 / 10.0;
                let wave = (i as f32 * 0.85).sin();
                points.push(egui::pos2(x, cy + wave * (b - t) * 0.28));
            }
            painter.add(egui::Shape::line(points, stroke));
        }
        NavIcon::Setups => {
            painter.rect_stroke(
                egui::Rect::from_min_size(
                    egui::pos2(l + 1.0, t + 4.0),
                    egui::vec2(r - l - 5.0, b - t - 7.0),
                ),
                2.0,
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                egui::Rect::from_min_size(
                    egui::pos2(l + 4.0, t + 1.0),
                    egui::vec2(r - l - 5.0, b - t - 7.0),
                ),
                2.0,
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        NavIcon::Settings => {
            painter.circle(egui::pos2(cx, cy), 4.0, bg, stroke);
            painter.circle_filled(egui::pos2(cx, cy), 1.5, color);
            for i in 0..8 {
                let angle = i as f32 * std::f32::consts::TAU / 8.0;
                let dir = egui::vec2(angle.cos(), angle.sin());
                painter.line_segment(
                    [egui::pos2(cx, cy) + dir * 5.2, egui::pos2(cx, cy) + dir * 7.4],
                    stroke,
                );
            }
        }
    }
}

fn nav_row(ui: &mut egui::Ui, label: &str, icon: NavIcon, active: bool) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 40.0), egui::Sense::click());
    let hovered = response.hovered();
    if ui.is_rect_visible(rect) {
        let bg = if active {
            ACCENT_TINT
        } else if hovered {
            BG_ELEVATED
        } else {
            Color32::TRANSPARENT
        };
        let painter = ui.painter();
        if bg != Color32::TRANSPARENT {
            painter.rect_filled(rect, 10.0, bg);
        }
        if active {
            painter.rect_stroke(
                rect,
                10.0,
                egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.65)),
                egui::StrokeKind::Inside,
            );
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 2.0, rect.center().y - 10.0),
                egui::vec2(3.0, 20.0),
            );
            painter.rect_filled(bar, 1.5, ACCENT);
        }
        let ink = if active {
            ACCENT
        } else if hovered {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 28.0, rect.center().y),
            egui::vec2(18.0, 18.0),
        );
        let icon_bg = if active {
            ACCENT_TINT
        } else if hovered {
            BG_ELEVATED
        } else {
            BG_SIDEBAR
        };
        draw_nav_icon(painter, icon_rect, icon, ink, icon_bg);
        let text_color = if active || hovered { TEXT_PRIMARY } else { TEXT_MUTED };
        painter.text(
            egui::pos2(rect.left() + 48.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(13.0),
            text_color,
        );
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn hline(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 0.0, BORDER_SUBTLE);
    }
}

fn page_header(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    right: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new(title)
                    .size(28.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.label(RichText::new(subtitle).size(12.5).color(TEXT_MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            right(ui);
        });
    });
    ui.add_space(10.0);
    hline(ui);
    ui.add_space(14.0);
}

fn status_dot(ui: &mut egui::Ui, ok: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .circle_filled(rect.center(), 3.5, if ok { GOOD } else { BAD });
    }
}

fn status_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    let text_w = ui
        .painter()
        .layout_no_wrap(
            text.to_owned(),
            egui::FontId::proportional(11.0),
            TEXT_PRIMARY,
        )
        .size()
        .x;
    let width = (text_w + 22.0).max(56.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if color == GOOD {
            Color32::from_rgba_unmultiplied(61, 220, 132, 36)
        } else if color == BAD {
            Color32::from_rgba_unmultiplied(242, 116, 116, 36)
        } else if color == ACCENT {
            Color32::from_rgba_unmultiplied(255, 77, 0, 36)
        } else {
            BG_ELEVATED
        };
        painter.rect_filled(rect, 11.0, fill);
        painter.rect_stroke(
            rect,
            11.0,
            egui::Stroke::new(1.0, color.gamma_multiply(0.55)),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(11.0),
            color,
        );
    }
}

fn eyebrow_pill(ui: &mut egui::Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(84.0, 20.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 10.0, BG_ELEVATED);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(11.0),
            TEXT_MUTED,
        );
    }
}

fn stat_tile(
    ui: &mut egui::Ui,
    caption: &str,
    value: &str,
    width: f32,
    height: f32,
    value_color: Color32,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            10.0,
            BG_RECESSED,
            egui::Stroke::new(1.0, BORDER_SUBTLE),
            egui::StrokeKind::Inside,
        );
        let compact = height < 64.0;
        painter.text(
            egui::pos2(rect.left() + 12.0, rect.top() + if compact { 15.0 } else { 17.0 }),
            egui::Align2::LEFT_CENTER,
            caption,
            egui::FontId::proportional(11.0),
            TEXT_MUTED,
        );
        painter.text(
            egui::pos2(rect.left() + 12.0, rect.top() + if compact { 37.0 } else { 47.0 }),
            egui::Align2::LEFT_CENTER,
            value,
            egui::FontId::proportional(if compact { 18.0 } else { 20.0 }),
            value_color,
        );
    }
}

fn stat_card(ui: &mut egui::Ui, width: f32, caption: &str, value: &str, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 84.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            12.0,
            BG_SURFACE,
            egui::Stroke::new(1.0, BORDER_SUBTLE),
            egui::StrokeKind::Inside,
        );
        let chip = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 14.0, rect.top() + 16.0),
            egui::vec2(20.0, 20.0),
        );
        painter.rect_filled(chip, 6.0, ACCENT_TINT);
        painter.circle_filled(chip.center(), 4.0, color);
        painter.text(
            egui::pos2(rect.left() + 44.0, rect.top() + 28.0),
            egui::Align2::LEFT_CENTER,
            value,
            egui::FontId::proportional(20.0),
            TEXT_PRIMARY,
        );
        painter.text(
            egui::pos2(rect.left() + 44.0, rect.top() + 54.0),
            egui::Align2::LEFT_CENTER,
            caption,
            egui::FontId::proportional(11.5),
            TEXT_MUTED,
        );
    }
}

fn channel_mini_tile(
    ui: &mut egui::Ui,
    width: f32,
    label: &str,
    value: &str,
    color: Color32,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 58.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            8.0,
            BG_RECESSED,
            egui::Stroke::new(1.0, BORDER_SUBTLE),
            egui::StrokeKind::Inside,
        );
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 8.0, rect.top() + 1.5),
            egui::vec2((width - 16.0).max(1.0), 3.0),
        );
        painter.rect_filled(bar, 1.5, color);
        painter.text(
            egui::pos2(rect.left() + 8.0, rect.top() + 22.0),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(11.0),
            TEXT_MUTED,
        );
        painter.text(
            egui::pos2(rect.left() + 8.0, rect.top() + 42.0),
            egui::Align2::LEFT_CENTER,
            value,
            egui::FontId::proportional(18.0),
            TEXT_PRIMARY,
        );
    }
}

fn channel_dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 16.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().circle_filled(rect.center(), 3.0, color);
    }
}

#[derive(Clone, Copy)]
enum BtnKind {
    Primary,
    Secondary,
    Danger,
    Ghost,
}

fn paint_button(
    ui: &mut egui::Ui,
    label: &str,
    kind: BtnKind,
    width: f32,
    height: f32,
) -> egui::Response {
    let enabled = ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), sense);
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let pressed = enabled && response.is_pointer_button_down_on();
        let (fill, stroke, text_color) = match kind {
            BtnKind::Primary => {
                if !enabled {
                    (BG_ELEVATED, BORDER_SUBTLE, TEXT_MUTED)
                } else if pressed {
                    (Color32::from_rgb(214, 64, 0), ACCENT, ACCENT_INK)
                } else if hovered {
                    (
                        Color32::from_rgb(255, 104, 36),
                        Color32::from_rgb(255, 150, 96),
                        ACCENT_INK,
                    )
                } else {
                    (ACCENT, ACCENT, ACCENT_INK)
                }
            }
            BtnKind::Secondary => {
                if !enabled {
                    (BG_ELEVATED, BORDER_SUBTLE, TEXT_MUTED)
                } else if pressed {
                    (ACCENT_TINT, ACCENT, ACCENT_TEXT)
                } else if hovered {
                    (BG_HOVER, BORDER_CONTROL, TEXT_PRIMARY)
                } else {
                    (BG_ELEVATED, BORDER_CONTROL, TEXT_PRIMARY)
                }
            }
            BtnKind::Danger => {
                if !enabled {
                    (BG_ELEVATED, BORDER_SUBTLE, TEXT_MUTED)
                } else if pressed {
                    (
                        Color32::from_rgb(88, 32, 36),
                        DANGER_STROKE,
                        Color32::from_rgb(255, 150, 150),
                    )
                } else if hovered {
                    (
                        Color32::from_rgb(84, 34, 38),
                        DANGER_STROKE,
                        Color32::from_rgb(255, 138, 138),
                    )
                } else {
                    (DANGER_BG, DANGER_STROKE, BAD)
                }
            }
            BtnKind::Ghost => {
                if !enabled {
                    (Color32::TRANSPARENT, Color32::TRANSPARENT, TEXT_MUTED)
                } else if hovered {
                    (BG_HOVER, BORDER_CONTROL, TEXT_PRIMARY)
                } else {
                    (Color32::TRANSPARENT, Color32::TRANSPARENT, TEXT_MUTED)
                }
            }
        };
        let painter = ui.painter();
        if fill != Color32::TRANSPARENT {
            painter.rect_filled(rect, 6.0, fill);
        }
        if stroke != Color32::TRANSPARENT {
            painter.rect_stroke(
                rect,
                6.0,
                egui::Stroke::new(1.0, stroke),
                egui::StrokeKind::Inside,
            );
        }
        if response.has_focus() {
            painter.rect_stroke(
                rect,
                6.0,
                egui::Stroke::new(1.0, ACCENT),
                egui::StrokeKind::Outside,
            );
        }
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            text_color,
        );
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn button(ui: &mut egui::Ui, label: &str, kind: BtnKind) -> egui::Response {
    let text_w = ui
        .painter()
        .layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(13.0),
            TEXT_PRIMARY,
        )
        .size()
        .x;
    let min_w = if matches!(kind, BtnKind::Ghost) {
        26.0
    } else {
        88.0
    };
    let width = (text_w + 28.0).max(min_w);
    paint_button(ui, label, kind, width, 32.0)
}

fn button_sized(
    ui: &mut egui::Ui,
    label: &str,
    kind: BtnKind,
    width: f32,
    height: f32,
) -> egui::Response {
    paint_button(ui, label, kind, width, height)
}

fn segmented(
    ui: &mut egui::Ui,
    options: &[&str],
    selected: usize,
    width: f32,
) -> Option<usize> {
    if options.is_empty() {
        return None;
    }
    let enabled = ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 34.0), sense);
    let inner = rect.shrink(3.0);
    let opt_w = inner.width() / options.len() as f32;
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, 17.0, BG_RECESSED);
        painter.rect_stroke(
            rect,
            17.0,
            egui::Stroke::new(1.0, BORDER_CONTROL),
            egui::StrokeKind::Inside,
        );
        for (i, label) in options.iter().enumerate() {
            let opt_rect = egui::Rect::from_min_size(
                egui::pos2(inner.left() + opt_w * i as f32, inner.top()),
                egui::vec2(opt_w, inner.height()),
            );
            let active = i == selected;
            let hovered = enabled
                && response.hovered()
                && response
                    .hover_pos()
                    .map(|p| opt_rect.contains(p))
                    .unwrap_or(false);
            if active {
                painter.rect_filled(opt_rect, 14.0, ACCENT_TINT);
                painter.rect_stroke(
                    opt_rect,
                    14.0,
                    egui::Stroke::new(1.0, ACCENT),
                    egui::StrokeKind::Inside,
                );
            } else if hovered {
                painter.rect_filled(opt_rect, 14.0, BG_ELEVATED);
            }
            let color = if !enabled {
                TEXT_MUTED.gamma_multiply(0.6)
            } else if active {
                ACCENT_TEXT
            } else {
                TEXT_MUTED
            };
            painter.text(
                opt_rect.center(),
                egui::Align2::CENTER_CENTER,
                *label,
                egui::FontId::proportional(12.0),
                color,
            );
        }
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if enabled && response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let idx = (((pos.x - inner.left()) / opt_w).floor() as isize)
                .clamp(0, options.len() as isize - 1) as usize;
            if idx != selected {
                return Some(idx);
            }
        }
    }
    None
}

fn pill_tabs(
    ui: &mut egui::Ui,
    labels: &[&str],
    selected: usize,
    tab_width: f32,
) -> Option<usize> {
    let width = labels.len() as f32 * tab_width + 6.0;
    segmented(ui, labels, selected, width)
}

fn filter_chip(ui: &mut egui::Ui, label: &str, selected: bool, color: Color32) -> egui::Response {
    let text_w = ui
        .painter()
        .layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(12.0),
            TEXT_PRIMARY,
        )
        .size()
        .x;
    let width = text_w + 20.0;
    let enabled = ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 26.0), sense);
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = enabled && response.hovered();
        let (fill, stroke, text) = if selected {
            (ACCENT_TINT, egui::Stroke::new(1.0, color), TEXT_PRIMARY)
        } else if hovered {
            (
                BG_HOVER,
                egui::Stroke::new(1.0, BORDER_CONTROL),
                TEXT_PRIMARY,
            )
        } else {
            (
                BG_ELEVATED,
                egui::Stroke::new(1.0, BORDER_SUBTLE),
                TEXT_MUTED,
            )
        };
        painter.rect_filled(rect, 13.0, fill);
        painter.rect_stroke(rect, 13.0, stroke, egui::StrokeKind::Inside);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(12.0),
            text,
        );
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn sub_nav_item(ui: &mut egui::Ui, label: &str, active: bool, width: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
    let hovered = response.hovered();
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let bg = if active {
            ACCENT_TINT
        } else if hovered {
            BG_ELEVATED
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            painter.rect_filled(rect, 10.0, bg);
        }
        if active {
            painter.rect_stroke(
                rect,
                10.0,
                egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.65)),
                egui::StrokeKind::Inside,
            );
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 2.0, rect.center().y - 9.0),
                egui::vec2(3.0, 18.0),
            );
            painter.rect_filled(bar, 1.5, ACCENT);
        }
        let color = if active || hovered {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        painter.text(
            egui::pos2(rect.left() + 16.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(13.0),
            color,
        );
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn info_row(ui: &mut egui::Ui, label: &str, value: &str) {
    let width = ui.available_width();
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.0).color(TEXT_MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let shown = ellipsize(ui, value, (width - 110.0).max(60.0), 13.0);
            ui.label(RichText::new(shown).color(TEXT_PRIMARY));
        });
    });
}

fn ellipsize(ui: &egui::Ui, text: &str, max_width: f32, size: f32) -> String {
    let font = egui::FontId::proportional(size);
    let measure = |s: &str| {
        ui.painter()
            .layout_no_wrap(s.to_owned(), font.clone(), TEXT_PRIMARY)
            .size()
            .x
    };
    if measure(text) <= max_width {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate = format!("{}…", chars.iter().collect::<String>());
        if measure(&candidate) <= max_width {
            return candidate;
        }
    }
    "…".into()
}

fn clip_row(
    ui: &mut egui::Ui,
    clip: &replay::SavedClip,
    selected: bool,
    width: f32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 46.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, 8.0, ACCENT_TINT);
            painter.rect_stroke(
                rect,
                8.0,
                egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.65)),
                egui::StrokeKind::Inside,
            );
        } else if hovered {
            painter.rect_filled(rect, 8.0, BG_ELEVATED);
        }
        let name = ellipsize(ui, &clip.name, (width - 20.0).max(30.0), 12.0);
        painter.text(
            egui::pos2(rect.left() + 10.0, rect.top() + 15.0),
            egui::Align2::LEFT_CENTER,
            name,
            egui::FontId::proportional(12.0),
            if selected || hovered {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            },
        );
        painter.text(
            egui::pos2(rect.left() + 10.0, rect.top() + 32.0),
            egui::Align2::LEFT_CENTER,
            format!("{} · {}", clip_size_label(clip.size), clip_age(clip.modified)),
            egui::FontId::proportional(11.0),
            TEXT_MUTED,
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PresetRowAction {
    None,
    Select,
    AskDelete,
    ConfirmDelete,
    CancelDelete,
}

fn preset_small_button(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    id: egui::Id,
    label: &str,
    danger: bool,
) -> egui::Response {
    let response = ui.interact(rect, id, egui::Sense::click());
    let hovered = response.hovered();
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let (fill, stroke, ink) = if danger {
            if hovered {
                (
                    Color32::from_rgb(84, 34, 38),
                    DANGER_STROKE,
                    Color32::from_rgb(255, 138, 138),
                )
            } else {
                (DANGER_BG, DANGER_STROKE, BAD)
            }
        } else if hovered {
            (BG_HOVER, BORDER_CONTROL, TEXT_PRIMARY)
        } else {
            (BG_ELEVATED, BORDER_CONTROL, TEXT_PRIMARY)
        };
        painter.rect_filled(rect, 6.0, fill);
        painter.rect_stroke(
            rect,
            6.0,
            egui::Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(11.0),
            ink,
        );
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn preset_row(
    ui: &mut egui::Ui,
    channel: &str,
    name: &str,
    badge: &str,
    selected: bool,
    applied: bool,
    is_user: bool,
    confirming_delete: bool,
    width: f32,
) -> PresetRowAction {
    let (rect, hover_sense) =
        ui.allocate_exact_size(egui::vec2(width, 40.0), egui::Sense::hover());
    let btn_h = 22.0;
    let btn_y = rect.center().y - btn_h / 2.0;
    let btn_right = rect.right() - 8.0;
    let confirm_rect = if confirming_delete {
        Some(egui::Rect::from_min_size(
            egui::pos2(btn_right - 56.0, btn_y),
            egui::vec2(56.0, btn_h),
        ))
    } else {
        None
    };
    let cancel_rect = if confirming_delete {
        Some(egui::Rect::from_min_size(
            egui::pos2(btn_right - 56.0 - 6.0 - 46.0, btn_y),
            egui::vec2(46.0, btn_h),
        ))
    } else {
        None
    };
    let delete_rect = if !confirming_delete && is_user {
        Some(egui::Rect::from_min_size(
            egui::pos2(btn_right - 24.0, btn_y),
            egui::vec2(24.0, btn_h),
        ))
    } else {
        None
    };
    let buttons_left = confirm_rect
        .or(delete_rect)
        .map(|first| match cancel_rect {
            Some(cancel) => cancel.left().min(first.left()),
            None => first.left(),
        })
        .unwrap_or(rect.right());
    let main_rect = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(buttons_left.max(rect.left() + 1.0), rect.max.y),
    );
    let row_response = ui.interact(
        main_rect,
        ui.make_persistent_id(("preset-row", channel, name)),
        egui::Sense::click(),
    );
    if ui.is_rect_visible(rect) {
        let hovered = hover_sense.hovered() || row_response.hovered();
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, 8.0, ACCENT_TINT);
            painter.rect_stroke(
                rect,
                8.0,
                egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.65)),
                egui::StrokeKind::Inside,
            );
        } else if hovered {
            painter.rect_filled(rect, 8.0, BG_ELEVATED);
        }
        let mut right = match delete_rect {
            Some(r) => r.left() - 4.0,
            None => btn_right,
        };
        if !confirming_delete {
            if applied {
                let label = "Applied";
                let w = painter
                    .layout_no_wrap(
                        label.to_owned(),
                        egui::FontId::proportional(10.5),
                        GOOD,
                    )
                    .size()
                    .x
                    + 16.0;
                let pill = egui::Rect::from_min_size(
                    egui::pos2(right - w, rect.center().y - 9.0),
                    egui::vec2(w, 18.0),
                );
                painter.rect_filled(
                    pill,
                    9.0,
                    Color32::from_rgba_unmultiplied(61, 220, 132, 36),
                );
                painter.text(
                    pill.center(),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::proportional(10.5),
                    GOOD,
                );
                right -= w + 4.0;
            }
            if !badge.is_empty() {
                let badge_color = if badge == "Custom" { ACCENT } else { TEXT_MUTED };
                let w = painter
                    .layout_no_wrap(
                        badge.to_owned(),
                        egui::FontId::proportional(10.5),
                        badge_color,
                    )
                    .size()
                    .x
                    + 16.0;
                let pill = egui::Rect::from_min_size(
                    egui::pos2(right - w, rect.center().y - 9.0),
                    egui::vec2(w, 18.0),
                );
                painter.rect_filled(pill, 9.0, BG_RECESSED);
                painter.rect_stroke(
                    pill,
                    9.0,
                    egui::Stroke::new(1.0, BORDER_SUBTLE),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    pill.center(),
                    egui::Align2::CENTER_CENTER,
                    badge,
                    egui::FontId::proportional(10.5),
                    badge_color,
                );
                right -= w + 4.0;
            }
        }
        let text_w = if confirming_delete {
            (cancel_rect.map(|r| r.left()).unwrap_or(btn_right) - rect.left() - 12.0).max(20.0)
        } else {
            (right - rect.left() - 12.0).max(20.0)
        };
        let shown = ellipsize(ui, name, text_w, 12.5);
        painter.text(
            egui::pos2(rect.left() + 12.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            shown,
            egui::FontId::proportional(12.5),
            if selected || hovered {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            },
        );
    }
    let mut action = PresetRowAction::None;
    if let Some(r) = confirm_rect {
        let id = ui.make_persistent_id(("preset-confirm-delete", channel, name));
        if preset_small_button(ui, r, id, "Confirm", true).clicked() {
            action = PresetRowAction::ConfirmDelete;
        }
    } else if let Some(r) = delete_rect {
        let id = ui.make_persistent_id(("preset-delete", channel, name));
        if preset_small_button(ui, r, id, "×", true).clicked() {
            action = PresetRowAction::AskDelete;
        }
    }
    if action == PresetRowAction::None {
        if let Some(r) = cancel_rect {
            let id = ui.make_persistent_id(("preset-cancel-delete", channel, name));
            if preset_small_button(ui, r, id, "Cancel", false).clicked() {
                action = PresetRowAction::CancelDelete;
            }
        }
    }
    if action == PresetRowAction::None && !confirming_delete && row_response.clicked() {
        action = PresetRowAction::Select;
    }
    if row_response.hovered() || hover_sense.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    action
}

fn clip_size_label(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn clip_age_label(now: u64, modified: u64) -> String {
    if modified == 0 || modified > now {
        return "unknown".into();
    }
    let secs = now - modified;
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

fn clip_age(modified: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    clip_age_label(now, modified)
}

fn active_profile_slug<'a>(
    active_profile: Option<&'a str>,
    selected_config: &'a str,
) -> Option<&'a str> {
    match active_profile {
        Some(slug) => Some(slug),
        None if selected_config != "default" => Some(selected_config),
        None => None,
    }
}

fn hw_eq_non_flat(preset: u8, bands: &[f64; 10]) -> bool {
    if preset == 0 {
        return false;
    }
    if preset == 4 {
        return bands.iter().any(|band| band.abs() > 0.05);
    }
    true
}

fn fx_has_software_eq(fx: &ChannelFx) -> bool {
    fx.bass.abs() > 1e-6
        || fx.voice.abs() > 1e-6
        || fx.treble.abs() > 1e-6
        || fx
            .filters
            .iter()
            .any(|filter| filter.enabled && filter.gain.abs() > 1e-6)
}

fn any_software_eq_active(sonar: &sonar::SonarFx) -> bool {
    sonar::SONAR_CHANNELS
        .iter()
        .filter_map(|channel| sonar.get(*channel))
        .any(fx_has_software_eq)
}

fn spatial_azimuths_default(azimuth: &[f32; 7]) -> bool {
    let defaults = sonar::default_spatial_azimuth();
    azimuth.iter().zip(defaults).all(|(value, default)| {
        let diff = (value - default).abs() % 360.0;
        diff < 0.01 || (360.0 - diff).abs() < 0.01
    })
}

fn spatial_group_row(
    ui: &mut egui::Ui,
    title: &str,
    azimuth: &mut [f32; 7],
    indices: &[usize],
    color: Color32,
) -> bool {
    ui.label(RichText::new(title).size(11.0).color(TEXT_MUTED));
    let gap = 14.0;
    let cols = indices.len().max(1) as f32;
    let width = ((ui.available_width() - gap * (cols - 1.0)) / cols)
        .floor()
        .max(80.0);
    let mut moved = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for &idx in indices {
            let response = slider_field(
                ui,
                sonar::SPATIAL_SPEAKERS[idx],
                &mut azimuth[idx],
                0.0,
                359.0,
                false,
                1.0,
                0,
                "°",
                width,
                color,
            );
            moved |= slider_released(&response);
        }
    });
    ui.add_space(8.0);
    moved
}

fn fx_is_custom(fx: &ChannelFx) -> bool {
    fx.preset != "Flat"
        || fx.bass.abs() > 1e-6
        || fx.voice.abs() > 1e-6
        || fx.treble.abs() > 1e-6
        || fx
            .filters
            .iter()
            .any(|filter| filter.enabled && filter.gain.abs() > 1e-6)
}

fn profile_fx_summary(profile: &Profile) -> String {
    let mut custom = 0usize;
    let mut spatial = Vec::new();
    for channel in sonar::SONAR_CHANNELS {
        let Some(fx) = profile.mixer.sonar.get(channel) else {
            continue;
        };
        if fx_is_custom(fx) {
            custom += 1;
        }
        if fx.spatial {
            spatial.push(match channel {
                "game" => "Game",
                "chat" => "Chat",
                "media" => "Media",
                "aux" => "Aux",
                "mic" => "Mic",
                _ => channel,
            });
        }
    }
    let fx_text = if custom == 0 {
        "FX flat".to_string()
    } else {
        format!("{custom} custom FX")
    };
    let spatial_text = if spatial.is_empty() {
        "Spatial off".to_string()
    } else {
        format!("Spatial: {}", spatial.join(", "))
    };
    format!("{fx_text} · {spatial_text}")
}

fn sonar_tab_for_channel(channel: &str) -> SonarTab {
    match channel {
        "game" => SonarTab::Game,
        "chat" => SonarTab::Chat,
        "media" => SonarTab::Media,
        "aux" => SonarTab::Aux,
        "mic" => SonarTab::Mic,
        _ => SonarTab::Mixer,
    }
}

fn h_slider(
    ui: &mut egui::Ui,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    logarithmic: bool,
    width: f32,
    color: Color32,
) -> egui::Response {
    let enabled = ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::hover()
    };
    let (rect, mut response) = ui.allocate_exact_size(egui::vec2(width.max(24.0), 24.0), sense);
    let min = *range.start();
    let max = *range.end();
    let track = egui::Rect::from_center_size(rect.center(), egui::vec2(rect.width() - 16.0, 5.0));
    if enabled && (response.dragged() || response.clicked()) {
        if let Some(pos) = response.interact_pointer_pos() {
            let t = ((pos.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0) as f64;
            let mut next = if logarithmic && min > 0.0 && max > min {
                min * (max / min).powf(t)
            } else {
                min + t * (max - min)
            };
            if step > 0.0 {
                next = (next / step).round() * step;
            }
            next = next.clamp(min, max);
            if (next - *value).abs() > f64::EPSILON {
                *value = next;
                response.mark_changed();
            }
        }
    }
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let dragging = enabled && response.dragged();
        let painter = ui.painter();
        painter.rect_filled(track, 2.5, BG_RECESSED);
        painter.rect_stroke(
            track,
            2.5,
            egui::Stroke::new(1.0, BORDER_CONTROL),
            egui::StrokeKind::Inside,
        );
        let t = if max > min {
            if logarithmic && min > 0.0 {
                ((*value / min).ln() / (max / min).ln()).clamp(0.0, 1.0)
            } else {
                ((*value - min) / (max - min)).clamp(0.0, 1.0)
            }
        } else {
            0.0
        };
        let thumb_x = track.left() + t as f32 * track.width();
        let fill = egui::Rect::from_min_max(track.left_top(), egui::pos2(thumb_x, track.bottom()));
        let fill_color = if enabled {
            color
        } else {
            color.gamma_multiply(0.35)
        };
        painter.rect_filled(fill, 2.5, fill_color);
        let radius = if hovered || dragging { 8.0 } else { 7.0 };
        painter.circle_filled(
            egui::pos2(thumb_x, rect.center().y),
            radius,
            if hovered || dragging {
                Color32::WHITE
            } else {
                Color32::from_rgb(238, 241, 246)
            },
        );
        painter.circle_stroke(
            egui::pos2(thumb_x, rect.center().y),
            radius,
            egui::Stroke::new(
                1.5,
                if hovered || dragging {
                    color
                } else {
                    ACCENT_INK
                },
            ),
        );
        if response.has_focus() {
            painter.rect_stroke(
                rect.shrink(1.0),
                6.0,
                egui::Stroke::new(1.0, ACCENT),
                egui::StrokeKind::Inside,
            );
        }
    }
    if enabled && (response.hovered() || response.dragged()) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn slider_field(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut f32,
    min: f32,
    max: f32,
    logarithmic: bool,
    step: f64,
    decimals: usize,
    suffix: &str,
    width: f32,
    color: Color32,
) -> egui::Response {
    let mut current = *value as f64;
    let text = format!("{:.*}{}", decimals, current, suffix);
    ui.allocate_ui_with_layout(
        egui::vec2(width, 46.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).size(12.0).color(TEXT_MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(&text)
                            .monospace()
                            .size(12.0)
                            .color(TEXT_PRIMARY),
                    );
                });
            });
            let response = h_slider(
                ui,
                &mut current,
                min as f64..=max as f64,
                step,
                logarithmic,
                width,
                color,
            );
            if (current - *value as f64).abs() > f64::EPSILON {
                *value = current as f32;
            }
            response
        },
    )
    .inner
}

fn engine_row<R>(
    ui: &mut egui::Ui,
    label: &str,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let width = ui.available_width();
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(136.0, 28.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(RichText::new(label).size(13.0).color(TEXT_PRIMARY));
            },
        );
        ui.allocate_ui_with_layout(
            egui::vec2((width - 144.0).max(100.0), 28.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| add(ui),
        )
        .inner
    })
    .inner
}

fn engine_slider_row(
    ui: &mut egui::Ui,
    label: &str,
    value_text: &str,
    add: impl FnOnce(&mut egui::Ui, f32) -> egui::Response,
) -> egui::Response {
    let width = ui.available_width();
    let slider_w = (width - 136.0 - 8.0 - 48.0 - 8.0).max(80.0);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(136.0, 28.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(RichText::new(label).size(13.0).color(TEXT_PRIMARY));
            },
        );
        let response = add(ui, slider_w);
        ui.allocate_ui_with_layout(
            egui::vec2(48.0, 28.0),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                ui.label(
                    RichText::new(value_text)
                        .monospace()
                        .size(12.5)
                        .color(TEXT_PRIMARY),
                );
            },
        );
        response
    })
    .inner
}

fn config_row(
    ui: &mut egui::Ui,
    name: &str,
    selected: bool,
    width: f32,
) -> egui::Response {
    let enabled = ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 34.0), sense);
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, 8.0, ACCENT_TINT);
            painter.rect_stroke(
                rect,
                8.0,
                egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.65)),
                egui::StrokeKind::Inside,
            );
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 1.0, rect.center().y - 9.0),
                egui::vec2(3.0, 18.0),
            );
            painter.rect_filled(bar, 1.5, ACCENT);
        } else if hovered {
            painter.rect_filled(rect, 8.0, BG_ELEVATED);
        }
        let text = ellipsize(ui, name, (width - 26.0).max(20.0), 13.0);
        painter.text(
            egui::pos2(rect.left() + 12.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            text,
            egui::FontId::proportional(13.0),
            if selected || hovered {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            },
        );
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(BG_SURFACE)
        .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(12.0)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_min_width(ui.available_width());
                add(ui);
            });
        });
}

fn card_header(ui: &mut egui::Ui, title: &str, right: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(title)
                .size(11.5)
                .strong()
                .color(TEXT_MUTED),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            right(ui);
        });
    });
}

fn draw_headset(painter: &egui::Painter, rect: egui::Rect, online: bool, muted: bool) {
    let c = rect.center();
    let s = (rect.width() * 0.62 / 196.0)
        .min(rect.height() * 0.58 / 230.0)
        .clamp(0.75, 1.25);
    let steel = Color32::from_rgb(72, 78, 89);
    let steel_hi = Color32::from_rgb(110, 118, 133);
    let shell = Color32::from_rgb(37, 42, 51);
    let shell_stroke = Color32::from_rgb(75, 82, 96);
    let band_inner = Color32::from_rgb(37, 42, 51);
    let yoke = Color32::from_rgb(94, 101, 115);
    let plate = Color32::from_rgb(123, 131, 148);
    let pad = Color32::from_rgb(21, 24, 30);
    let pad_stroke = Color32::from_rgb(45, 51, 64);

    let outer_center = egui::pos2(c.x, c.y - 22.0 * s);
    let mut arc = Vec::with_capacity(49);
    for i in 0..=48 {
        let t = i as f32 / 48.0;
        let angle = (-10.0_f32 + 200.0 * t).to_radians();
        arc.push(egui::pos2(
            outer_center.x + angle.cos() * 84.0 * s,
            outer_center.y - angle.sin() * 86.0 * s,
        ));
    }
    painter.add(egui::Shape::line(arc, egui::Stroke::new(8.5 * s, steel)));
    let mut highlight = Vec::with_capacity(41);
    for i in 0..=40 {
        let t = i as f32 / 40.0;
        let angle = (25.0_f32 + 130.0 * t).to_radians();
        highlight.push(egui::pos2(
            outer_center.x + angle.cos() * 84.0 * s,
            outer_center.y - angle.sin() * 86.0 * s,
        ));
    }
    painter.add(egui::Shape::line(
        highlight,
        egui::Stroke::new(1.5 * s, steel_hi),
    ));

    let inner_center = egui::pos2(c.x, c.y - 16.0 * s);
    let mut comfort = Vec::with_capacity(37);
    for i in 0..=36 {
        let t = i as f32 / 36.0;
        let angle = (10.0_f32 + 160.0 * t).to_radians();
        comfort.push(egui::pos2(
            inner_center.x + angle.cos() * 72.0 * s,
            inner_center.y - angle.sin() * 62.0 * s,
        ));
    }
    painter.add(egui::Shape::line(
        comfort,
        egui::Stroke::new(4.5 * s, band_inner),
    ));

    for side in [-1.0_f32, 1.0] {
        painter.line_segment(
            [
                egui::pos2(c.x + side * 84.0 * s, c.y - 16.0 * s),
                egui::pos2(c.x + side * 78.0 * s, c.y + 18.0 * s),
            ],
            egui::Stroke::new(4.5 * s, yoke),
        );
        let housing = egui::Rect::from_center_size(
            egui::pos2(c.x + side * 76.0 * s, c.y + 54.0 * s),
            egui::vec2(24.0 * s, 82.0 * s),
        );
        painter.rect(
            housing,
            12.0 * s,
            shell,
            egui::Stroke::new(1.5 * s, shell_stroke),
            egui::StrokeKind::Inside,
        );
        let plate_rect = egui::Rect::from_center_size(
            egui::pos2(c.x + side * 86.0 * s, c.y + 54.0 * s),
            egui::vec2(5.0 * s, 46.0 * s),
        );
        painter.rect_filled(plate_rect, 2.5 * s, plate);
        let earpad = egui::Rect::from_center_size(
            egui::pos2(c.x + side * 60.0 * s, c.y + 54.0 * s),
            egui::vec2(22.0 * s, 76.0 * s),
        );
        painter.rect(
            earpad,
            11.0 * s,
            pad,
            egui::Stroke::new(1.0 * s, pad_stroke),
            egui::StrokeKind::Inside,
        );
    }

    let boom_start = egui::pos2(c.x - 74.0 * s, c.y + 90.0 * s);
    let boom_ctrl = egui::pos2(c.x - 64.0 * s, c.y + 118.0 * s);
    let boom_end = egui::pos2(c.x - 42.0 * s, c.y + 112.0 * s);
    let mut boom = Vec::with_capacity(17);
    for i in 0..=16 {
        let t = i as f32 / 16.0;
        let inv = 1.0 - t;
        boom.push(egui::pos2(
            inv * inv * boom_start.x + 2.0 * inv * t * boom_ctrl.x + t * t * boom_end.x,
            inv * inv * boom_start.y + 2.0 * inv * t * boom_ctrl.y + t * t * boom_end.y,
        ));
    }
    painter.add(egui::Shape::line(
        boom,
        egui::Stroke::new(2.5 * s, Color32::from_rgb(45, 51, 64)),
    ));
    let led = if !online {
        Color32::from_rgb(85, 92, 105)
    } else if muted {
        ACCENT
    } else {
        GOOD
    };
    painter.circle_filled(boom_end, 3.0 * s, led);
}

fn draw_dac(painter: &egui::Painter, rect: egui::Rect) {
    let w = (rect.width() * 0.66).clamp(210.0, 320.0);
    let h = w * 0.40;
    let body = egui::Rect::from_center_size(rect.center(), egui::vec2(w, h));
    let radius = (w * 0.06).max(8.0);
    painter.rect(
        body,
        radius,
        Color32::from_rgb(20, 24, 30),
        egui::Stroke::new(2.0, Color32::from_rgb(75, 82, 96)),
        egui::StrokeKind::Inside,
    );
    let oled = egui::Rect::from_min_size(
        egui::pos2(body.left() + w * 0.15, body.center().y - h * 0.26),
        egui::vec2(w * 0.40, h * 0.52),
    );
    painter.rect(
        oled,
        4.0,
        BG_RECESSED,
        egui::Stroke::new(1.0, Color32::from_rgb(45, 51, 64)),
        egui::StrokeKind::Inside,
    );
    painter.text(
        oled.center(),
        egui::Align2::CENTER_CENTER,
        "COLDSTEEL",
        egui::FontId::monospace((w * 0.045).clamp(11.0, 14.0)),
        Color32::from_rgb(180, 220, 190),
    );
    let dial = egui::pos2(body.right() - w * 0.17, body.center().y);
    let dial_r = w * 0.10;
    painter.circle(
        dial,
        dial_r,
        Color32::from_rgb(168, 172, 178),
        egui::Stroke::new(1.5, Color32::from_rgb(75, 82, 96)),
    );
    painter.circle_filled(dial, dial_r * 0.62, Color32::from_rgb(32, 36, 44));
    painter.line_segment(
        [dial, egui::pos2(dial.x, dial.y - dial_r * 0.8)],
        egui::Stroke::new(2.0, ACCENT),
    );
    painter.circle_filled(
        egui::pos2(body.left() + w * 0.08, body.bottom() - h * 0.18),
        (w * 0.015).max(3.0),
        ACCENT,
    );
}

fn auto_off_label(index: u8) -> &'static str {
    match index {
        0 => "Never",
        1 => "1 Minute",
        2 => "5 Minutes",
        3 => "10 Minutes",
        4 => "15 Minutes",
        5 => "30 Minutes",
        _ => "60 Minutes",
    }
}

fn volume_fader(
    ui: &mut egui::Ui,
    value: &mut i32,
    height: f32,
    color: Color32,
    muted: bool,
    reset: i32,
    level: f32,
) -> egui::Response {
    let enabled = ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::hover()
    };
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(56.0, height.max(60.0)), sense);
    let track = egui::Rect::from_center_size(
        egui::pos2(rect.center().x - 8.0, rect.center().y),
        egui::vec2(6.0, (rect.height() - 24.0).max(1.0)),
    );
    if enabled && response.double_clicked() {
        if *value != reset {
            *value = reset;
            response.mark_changed();
        }
    } else if enabled && (response.dragged() || response.clicked()) {
        if let Some(pos) = response.interact_pointer_pos() {
            let t = (1.0 - ((pos.y - track.top()) / track.height()).clamp(0.0, 1.0)).clamp(0.0, 1.0);
            let next = (t * 100.0).round() as i32;
            if next != *value {
                *value = next;
                response.mark_changed();
            }
        }
    }
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let dragging = enabled && response.dragged();
        let painter = ui.painter();
        painter.rect_filled(track, 3.0, BG_RECESSED);
        painter.rect_stroke(
            track,
            3.0,
            egui::Stroke::new(1.0, BORDER_CONTROL),
            egui::StrokeKind::Inside,
        );
        let fraction = (*value as f32 / 100.0).clamp(0.0, 1.0);
        let fill_h = track.height() * fraction;
        if fill_h > 0.5 {
            let fill = egui::Rect::from_min_max(
                egui::pos2(track.left(), track.bottom() - fill_h),
                track.right_bottom(),
            );
            let alpha = if muted || !enabled { 0.30 } else { 1.0 };
            painter.rect_filled(fill, 3.0, color.gamma_multiply(alpha));
        }
        let handle_y = (track.bottom() - fill_h).clamp(track.top(), track.bottom());
        let handle = egui::Rect::from_center_size(
            egui::pos2(track.center().x, handle_y),
            egui::vec2(16.0, 24.0),
        );
        let handle_fill = if !enabled {
            Color32::from_rgb(238, 241, 246).gamma_multiply(0.45)
        } else if hovered || dragging {
            Color32::WHITE
        } else {
            Color32::from_rgb(242, 244, 248)
        };
        painter.rect_filled(handle, 4.0, handle_fill);
        if hovered || dragging {
            painter.rect_stroke(
                handle,
                4.0,
                egui::Stroke::new(1.5, if muted { TEXT_MUTED } else { color }),
                egui::StrokeKind::Outside,
            );
        }
        painter.line_segment(
            [
                egui::pos2(handle.center().x - 3.0, handle.center().y),
                egui::pos2(handle.center().x + 3.0, handle.center().y),
            ],
            egui::Stroke::new(1.5, Color32::from_rgb(90, 99, 115)),
        );
        let meter = egui::Rect::from_min_size(
            egui::pos2(rect.center().x + 6.0, track.top()),
            egui::vec2(6.0, track.height()),
        );
        painter.rect_filled(meter, 2.0, BG_RECESSED);
        painter.rect_stroke(
            meter,
            2.0,
            egui::Stroke::new(1.0, BORDER_SUBTLE),
            egui::StrokeKind::Inside,
        );
        let lvl = if enabled { level.clamp(0.0, 1.0) } else { 0.0 };
        if lvl > 0.004 {
            let meter_h = (meter.height() - 2.0) * lvl;
            let fill_rect = egui::Rect::from_min_max(
                egui::pos2(meter.left() + 1.0, meter.bottom() - 1.0 - meter_h),
                egui::pos2(meter.right() - 1.0, meter.bottom() - 1.0),
            );
            let meter_color = if lvl > 0.88 {
                BAD
            } else if lvl > 0.72 {
                WARN
            } else {
                GOOD
            };
            painter.rect_filled(fill_rect, 1.5, meter_color);
        }
        if response.has_focus() {
            painter.rect_stroke(
                rect.shrink(2.0),
                6.0,
                egui::Stroke::new(1.0, ACCENT),
                egui::StrokeKind::Inside,
            );
        }
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn chatmix_slider(ui: &mut egui::Ui, balance: &mut i32, width: f32) -> egui::Response {
    let enabled = ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::hover()
    };
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(width.max(80.0), 24.0), sense);
    let track = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2((rect.width() - 20.0).max(30.0), 6.0),
    );
    if enabled && response.double_clicked() {
        if *balance != 0 {
            *balance = 0;
            response.mark_changed();
        }
    } else if enabled && (response.dragged() || response.clicked()) {
        if let Some(pos) = response.interact_pointer_pos() {
            let t = ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0);
            let next = ((t * 200.0) - 100.0).round() as i32;
            if next != *balance {
                *balance = next;
                response.mark_changed();
            }
        }
    }
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let dragging = enabled && response.dragged();
        let painter = ui.painter();
        painter.rect_filled(track, 3.0, BG_RECESSED);
        painter.rect_stroke(
            track,
            3.0,
            egui::Stroke::new(1.0, BORDER_CONTROL),
            egui::StrokeKind::Inside,
        );
        let mid_x = track.center().x;
        let t = ((*balance as f32) + 100.0) / 200.0;
        let handle_x = track.left() + t * track.width();
        if handle_x > mid_x + 0.5 {
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(mid_x, track.top()),
                    egui::pos2(handle_x, track.bottom()),
                ),
                3.0,
                CH_CHAT.gamma_multiply(0.75),
            );
        } else if handle_x < mid_x - 0.5 {
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(handle_x, track.top()),
                    egui::pos2(mid_x, track.bottom()),
                ),
                3.0,
                CH_GAME.gamma_multiply(0.75),
            );
        }
        painter.line_segment(
            [
                egui::pos2(mid_x, rect.center().y - 7.0),
                egui::pos2(mid_x, rect.center().y + 7.0),
            ],
            egui::Stroke::new(1.0, TEXT_MUTED),
        );
        let handle =
            egui::Rect::from_center_size(egui::pos2(handle_x, rect.center().y), egui::vec2(14.0, 20.0));
        let handle_fill = if !enabled {
            Color32::from_rgb(238, 241, 246).gamma_multiply(0.45)
        } else if hovered || dragging {
            Color32::WHITE
        } else {
            Color32::from_rgb(242, 244, 248)
        };
        painter.rect_filled(handle, 3.0, handle_fill);
        if hovered || dragging {
            painter.rect_stroke(
                handle,
                3.0,
                egui::Stroke::new(1.5, ACCENT),
                egui::StrokeKind::Outside,
            );
        }
        if response.has_focus() {
            painter.rect_stroke(
                rect.shrink(1.0),
                6.0,
                egui::Stroke::new(1.0, ACCENT),
                egui::StrokeKind::Inside,
            );
        }
    }
    response
}

fn channel_title(channel: &str) -> &'static str {
    match channel {
        "game" => "GAME",
        "chat" => "CHAT",
        "media" => "MEDIA",
        "aux" => "AUX",
        "mic" => "MIC",
        _ => "CHANNEL",
    }
}

fn channel_color(channel: &str) -> Color32 {
    match channel {
        "game" => CH_GAME,
        "chat" => CH_CHAT,
        "media" => CH_MEDIA,
        "aux" => CH_AUX,
        "mic" => CH_MIC,
        _ => CH_MASTER,
    }
}

fn short_device(name: &str) -> String {
    if name == "auto" {
        return "Auto".into();
    }
    if name.contains("Arctis_Nova_Pro") || name.contains("SteelSeries_Arctis") {
        return "Arctis Nova Pro".into();
    }
    if name.contains("pci-") && name.contains("analog-stereo") {
        return "Built-in audio".into();
    }
    let trimmed = name
        .trim_start_matches("alsa_output.")
        .trim_start_matches("alsa_input.")
        .replace('_', " ");
    if trimmed.chars().count() > 22 {
        format!("{}...", trimmed.chars().take(21).collect::<String>())
    } else {
        trimmed
    }
}

fn eq_preset_label(preset: u8) -> String {
    if let Some(label) = EQ_PRESET_LABELS.get(preset as usize) {
        (*label).into()
    } else {
        format!("Preset {preset}")
    }
}

fn slider_released(response: &egui::Response) -> bool {
    response.drag_stopped() || (response.changed() && !response.dragged())
}

fn eq_fader(ui: &mut egui::Ui, value: &mut f32, height: f32, color: Color32) -> egui::Response {
    let enabled = ui.is_enabled();
    let sense = if enabled {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::hover()
    };
    let (rect, mut response) = ui.allocate_exact_size(egui::vec2(32.0, height.max(60.0)), sense);
    let track = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2(5.0, (rect.height() - 20.0).max(1.0)),
    );
    if enabled && response.double_clicked() {
        if *value != 0.0 {
            *value = 0.0;
            response.mark_changed();
        }
    } else if enabled && (response.dragged() || response.clicked()) {
        if let Some(pos) = response.interact_pointer_pos() {
            let t = (1.0 - ((pos.y - track.top()) / track.height()).clamp(0.0, 1.0)).clamp(0.0, 1.0);
            let next = (((t * 20.0) - 10.0) * 2.0).round() / 2.0;
            if (next - *value).abs() > f32::EPSILON {
                *value = next.clamp(-10.0, 10.0);
                response.mark_changed();
            }
        }
    }
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let dragging = enabled && response.dragged();
        let painter = ui.painter();
        painter.rect_filled(track, 2.5, BG_RECESSED);
        painter.rect_stroke(
            track,
            2.5,
            egui::Stroke::new(1.0, BORDER_CONTROL),
            egui::StrokeKind::Inside,
        );
        let mid_y = track.center().y;
        painter.line_segment(
            [
                egui::pos2(rect.center().x - 7.0, mid_y),
                egui::pos2(rect.center().x + 7.0, mid_y),
            ],
            egui::Stroke::new(1.0, Color32::from_rgb(74, 83, 99)),
        );
        let t = ((*value + 10.0) / 20.0).clamp(0.0, 1.0);
        let handle_y = (track.bottom() - t * track.height()).clamp(track.top(), track.bottom());
        if (*value).abs() > 0.01 {
            let fill = if *value > 0.0 {
                egui::Rect::from_min_max(
                    egui::pos2(track.left(), handle_y),
                    egui::pos2(track.right(), mid_y),
                )
            } else {
                egui::Rect::from_min_max(
                    egui::pos2(track.left(), mid_y),
                    egui::pos2(track.right(), handle_y),
                )
            };
            let alpha = if enabled { 1.0 } else { 0.35 };
            painter.rect_filled(fill, 2.5, color.gamma_multiply(alpha));
        }
        let handle_size = if hovered || dragging {
            egui::vec2(18.0, 14.0)
        } else {
            egui::vec2(16.0, 12.0)
        };
        let handle = egui::Rect::from_center_size(egui::pos2(rect.center().x, handle_y), handle_size);
        let handle_fill = if !enabled {
            Color32::from_rgb(238, 241, 246).gamma_multiply(0.45)
        } else if hovered || dragging {
            Color32::WHITE
        } else {
            Color32::from_rgb(238, 241, 246)
        };
        painter.rect_filled(handle, 3.0, handle_fill);
        if hovered || dragging {
            painter.rect_stroke(
                handle,
                3.0,
                egui::Stroke::new(1.0, color),
                egui::StrokeKind::Outside,
            );
        }
        if response.has_focus() {
            painter.rect_stroke(
                rect.shrink(2.0),
                6.0,
                egui::Stroke::new(1.0, ACCENT),
                egui::StrokeKind::Inside,
            );
        }
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

fn fx_db_at(fx: &ChannelFx, freq: f32) -> f32 {
    let mut db = fx.bass * shelf_weight(freq, 100.0, true)
        + fx.voice * peak_weight(freq, 1500.0)
        + fx.treble * shelf_weight(freq, 8000.0, false);
    for filter in fx.filters.iter().filter(|f| f.enabled) {
        db += match filter.kind {
            FilterType::LowShelf => filter.gain * shelf_weight(freq, filter.freq, true),
            FilterType::HighShelf => filter.gain * shelf_weight(freq, filter.freq, false),
            _ => filter.gain * peak_weight(freq, filter.freq),
        };
    }
    db
}

fn eq_node_pos(
    fx: &ChannelFx,
    filter: &EqFilter,
    plot: egui::Rect,
    mid_y: f32,
    amp: f32,
) -> egui::Pos2 {
    let t = ((filter.freq / 20.0).ln() / 1000.0_f32.ln()).clamp(0.0, 1.0);
    let db = fx_db_at(fx, filter.freq).clamp(-12.0, 12.0);
    let x = (plot.left() + t * plot.width()).clamp(plot.left(), plot.right());
    let y = (mid_y - (db / 12.0) * amp).clamp(plot.top(), plot.bottom());
    egui::pos2(x, y)
}

fn draw_eq_curve_edit(
    ui: &mut egui::Ui,
    fx: &mut ChannelFx,
    color: Color32,
    selected: &mut usize,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 260.0),
        egui::Sense::click_and_drag(),
    );
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let plot = egui::Rect::from_min_max(
        rect.min + egui::vec2(34.0, 12.0),
        rect.max - egui::vec2(12.0, 22.0),
    );
    if plot.width() <= 10.0 || plot.height() <= 10.0 {
        return false;
    }
    let mid_y = plot.center().y;
    let amp = plot.height() * 0.5;
    let freq_to_t = |freq: f32| ((freq / 20.0).ln() / 1000.0_f32.ln()).clamp(0.0, 1.0);
    let t_to_freq = |t: f32| 20.0 * 1000.0_f32.powf(t.clamp(0.0, 1.0));
    let nearest_node = |fx: &ChannelFx, pos: egui::Pos2| -> Option<usize> {
        fx.filters
            .iter()
            .enumerate()
            .filter(|(_, f)| f.enabled)
            .map(|(i, f)| {
                (
                    i,
                    eq_node_pos(fx, f, plot, mid_y, amp).distance(pos),
                )
            })
            .filter(|(_, d)| *d <= 16.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    };
    let drag_id = ui.scope_id().with("eq-drag-index");
    let stored_drag: usize = ui
        .ctx()
        .data(|d| d.get_temp::<usize>(drag_id).unwrap_or(usize::MAX));
    let mut active_drag = (stored_drag < fx.filters.len()).then_some(stored_drag);
    let mut committed = false;
    if response.drag_started() {
        let press_pos = ui
            .input(|i| i.pointer.press_origin())
            .or_else(|| response.interact_pointer_pos());
        active_drag = press_pos.and_then(|p| nearest_node(fx, p));
        ui.ctx()
            .data_mut(|d| d.insert_temp(drag_id, active_drag.unwrap_or(usize::MAX)));
    }
    if response.dragged() {
        if let (Some(idx), Some(pos)) = (active_drag, response.interact_pointer_pos()) {
            let pointer_dy = ui.input(|i| i.pointer.delta().y);
            if let Some(filter) = fx.filters.get_mut(idx) {
                let t = ((pos.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
                filter.freq = t_to_freq(t);
                filter.gain = (filter.gain - pointer_dy / amp * 12.0).clamp(-12.0, 12.0);
                filter.enabled = true;
                *selected = idx;
            }
        }
    }
    if response.drag_stopped() {
        committed |= active_drag.is_some();
        ui.ctx().data_mut(|d| d.insert_temp(drag_id, usize::MAX));
    }
    if response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            if let Some(idx) = nearest_node(fx, pos) {
                *selected = idx;
            } else {
                let t = ((pos.x - plot.left()) / plot.width()).clamp(0.0, 1.0);
                let freq = t_to_freq(t);
                let click_db = (((mid_y - pos.y) / amp) * 12.0).clamp(-12.0, 12.0);
                let existing_db = fx_db_at(fx, freq);
                let idx = if let Some(i) = fx.filters.iter().position(|f| !f.enabled) {
                    i
                } else {
                    let nearest = |flat_only: bool| {
                        fx.filters
                            .iter()
                            .enumerate()
                            .filter(|(_, f)| f.enabled && (!flat_only || f.gain.abs() <= 0.05))
                            .min_by(|(_, a), (_, b)| {
                                eq_node_pos(fx, a, plot, mid_y, amp)
                                    .distance(pos)
                                    .total_cmp(
                                        &eq_node_pos(fx, b, plot, mid_y, amp).distance(pos),
                                    )
                            })
                            .map(|(i, _)| i)
                    };
                    nearest(true).or_else(|| nearest(false)).unwrap_or(0)
                };
                let filter = &mut fx.filters[idx];
                filter.enabled = true;
                filter.kind = FilterType::Peaking;
                filter.freq = freq;
                filter.gain = (click_db - existing_db).clamp(-12.0, 12.0);
                filter.q = 1.0;
                *selected = idx;
                committed = true;
            }
        }
    }
    let hovered_idx = if response.dragged() {
        None
    } else {
        response.hover_pos().and_then(|p| nearest_node(fx, p))
    };
    if response.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if response.hovered() {
        if let Some(pos) = response.hover_pos() {
            if plot.expand(10.0).contains(pos) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
    }
    let painter = ui.painter().clone();
    painter.rect(
        rect,
        8.0,
        BG_RECESSED,
        egui::Stroke::new(1.0, BORDER_SUBTLE),
        egui::StrokeKind::Inside,
    );
    for db in [12.0_f32, 6.0, 0.0, -6.0, -12.0] {
        let y = mid_y - (db / 12.0) * amp;
        let line_color = if db == 0.0 { BORDER_CONTROL } else { BORDER_SUBTLE };
        painter.line_segment(
            [egui::pos2(plot.left(), y), egui::pos2(plot.right(), y)],
            egui::Stroke::new(1.0, line_color),
        );
        let label = if db == 0.0 {
            "0".to_string()
        } else {
            format!("{db:+.0}")
        };
        painter.text(
            egui::pos2(rect.left() + 4.0, y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(11.0),
            TEXT_MUTED,
        );
    }
    let mark_freqs = [
        32.0_f32, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
    ];
    for (i, freq) in mark_freqs.iter().enumerate() {
        let x = plot.left() + freq_to_t(*freq) * plot.width();
        painter.line_segment(
            [egui::pos2(x, plot.top()), egui::pos2(x, plot.bottom())],
            egui::Stroke::new(1.0, BORDER_SUBTLE),
        );
        painter.text(
            egui::pos2(x, rect.bottom() - 3.0),
            egui::Align2::CENTER_BOTTOM,
            EQ_FREQS[i],
            egui::FontId::proportional(11.0),
            TEXT_MUTED,
        );
    }
    let samples = 72usize;
    let mut points = Vec::with_capacity(samples);
    for i in 0..samples {
        let t = i as f32 / (samples - 1) as f32;
        let freq = 20.0 * 1000.0_f32.powf(t);
        let db = fx_db_at(fx, freq).clamp(-12.0, 12.0);
        let x = plot.left() + t * plot.width();
        let y = mid_y - (db / 12.0) * amp;
        points.push(egui::pos2(x, y));
    }
    let fill_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 40);
    let mut mesh = egui::Mesh::default();
    for p in &points {
        mesh.colored_vertex(*p, fill_color);
        mesh.colored_vertex(egui::pos2(p.x, mid_y), fill_color);
    }
    for i in 0..samples - 1 {
        let a = (i * 2) as u32;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(c, b, d);
    }
    painter.add(mesh);
    painter.add(egui::Shape::line(points, egui::Stroke::new(2.0, color)));
    for (i, filter) in fx.filters.iter().enumerate() {
        if !filter.enabled {
            continue;
        }
        let center = eq_node_pos(fx, filter, plot, mid_y, amp);
        let is_selected = i == *selected;
        let is_hovered = active_drag == Some(i) || hovered_idx == Some(i);
        let radius = if is_selected {
            6.5
        } else if is_hovered {
            5.5
        } else {
            4.5
        };
        if is_selected {
            painter.circle_filled(
                center,
                radius + 4.0,
                Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 60),
            );
            painter.circle_filled(center, radius, ACCENT);
            painter.circle_stroke(center, radius, egui::Stroke::new(1.5, ACCENT_INK));
        } else {
            painter.circle_filled(center, radius, color);
            painter.circle_stroke(center, radius, egui::Stroke::new(1.0, BG_RECESSED));
        }
        painter.text(
            center + egui::vec2(0.0, 9.0),
            egui::Align2::CENTER_TOP,
            format!("{}", i + 1),
            egui::FontId::proportional(10.0),
            if is_selected { ACCENT } else { TEXT_MUTED },
        );
        if is_selected || is_hovered {
            let text = format!(
                "{} · {:.0} Hz · {:+.1} dB",
                i + 1,
                filter.freq,
                filter.gain
            );
            let galley = painter.layout_no_wrap(
                text,
                egui::FontId::proportional(10.0),
                if is_selected { ACCENT } else { TEXT_PRIMARY },
            );
            let size = galley.size();
            let x = (center.x - size.x * 0.5)
                .clamp(plot.left() + 2.0, (plot.right() - size.x - 2.0).max(plot.left() + 2.0));
            let y = (center.y - size.y - 12.0)
                .clamp(plot.top() + 2.0, (plot.bottom() - size.y - 2.0).max(plot.top() + 2.0));
            painter.galley(egui::pos2(x, y), galley, TEXT_PRIMARY);
        }
    }
    committed
}

fn peak_weight(freq: f32, center: f32) -> f32 {
    let ratio = (freq / center).ln().abs();
    (-ratio * ratio * 2.2).exp()
}

fn shelf_weight(freq: f32, center: f32, low: bool) -> f32 {
    let x = (freq / center).log2();
    if low {
        1.0 / (1.0 + (x * 1.4).exp())
    } else {
        1.0 / (1.0 + (-x * 1.4).exp())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MixerState;

    #[test]
    fn hardware_eq_flat_detection() {
        let flat = [0.0; 10];
        assert!(!hw_eq_non_flat(0, &flat));
        assert!(hw_eq_non_flat(1, &flat));
        assert!(!hw_eq_non_flat(4, &flat));
        let mut custom = flat;
        custom[3] = 2.0;
        assert!(hw_eq_non_flat(4, &custom));
    }

    #[test]
    fn software_eq_detection_covers_macros_and_filters() {
        let flat = ChannelFx::flat();
        assert!(!fx_has_software_eq(&flat));

        let mut bass = ChannelFx::flat();
        bass.bass = 1.5;
        assert!(fx_has_software_eq(&bass));

        let mut filter = ChannelFx::flat();
        filter.filters[2].gain = 2.0;
        assert!(fx_has_software_eq(&filter));

        let mut disabled = ChannelFx::flat();
        disabled.filters[2].enabled = false;
        disabled.filters[2].gain = 2.0;
        assert!(!fx_has_software_eq(&disabled));

        let mut sonar = sonar::SonarFx::default();
        assert!(!any_software_eq_active(&sonar));
        sonar.chat.treble = -1.0;
        assert!(any_software_eq_active(&sonar));
    }

    #[test]
    fn spatial_default_detection() {
        assert!(spatial_azimuths_default(&sonar::default_spatial_azimuth()));
        let mut custom = sonar::default_spatial_azimuth();
        custom[0] = 45.0;
        assert!(!spatial_azimuths_default(&custom));
    }

    #[test]
    fn profile_active_logic_prefers_watcher_then_selection() {
        assert_eq!(active_profile_slug(Some("cs2"), "default"), Some("cs2"));
        assert_eq!(active_profile_slug(None, "other"), Some("other"));
        assert_eq!(active_profile_slug(None, "default"), None);
    }

    #[test]
    fn clip_labels_format_size_and_age() {
        assert_eq!(clip_size_label(512), "512 B");
        assert_eq!(clip_size_label(2048), "2 KB");
        assert_eq!(clip_size_label(5 * 1024 * 1024), "5.0 MB");
        let now = 1_700_000_000;
        assert_eq!(clip_age_label(now, now - 10), "just now");
        assert_eq!(clip_age_label(now, now - 300), "5m ago");
        assert_eq!(clip_age_label(now, now - 7200), "2h ago");
        assert_eq!(clip_age_label(now, now - 2 * 86400), "2d ago");
        assert_eq!(clip_age_label(now, 0), "unknown");
        assert_eq!(clip_age_label(now, now + 5), "unknown");
    }

    #[test]
    fn profile_fx_summary_counts_custom_and_spatial() {
        let mut state = MixerState::default();
        state.sonar.game.preset = "Custom".into();
        state.sonar.game.spatial = true;
        let profile = Profile::from_mixer("Test", &state);
        let summary = profile_fx_summary(&profile);
        assert!(summary.contains("1 custom FX"));
        assert!(summary.contains("Spatial: Game"));

        let flat = Profile::from_mixer("Flat", &MixerState::default());
        assert_eq!(profile_fx_summary(&flat), "FX flat · Spatial off");
    }
}
