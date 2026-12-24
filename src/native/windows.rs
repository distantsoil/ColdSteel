//! Windows audio (WASAPI) and process discovery.

use std::collections::HashMap;

use crate::mixer::StreamInfo;

const TODO: &str = "native audio is not implemented yet";

/// Output device names. Unique; duplicates get a " (2)" suffix.
pub fn list_sinks() -> Result<Vec<String>, String> {
    Err(TODO.into())
}

pub fn get_default_sink() -> Option<String> {
    None
}

pub fn set_default_sink(_name: &str) -> Result<(), String> {
    Err(TODO.into())
}

pub fn set_sink_volume(_sink: &str, _percent: u8) -> Result<(), String> {
    Err(TODO.into())
}

pub fn get_sink_volume(_sink: &str) -> Option<u8> {
    None
}

/// Microphone and line-in device names, unique like [`list_sinks`].
pub fn list_sources() -> Result<Vec<String>, String> {
    Err(TODO.into())
}

pub fn get_default_source() -> Option<String> {
    None
}

pub fn set_default_source(_name: &str) -> Result<(), String> {
    Err(TODO.into())
}

pub fn set_source_volume(_source: &str, _percent: u8) -> Result<(), String> {
    Err(TODO.into())
}

pub fn get_source_volume(_source: &str) -> Option<u8> {
    None
}

/// Apps with an audio session, one entry per `app_key`. `channel` is left
/// `None`; `mixer::check_state` fills it from the saved routes.
pub fn list_playback_streams() -> Result<Vec<StreamInfo>, String> {
    Err(TODO.into())
}

/// Lowercase executable names of apps with a visible window, for setup rules.
pub fn running_app_names() -> Result<Vec<String>, String> {
    Err(TODO.into())
}

/// Lowercase executable names of all running processes.
pub fn running_process_names() -> Result<Vec<String>, String> {
    Err(TODO.into())
}

/// Current 0..1 peak per `app_key`; empty when unavailable.
pub fn app_peaks() -> HashMap<String, f32> {
    HashMap::new()
}

/// Current 0..1 peak of the default microphone.
pub fn mic_peak() -> f32 {
    0.0
}

/// Per-app volume control. Dropping it restores every app it touched.
pub struct AppMixer {}

impl AppMixer {
    /// `target` is an output name from [`list_sinks`].
    pub fn start(_target: &str) -> Result<Self, String> {
        Err(TODO.into())
    }

    /// Set each app's fader (0..=100, keyed by `app_key`). Called every 500 ms
    /// and on each fader move, so it must be cheap and idempotent. Apps that
    /// left the map get their original volume back.
    pub fn apply(&mut self, _faders: &HashMap<String, u8>) -> Result<(), String> {
        Ok(())
    }
}

/// Set `flag` on Ctrl+C, console close, logoff or shutdown.
pub fn on_console_close(_flag: &'static std::sync::atomic::AtomicBool) {}
