pub mod app;
pub mod config;
pub mod desktop;
pub mod device;
pub mod devices;
mod fsutil;
pub mod gamesense;
pub mod mixer;
pub mod native;
mod notify;
pub mod oled;
pub mod player;
pub mod profiles;
pub mod presets;
pub mod protocol;
pub mod replay;
pub mod sonar;
pub mod stop;
pub mod transport;
pub mod update;
pub mod web;
pub mod web_access;

#[cfg_attr(target_os = "linux", path = "tray_linux.rs")]
#[cfg_attr(not(target_os = "linux"), path = "tray_native.rs")]
pub mod tray;

#[cfg_attr(not(target_os = "linux"), path = "meters_native.rs")]
pub mod meters;

pub mod gui;
