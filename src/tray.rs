//! StatusNotifierItem system tray for Linux desktops.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use eframe::egui::{self, ViewportCommand};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};

use crate::replay;

/// Hide the main window to tray. Uses a KWin script on KDE (Wayland ignores
/// `ViewportCommand::Visible(false)`/`Minimized`), otherwise viewport commands.
pub fn hide_main_window(ctx: &egui::Context) {
    #[cfg(target_os = "linux")]
    if kde::available() {
        kde::hide(ctx, false);
        return;
    }
    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    ctx.send_viewport_cmd(ViewportCommand::Visible(false));
}

/// Initial `--tray` hide: retry while KWin registers the new window.
pub fn hide_main_window_startup(ctx: &egui::Context) {
    #[cfg(target_os = "linux")]
    if kde::available() {
        kde::hide(ctx, true);
        return;
    }
    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    ctx.send_viewport_cmd(ViewportCommand::Visible(false));
}

/// Restore the main window from tray and focus it.
pub fn show_main_window(ctx: &egui::Context) {
    #[cfg(target_os = "linux")]
    if kde::available() {
        kde::show(ctx);
        return;
    }
    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
}

#[cfg(target_os = "linux")]
mod kde {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use eframe::egui::{self, ViewportCommand};

    const HIDE_JS: &str = r#"for (const w of workspace.windowList()) {
    const caption = w.caption || "";
    const desktop = (w.desktopFileName || "").toLowerCase();
    if (caption === "ColdSteel" || desktop.indexOf("coldsteel") >= 0) {
        w.skipTaskbar = true;
        w.minimized = true;
    }
}"#;

    const SHOW_JS: &str = r#"for (const w of workspace.windowList()) {
    const caption = w.caption || "";
    const desktop = (w.desktopFileName || "").toLowerCase();
    if (caption === "ColdSteel" || desktop.indexOf("coldsteel") >= 0) {
        w.skipTaskbar = false;
        w.minimized = false;
        workspace.activeWindow = w;
    }
}"#;

    static GEN: AtomicU64 = AtomicU64::new(0);
    static SCRIPT_ID: AtomicU64 = AtomicU64::new(0);
    static SCRIPT_LOCK: Mutex<()> = Mutex::new(());

    pub fn available() -> bool {
        std::env::var("XDG_CURRENT_DESKTOP")
            .map(|d| d.to_ascii_uppercase().contains("KDE"))
            .unwrap_or(false)
            && qdbus().is_some()
    }

    fn qdbus() -> Option<&'static str> {
        ["qdbus6", "qdbus"].into_iter().find(|bin| {
            std::env::var_os("PATH").is_some_and(|paths| {
                std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file())
            })
        })
    }

    fn run_script(bin: &str, js: &str) -> bool {
        let id = SCRIPT_ID.fetch_add(1, Ordering::SeqCst);
        let plugin = format!("coldsteel-kwin-{}-{id}", std::process::id());
        let path = std::env::temp_dir().join(format!("{plugin}.js"));
        if std::fs::write(&path, js).is_err() {
            return false;
        }
        let load = std::process::Command::new(bin)
            .arg("org.kde.KWin")
            .arg("/Scripting")
            .arg("org.kde.kwin.Scripting.loadScript")
            .arg(&path)
            .arg(&plugin)
            .output();
        let Ok(load) = load else {
            let _ = std::fs::remove_file(&path);
            return false;
        };
        if !load.status.success() {
            let _ = std::fs::remove_file(&path);
            return false;
        }
        let Some(script_id) = String::from_utf8_lossy(&load.stdout)
            .trim()
            .parse::<i32>()
            .ok()
        else {
            let _ = std::fs::remove_file(&path);
            unload(bin, &plugin);
            return false;
        };
        // KWin reads the script file when it runs, so keep it until run finishes.
        let ran = std::process::Command::new(bin)
            .arg("org.kde.KWin")
            .arg(format!("/Scripting/Script{script_id}"))
            .arg("org.kde.kwin.Script.run")
            .output()
            .is_ok_and(|o| o.status.success());
        unload(bin, &plugin);
        let _ = std::fs::remove_file(&path);
        ran
    }

    fn unload(bin: &str, plugin: &str) {
        let _ = std::process::Command::new(bin)
            .arg("org.kde.KWin")
            .arg("/Scripting")
            .arg("org.kde.kwin.Scripting.unloadScript")
            .arg(plugin)
            .output();
    }

    pub fn hide(ctx: &egui::Context, startup: bool) {
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let ctx = ctx.clone();
        // Retry because the window may not be registered yet on --tray startup.
        std::thread::spawn(move || {
            let Some(bin) = qdbus() else {
                fallback_hide(&ctx);
                return;
            };
            let mut ok = false;
            let attempts = if startup { 8 } else { 1 };
            for attempt in 0..attempts {
                {
                    let _guard = SCRIPT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    // A later show cancels pending hide retries.
                    if GEN.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    if run_script(bin, HIDE_JS) {
                        ok = true;
                        if !startup {
                            break;
                        }
                    }
                }
                if attempt + 1 < attempts {
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            if !ok {
                fallback_hide(&ctx);
            }
        });
    }

    pub fn show(ctx: &egui::Context) {
        GEN.fetch_add(1, Ordering::SeqCst);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let ok = match qdbus() {
                Some(bin) => {
                    let _guard = SCRIPT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    run_script(bin, SHOW_JS)
                }
                None => false,
            };
            if ok {
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            } else {
                fallback_show(&ctx);
            }
        });
    }

    fn fallback_hide(ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }

    fn fallback_show(ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }
}

pub struct TrayHandle {
    handle: Handle<ColdSteelTray>,
}

impl TrayHandle {
    pub fn start(ctx: egui::Context, allow_close: Arc<AtomicBool>) -> Result<TrayHandle, String> {
        let handle = ColdSteelTray { ctx, allow_close }
            .spawn()
            .map_err(|e| format!("tray: {e}"))?;
        Ok(Self { handle })
    }

    pub fn shutdown(&self) {
        self.handle.shutdown().wait();
    }

    pub fn refresh(&self) {
        let _ = self.handle.update(|_| ());
    }
}

struct ColdSteelTray {
    ctx: egui::Context,
    allow_close: Arc<AtomicBool>,
}

impl ColdSteelTray {
    fn show_window(&self) {
        show_main_window(&self.ctx);
    }
}

impl ksni::Tray for ColdSteelTray {
    fn id(&self) -> String {
        "coldsteel".into()
    }

    fn title(&self) -> String {
        "ColdSteel".into()
    }

    fn icon_name(&self) -> String {
        "coldsteel".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "ColdSteel".into(),
            description: "SteelSeries Arctis control".into(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.show_window();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let running = replay::status().running;
        vec![
            StandardItem {
                label: "Show ColdSteel".into(),
                activate: Box::new(|t: &mut Self| t.show_window()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Hide to tray".into(),
                activate: Box::new(|t: &mut Self| hide_main_window(&t.ctx)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            CheckmarkItem {
                label: "Instant replay".into(),
                checked: running,
                activate: Box::new(|_: &mut Self| {
                    let _ = replay::set_enabled(!replay::status().running);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Save clip".into(),
                activate: Box::new(|_: &mut Self| {
                    let _ = replay::save();
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit ColdSteel".into(),
                activate: Box::new(|t: &mut Self| {
                    t.allow_close.store(true, Ordering::SeqCst);
                    t.ctx.send_viewport_cmd(ViewportCommand::Close);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}
