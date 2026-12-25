//! Windows notification-area icon and macOS menu-bar item.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use eframe::egui::{self, ViewportCommand};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

const ICON_PNG: &[u8] = include_bytes!("../assets/linux/coldsteel-32.png");

pub fn hide_main_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(ViewportCommand::Visible(false));
}

pub fn hide_main_window_startup(ctx: &egui::Context) {
    hide_main_window(ctx);
}

pub fn show_main_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
}

/// Dropping the handle removes the icon.
pub struct TrayHandle {
    _icon: TrayIcon,
}

impl TrayHandle {
    /// Must run on the main thread, inside the event loop.
    pub fn start(ctx: egui::Context, allow_close: Arc<AtomicBool>) -> Result<TrayHandle, String> {
        let menu = Menu::new();
        menu.append_items(&[
            &MenuItem::with_id("show", "Show ColdSteel", true, None),
            &MenuItem::with_id("hide", "Hide window", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id("quit", "Quit ColdSteel", true, None),
        ])
        .map_err(|e| format!("tray menu: {e}"))?;

        let menu_ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| match event.id.0.as_str() {
            "show" => show_main_window(&menu_ctx),
            "hide" => hide_main_window(&menu_ctx),
            "quit" => {
                allow_close.store(true, Ordering::SeqCst);
                menu_ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            _ => {}
        })));
        TrayIconEvent::set_event_handler(Some(move |event| {
            // macOS opens the menu on left click instead.
            if cfg!(windows)
                && matches!(event, TrayIconEvent::Click { button: MouseButton::Left, .. })
            {
                show_main_window(&ctx);
            }
        }));

        let image = eframe::icon_data::from_png_bytes(ICON_PNG).map_err(|e| format!("tray: {e}"))?;
        let icon = Icon::from_rgba(image.rgba, image.width, image.height)
            .map_err(|e| format!("tray icon: {e}"))?;
        let icon = TrayIconBuilder::new()
            .with_tooltip("ColdSteel")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .build()
            .map_err(|e| format!("tray: {e}"))?;
        Ok(Self { _icon: icon })
    }

    pub fn shutdown(&self) {}

    pub fn refresh(&self) {}
}
