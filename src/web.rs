//! Web control panel (in the app or through `coldsteel serve`) and its JSON API.
//!
//! This computer needs no login. Other devices are served only when the app
//! allows them, only from private addresses, and only once paired.

use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Map, Value};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::app::{App, AppError, MixerSnapshot};
use crate::config::CHANNELS;
use crate::mixer;
use crate::profiles;
use crate::protocol::{AUTO_OFF_LABELS, NOISE_MODES};
use crate::web_access::Access;

const INDEX_HTML: &str = include_str!("webui/index.html");
const PAIR_HTML: &str = include_str!("webui/pair.html");
const ICON_PNG: &[u8] = include_bytes!("../assets/linux/coldsteel-128.png");
const ICON_ICO: &[u8] = include_bytes!("../assets/windows/coldsteel.ico");
const FADERS: [&str; 6] = ["master", "game", "chat", "media", "aux", "mic"];
/// Unmute level when a fader has been at 0 since before the panel started.
const UNKNOWN_LEVEL: i32 = 50;
const MAX_BODY: usize = 1_000_000;
/// tiny_http allocates whatever is left of a body to skip it, so a request that
/// claims more than this is abandoned instead of answered.
const ABSURD_BODY: usize = 16 * MAX_BODY;
const COOKIE: &str = "coldsteel_device";
/// The longest browsers keep a cookie; opening the panel renews it.
const COOKIE_SECONDS: u32 = 400 * 24 * 60 * 60;

pub struct WebApp {
    app: Mutex<App>,
    /// Last level above 0 of each fader, for unmuting from any device.
    levels: Mutex<HashMap<&'static str, i32>>,
}

impl WebApp {
    pub fn new() -> Self {
        Self {
            app: Mutex::new(App::new()),
            levels: Mutex::default(),
        }
    }

    /// Inject state and profile locations; used by tests to avoid global env vars.
    pub fn with_paths(state_path: PathBuf, profiles_dir: PathBuf) -> Self {
        Self {
            app: Mutex::new(App::with_paths(state_path, profiles_dir)),
            levels: Mutex::default(),
        }
    }

    fn lock_app(&self) -> std::sync::MutexGuard<'_, App> {
        self.app.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn remember_levels(&self, mixer: &MixerSnapshot) {
        let mut levels = self.levels.lock().unwrap_or_else(|e| e.into_inner());
        for name in FADERS {
            if let Some(level) = fader_level(mixer, name).filter(|level| *level > 0) {
                levels.insert(name, level);
            }
        }
    }

    /// Set a mixer channel, the output ("master") or the microphone ("mic").
    fn set_fader(&self, name: &str, percent: i32) -> Result<(), WebError> {
        let app = self.lock_app();
        if name != "master" && name != "mic" {
            app.set_channel_volume(name, percent)?;
            return Ok(());
        }
        // Look up only the device needed: this runs many times during a drag.
        if name == "master" {
            let sink = app
                .output_sink()
                .ok_or_else(|| WebError::BadRequest("no audio output was found".into()))?;
            app.set_sink_volume(&sink, percent as u8)?;
        } else {
            let source = mixer::mixer_mic_source()
                .ok_or_else(|| WebError::BadRequest("no microphone was found".into()))?;
            app.set_source_volume(&source, percent as u8)?;
        }
        Ok(())
    }

    /// Muting sets a fader to 0, as in the app; unmuting restores its last level.
    fn set_mute(&self, name: &str, mute: bool) -> Result<(), WebError> {
        let mixer = self.lock_app().mixer_snapshot();
        self.remember_levels(&mixer);
        if mute {
            return self.set_fader(name, 0);
        }
        if fader_level(&mixer, name).is_some_and(|level| level > 0) {
            return Ok(());
        }
        let level = self.levels.lock().unwrap_or_else(|e| e.into_inner()).get(name).copied();
        self.set_fader(name, level.unwrap_or(UNKNOWN_LEVEL))
    }

    pub fn state(&self) -> Value {
        let snap = self.lock_app().snapshot();
        self.remember_levels(&snap.mixer);
        let device = match snap.device.status {
            Some(status) => json!({
                "connected": true,
                "description": snap.device.description,
                "status": status.to_json(),
                "audio": snap.device.audio,
                "ux": snap.device.ux,
                "error": null,
            }),
            None => json!({
                "connected": false,
                "description": snap.device.description,
                "status": null,
                "audio": null,
                "ux": null,
                "error": snap.device.error,
            }),
        };
        let mut mix = json!({
            "available": snap.mixer.available,
            "error": snap.mixer.error,
            "running": false,
            "state": snap.mixer.state,
            "sinks": snap.mixer.sinks,
            "sinks_running": {},
            "effective_target": null,
            "output_volume": null,
            "mic_volume": null,
            "default_sink": null,
        });
        if let Some(info) = snap.mixer.info {
            mix["running"] = json!(info.running);
            mix["sinks_running"] = json!(info.sinks);
            mix["effective_target"] = json!(info.target);
            mix["output_volume"] = json!(info.target_volume);
            mix["mic_volume"] = json!(info.mic_source.and(info.mic_volume));
            mix["default_sink"] = json!(info.default_sink);
        }
        let profile_list: Vec<Value> = snap
            .profiles
            .into_iter()
            .map(|(slug, profile)| json!({"slug": slug, "profile": profile}))
            .collect();
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "pipewire": cfg!(target_os = "linux"),
            "device": device,
            "mixer": mix,
            "channels": CHANNELS,
            "noise_modes": NOISE_MODES,
            "auto_off_labels": AUTO_OFF_LABELS,
            "profiles": profile_list,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Setting {
    Anc(String),
    Brightness(u8),
    AutoOff(u8),
    Sidetone(u8),
    MicGain(u8),
    EqPreset(u8),
    EqBands(Vec<f64>),
    ChatmixReporting(bool),
    SonarIcon(bool),
    VolumeAttenuation(u8),
}

fn int_field(obj: &Map<String, Value>, key: &str, lo: i64, hi: i64) -> Result<i64, String> {
    let value = obj.get(key).ok_or_else(|| format!("{key} is required"))?;
    let number = if let Some(n) = value.as_i64() {
        n
    } else if let Some(f) = value.as_f64() {
        if f.fract() != 0.0 {
            return Err(format!("{key} must be an integer"));
        }
        f as i64
    } else {
        return Err(format!("{key} must be an integer"));
    };
    if !(lo..=hi).contains(&number) {
        return Err(format!("{key} must be {lo}..{hi}"));
    }
    Ok(number)
}

fn bool_field(obj: &Map<String, Value>, key: &str) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{key} must be true or false"))
}

fn validate_settings(data: &Value) -> Result<Vec<Setting>, String> {
    let obj = data
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or_else(|| "settings object required".to_string())?;
    const ALLOWED: [&str; 10] = [
        "anc",
        "brightness",
        "auto_off",
        "sidetone",
        "mic_gain",
        "eq_preset",
        "eq_bands",
        "chatmix_reporting",
        "sonar_icon",
        "volume_attenuation",
    ];
    for key in obj.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(format!("unknown setting(s): {key}"));
        }
    }

    let mut settings = Vec::new();
    if obj.contains_key("anc") {
        let raw = obj["anc"]
            .as_str()
            .ok_or_else(|| "anc must be off, transparency, or anc".to_string())?;
        let mode = if raw == "on" { "anc" } else { raw };
        if !NOISE_MODES.contains(&mode) {
            return Err("anc must be off, transparency, or anc".into());
        }
        settings.push(Setting::Anc(mode.to_string()));
    }
    if obj.contains_key("brightness") {
        settings.push(Setting::Brightness(int_field(obj, "brightness", 1, 10)? as u8));
    }
    if obj.contains_key("auto_off") {
        settings.push(Setting::AutoOff(int_field(obj, "auto_off", 0, 6)? as u8));
    }
    if obj.contains_key("sidetone") {
        settings.push(Setting::Sidetone(int_field(obj, "sidetone", 0, 3)? as u8));
    }
    if obj.contains_key("mic_gain") {
        settings.push(Setting::MicGain(int_field(obj, "mic_gain", 1, 10)? as u8));
    }
    if obj.contains_key("eq_preset") {
        settings.push(Setting::EqPreset(int_field(obj, "eq_preset", 0, 18)? as u8));
    }
    if obj.contains_key("volume_attenuation") {
        settings.push(Setting::VolumeAttenuation(
            int_field(obj, "volume_attenuation", 0, 56)? as u8,
        ));
    }
    if obj.contains_key("chatmix_reporting") {
        settings.push(Setting::ChatmixReporting(bool_field(
            obj,
            "chatmix_reporting",
        )?));
    }
    if obj.contains_key("sonar_icon") {
        settings.push(Setting::SonarIcon(bool_field(obj, "sonar_icon")?));
    }
    if obj.contains_key("eq_bands") {
        let bands = obj["eq_bands"]
            .as_array()
            .ok_or_else(|| "eq_bands must be a list of 10 numbers".to_string())?;
        if bands.len() != 10 {
            return Err("eq_bands must be a list of 10 numbers".into());
        }
        let mut parsed = Vec::with_capacity(10);
        for band in bands {
            let value = band
                .as_f64()
                .ok_or_else(|| "eq_bands values must be numbers".to_string())?;
            if !(-10.0..=10.0).contains(&value) {
                return Err("eq_bands values must be -10..10 dB".into());
            }
            parsed.push((value * 2.0).round() / 2.0);
        }
        settings.push(Setting::EqBands(parsed));
    }
    Ok(settings)
}

fn apply_settings(app: &WebApp, data: &Value) -> Result<(), WebError> {
    let settings = validate_settings(data).map_err(WebError::BadRequest)?;
    app.lock_app()
        .with_device(|device| {
            for setting in &settings {
                match setting {
                    Setting::Anc(mode) => device.set_noise_control(mode)?,
                    Setting::Brightness(level) => device.set_brightness(*level)?,
                    Setting::AutoOff(index) => device.set_auto_off(*index)?,
                    Setting::Sidetone(level) => device.set_sidetone(*level)?,
                    Setting::MicGain(level) => device.set_mic_gain(*level)?,
                    Setting::EqPreset(preset) => device.set_eq_preset(*preset)?,
                    Setting::EqBands(bands) => device.set_eq(bands)?,
                    Setting::ChatmixReporting(on) => device.set_chatmix_reporting(*on)?,
                    Setting::SonarIcon(on) => device.set_sonar_icon(*on)?,
                    Setting::VolumeAttenuation(value) => device.set_volume_attenuation(*value)?,
                }
            }
            Ok(())
        })
        .map_err(WebError::Unavailable)?;
    Ok(())
}

enum DisplayAction {
    Text {
        text: String,
        x: i32,
        y: i32,
        scale: u32,
        invert: bool,
    },
    Restore,
}

fn validate_display(data: &Value) -> Result<DisplayAction, String> {
    let obj = data.as_object().ok_or("display object required")?;
    match obj.get("action").and_then(Value::as_str) {
        Some("restore") => Ok(DisplayAction::Restore),
        Some("text") => {
            let text = obj
                .get("text")
                .and_then(Value::as_str)
                .filter(|t| !t.trim().is_empty())
                .ok_or("text is required")?;
            if text.chars().count() > 120 {
                return Err("text must be at most 120 characters".into());
            }
            let scale = if obj.contains_key("scale") {
                int_field(obj, "scale", 1, 4)? as u32
            } else {
                1
            };
            let x = if obj.contains_key("x") {
                int_field(obj, "x", 0, 127)? as i32
            } else {
                0
            };
            let y = if obj.contains_key("y") {
                int_field(obj, "y", 0, 63)? as i32
            } else {
                0
            };
            let invert = if obj.contains_key("invert") {
                bool_field(obj, "invert")?
            } else {
                false
            };
            Ok(DisplayAction::Text {
                text: text.to_string(),
                x,
                y,
                scale,
                invert,
            })
        }
        _ => Err("display action must be text or restore".into()),
    }
}

fn apply_display(app: &WebApp, data: &Value) -> Result<(), WebError> {
    let action = validate_display(data).map_err(WebError::BadRequest)?;
    app.lock_app()
        .with_device(|device| match &action {
            DisplayAction::Text {
                text,
                x,
                y,
                scale,
                invert,
            } => device.display_text(text, *x, *y, *scale, *invert),
            DisplayAction::Restore => device.return_to_ui(),
        })
        .map_err(WebError::Unavailable)?;
    Ok(())
}

fn apply_profiles_api(app: &WebApp, data: &Value) -> Result<(), WebError> {
    let obj = data
        .as_object()
        .ok_or_else(|| WebError::BadRequest("profile action required".into()))?;
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| WebError::BadRequest("profile action required".into()))?;
    let force = obj.get("force").and_then(Value::as_bool).unwrap_or(false);
    match action {
        "apply" => {
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| WebError::BadRequest("profile name required".into()))?;
            let result = app.lock_app().apply_profile(name)?;
            if let Some(warning) = result.warning {
                eprintln!("coldsteel: profile warning: {warning}");
            }
            Ok(())
        }
        "save" => {
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| WebError::BadRequest("profile name required".into()))?;
            let description = obj
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let matches: Vec<String> = match obj.get("match") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::String(s)) => s
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect(),
                Some(Value::Array(items)) => {
                    let mut out = Vec::new();
                    for item in items {
                        let value = item.as_str().ok_or_else(|| {
                            WebError::BadRequest("profile match entries must be strings".into())
                        })?;
                        out.push(value.to_string());
                    }
                    out
                }
                _ => {
                    return Err(WebError::BadRequest(
                        "profile match must be a string or array".into(),
                    ))
                }
            };
            app.lock_app().save_profile(
                name,
                description,
                &matches,
                &profiles::ProfileDevice::default(),
                force,
                true,
            )?;
            Ok(())
        }
        "delete" => {
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| WebError::BadRequest("profile name required".into()))?;
            app.lock_app().delete_profile(name)?;
            Ok(())
        }
        "import" => {
            let value = obj
                .get("profile")
                .ok_or_else(|| WebError::BadRequest("profile object required".into()))?;
            let mut profile: profiles::Profile = serde_json::from_value(value.clone())
                .map_err(|e| WebError::BadRequest(format!("invalid profile: {e}")))?;
            if let Some(name) = obj.get("name").and_then(Value::as_str) {
                profile.name = name.trim().to_string();
            }
            app.lock_app().save_profile_data(profile, force)?;
            Ok(())
        }
        _ => Err(WebError::BadRequest("unknown profile action".into())),
    }
}

fn apply_mixer(app: &WebApp, data: &Value) -> Result<(), WebError> {
    let obj = data
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or_else(|| WebError::BadRequest("mixer action required".into()))?;
    if obj.contains_key("channel") && obj.contains_key("percent") {
        let channel = obj["channel"]
            .as_str()
            .ok_or_else(|| WebError::BadRequest("channel must be a string".into()))?;
        let percent = int_field(obj, "percent", 0, 100).map_err(WebError::BadRequest)? as i32;
        app.set_fader(channel, percent)?;
        // A drag down to 0 passes 1% on the way, so unmute to where it began.
        if percent == 0 && obj.contains_key("from") {
            let from = int_field(obj, "from", 0, 100).map_err(WebError::BadRequest)? as i32;
            if let Some(name) = FADERS.into_iter().find(|name| *name == channel && from > 0) {
                app.levels.lock().unwrap_or_else(|e| e.into_inner()).insert(name, from);
            }
        }
        return Ok(());
    }
    if obj.contains_key("mute") {
        let name = obj.get("channel").and_then(Value::as_str).unwrap_or_default();
        let mute = bool_field(obj, "mute").map_err(WebError::BadRequest)?;
        return app.set_mute(name, mute);
    }
    if obj.contains_key("balance") {
        let balance =
            int_field(obj, "balance", -100, 100).map_err(WebError::BadRequest)? as i32;
        app.lock_app().set_balance(balance)?;
        return Ok(());
    }
    if obj.contains_key("target") {
        let value = &obj["target"];
        let sink = match value {
            Value::Null => None,
            Value::String(s) if s.is_empty() || s == "auto" => None,
            Value::String(s) => Some(s.as_str()),
            _ => return Err(WebError::BadRequest("target must be a sink name or auto".into())),
        };
        app.lock_app().set_target(sink)?;
        return Ok(());
    }
    if obj.contains_key("default") {
        let channel = obj["default"]
            .as_str()
            .ok_or_else(|| WebError::BadRequest("unknown mixer channel".into()))?;
        app.lock_app().set_default_channel(channel)?;
        return Ok(());
    }
    if obj.contains_key("mic_noise_suppression") {
        let enabled = bool_field(obj, "mic_noise_suppression").map_err(WebError::BadRequest)?;
        app.lock_app().set_mic_noise_suppression(enabled)?;
        return Ok(());
    }
    if obj.contains_key("spatial") {
        let channel = obj
            .get("channel")
            .and_then(Value::as_str)
            .ok_or_else(|| WebError::BadRequest("channel must be a string".into()))?;
        let enabled = obj["spatial"]
            .as_bool()
            .ok_or_else(|| WebError::BadRequest("spatial must be true or false".into()))?;
        let distance = match obj.get("distance") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_f64()
                    .ok_or_else(|| WebError::BadRequest("distance must be a number".into()))?
                    as f32,
            ),
        };
        let immersion = match obj.get("immersion") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_f64()
                    .ok_or_else(|| WebError::BadRequest("immersion must be a number".into()))?
                    as f32,
            ),
        };
        app.lock_app()
            .set_channel_spatial(channel, enabled, distance, immersion)?;
        return Ok(());
    }
    if obj.contains_key("dial_mode") {
        let raw = obj["dial_mode"]
            .as_str()
            .ok_or_else(|| WebError::BadRequest("dial_mode must be chatmix or volume".into()))?;
        let mode = mixer::parse_dial_mode(raw).map_err(WebError::BadRequest)?;
        app.lock_app().set_dial_mode(mode)?;
        return Ok(());
    }
    Err(WebError::BadRequest("unknown mixer action".into()))
}

#[derive(Debug)]
enum WebError {
    BadRequest(String),
    Forbidden(String),
    UnsupportedMediaType(String),
    Unavailable(String),
}

impl From<AppError> for WebError {
    fn from(error: AppError) -> Self {
        match error {
            AppError::InvalidInput(m) => WebError::BadRequest(m),
            AppError::Unavailable(m) | AppError::Io(m) => WebError::Unavailable(m),
        }
    }
}

impl WebError {
    fn status(&self) -> u16 {
        match self {
            WebError::BadRequest(_) => 400,
            WebError::Forbidden(_) => 403,
            WebError::UnsupportedMediaType(_) => 415,
            WebError::Unavailable(_) => 503,
        }
    }

    fn message(&self) -> &str {
        match self {
            WebError::BadRequest(m)
            | WebError::Forbidden(m)
            | WebError::UnsupportedMediaType(m)
            | WebError::Unavailable(m) => m,
        }
    }
}

fn header_value<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

fn send_response(request: Request, status: u16, content_type: &str, body: Vec<u8>) {
    send_with_token(request, status, content_type, body, None);
}

/// Send a response, giving the device its token when there is one.
fn send_with_token(
    request: Request,
    status: u16,
    content_type: &str,
    body: Vec<u8>,
    token: Option<&str>,
) {
    let mut response = Response::from_data(body).with_status_code(status);
    if let Ok(h) = Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()) {
        response = response.with_header(h);
    }
    if let Ok(h) = Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]) {
        response = response.with_header(h);
    }
    if let Ok(h) = Header::from_bytes(&b"X-Content-Type-Options"[..], &b"nosniff"[..]) {
        response = response.with_header(h);
    }
    if let Ok(h) = Header::from_bytes(&b"X-Frame-Options"[..], &b"DENY"[..]) {
        response = response.with_header(h);
    }
    if let Ok(h) = Header::from_bytes(
        &b"Content-Security-Policy"[..],
        &b"frame-ancestors 'none'"[..],
    ) {
        response = response.with_header(h);
    }
    if let Some(token) = token {
        let cookie = format!(
            "{COOKIE}={token}; Path=/; Max-Age={COOKIE_SECONDS}; HttpOnly; SameSite=Lax"
        );
        if let Ok(h) = Header::from_bytes(&b"Set-Cookie"[..], cookie.as_bytes()) {
            response = response.with_header(h);
        }
    }
    let _ = request.respond(response);
}

fn send_json(request: Request, status: u16, value: &Value) {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    send_response(request, status, "application/json; charset=utf-8", body);
}

fn read_json(request: &mut Request) -> Result<Value, WebError> {
    let content_type = header_value(request, "Content-Type").unwrap_or("");
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    if !media_type.eq_ignore_ascii_case("application/json") {
        return Err(WebError::UnsupportedMediaType(
            "POST requires Content-Type: application/json".into(),
        ));
    }
    if let Some(origin) = header_value(request, "Origin") {
        let host = header_value(request, "Host").unwrap_or("");
        if !origin_allowed(origin, host) {
            return Err(WebError::Forbidden(
                "cross-origin request rejected".into(),
            ));
        }
    }
    let length: usize = header_value(request, "Content-Length")
        .ok_or_else(|| WebError::BadRequest("invalid Content-Length".into()))?
        .parse()
        .map_err(|_| WebError::BadRequest("invalid Content-Length".into()))?;
    if length == 0 || length > MAX_BODY {
        return Err(WebError::BadRequest("invalid request body size".into()));
    }
    let mut body = Vec::with_capacity(length);
    request
        .as_reader()
        .take((MAX_BODY + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|e| WebError::BadRequest(format!("read body: {e}")))?;
    if body.len() > MAX_BODY {
        return Err(WebError::BadRequest("invalid request body size".into()));
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|_| WebError::BadRequest("invalid JSON body".into()))?;
    if !value.is_object() {
        return Err(WebError::BadRequest("JSON object required".into()));
    }
    Ok(value)
}

/// A present `Origin` must carry the same host[:port] as the request; `Origin: null` has none.
fn origin_allowed(origin: &str, host: &str) -> bool {
    let origin_host = origin
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(""))
        .unwrap_or("");
    !origin_host.is_empty() && origin_host == host
}

fn fader_level(mixer: &MixerSnapshot, name: &str) -> Option<i32> {
    let info = mixer.info.as_ref();
    match name {
        "master" => info?.target_volume.map(i32::from),
        "mic" => info?.mic_volume.map(i32::from),
        _ => mixer.state.channels.get(name),
    }
}

/// Name and port of a `Host` header; the port is 80 when left out.
fn split_host(host_header: &str) -> Option<(&str, u16)> {
    let host = host_header.trim();
    let (name, port_part): (&str, Option<&str>) = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((name, tail)) => match tail.strip_prefix(':') {
                Some(p) => (name, Some(p)),
                None if tail.is_empty() => (name, None),
                None => return None,
            },
            None => return None,
        }
    } else if let Some((name, p)) = host.rsplit_once(':') {
        if name.contains(':') {
            return None;
        }
        (name, Some(p))
    } else {
        (host, None)
    };
    match port_part {
        Some(p) => Some((name, p.parse().ok()?)),
        None => Some((name, 80)),
    }
}

fn allowed_host(host_header: &str, port: u16) -> bool {
    split_host(host_header).is_some_and(|(name, p)| {
        p == port && matches!(name, "127.0.0.1" | "localhost" | "::1")
    })
}

/// Hosts another device may use: an address or a `.local` name. No outside site
/// can claim either, so a page cannot point its own domain at this computer.
fn allowed_lan_host(host_header: &str, port: u16) -> bool {
    split_host(host_header).is_some_and(|(name, p)| {
        p == port
            && (name.parse::<Ipv4Addr>().is_ok() || name.to_ascii_lowercase().ends_with(".local"))
    })
}

fn is_private(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(ip) if ip.is_private() || ip.is_link_local())
}

fn device_token(request: &Request) -> Option<&str> {
    header_value(request, "Cookie")?
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, token)| token)
}

/// Decide whether a request from another device may go on to the panel. A
/// request that may not is answered here, and its body is never waited for
/// beyond the 1 KiB that tiny_http has already read.
fn admit_device(
    access: Option<&Access>,
    peer: IpAddr,
    mut request: Request,
    port: u16,
) -> Option<Request> {
    let host_ok = header_value(&request, "Host").is_some_and(|h| allowed_lan_host(h, port));
    let access = match access {
        Some(access) if host_ok && is_private(peer) => access,
        _ => {
            send_json(request, 403, &json!({"error": "not available from this address"}));
            return None;
        }
    };
    if device_token(&request).is_some_and(|token| access.allows(token)) {
        return Some(request);
    }
    let path = request.url().split('?').next().unwrap_or("/").to_string();
    match (request.method(), path.as_str()) {
        (Method::Get, "/" | "/index.html") => {
            send_response(request, 200, "text/html; charset=utf-8", PAIR_HTML.into());
        }
        (Method::Get, "/favicon.ico" | "/icon.png") => return Some(request),
        (Method::Post, "/api/pair") if request.body_length().is_some_and(|n| n <= 1024) => {
            let result = read_json(&mut request).and_then(|data| {
                let field = |key: &str| data[key].as_str().unwrap_or_default();
                access
                    .pair(field("code"), field("name"))
                    .map_err(WebError::Forbidden)
            });
            match result {
                Ok(token) => send_with_token(
                    request,
                    200,
                    "application/json; charset=utf-8",
                    b"{}".to_vec(),
                    Some(&token),
                ),
                Err(e) => send_json(request, e.status(), &json!({"error": e.message()})),
            }
        }
        _ => send_json(request, 401, &json!({"error": "this device is not paired"})),
    }
    None
}

fn handle_request(app: &WebApp, access: Option<&Access>, mut request: Request, port: u16) {
    if request.body_length().is_some_and(|n| n > ABSURD_BODY) {
        std::mem::forget(request);
        return;
    }
    let Some(peer) = request.remote_addr().map(|addr| addr.ip()) else {
        return;
    };
    let local = peer.is_loopback();
    if !local {
        match admit_device(access, peer, request, port) {
            Some(admitted) => request = admitted,
            None => return,
        }
    }
    let host_ok =
        !local || header_value(&request, "Host").is_some_and(|h| allowed_host(h, port));
    if !host_ok {
        send_json(
            request,
            403,
            &json!({"error": "invalid Host header; use 127.0.0.1, localhost or [::1]"}),
        );
        return;
    }
    let method = request.method().clone();
    let path = request
        .url()
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string();

    if method == Method::Get {
        match path.as_str() {
            "/" | "/index.html" => {
                let token = device_token(&request).map(String::from);
                let token = token.filter(|_| !local);
                if let (Some(access), Some(token)) = (access, &token) {
                    access.mark_seen(token);
                }
                send_with_token(
                    request,
                    200,
                    "text/html; charset=utf-8",
                    INDEX_HTML.into(),
                    token.as_deref(),
                );
            }
            "/api/state" => send_json(request, 200, &app.state()),
            "/favicon.ico" => send_response(request, 200, "image/x-icon", ICON_ICO.to_vec()),
            "/icon.png" => send_response(request, 200, "image/png", ICON_PNG.to_vec()),
            _ => send_json(request, 404, &json!({"error": "not found"})),
        }
        return;
    }
    if method != Method::Post {
        send_json(request, 405, &json!({"error": "method not allowed"}));
        return;
    }

    let data = match read_json(&mut request) {
        Ok(data) => data,
        Err(e) => {
            send_json(request, e.status(), &json!({"error": e.message()}));
            return;
        }
    };
    let result: Result<(), WebError> = match path.as_str() {
        "/api/device/settings" => apply_settings(app, &data),
        "/api/display" => apply_display(app, &data),
        "/api/mixer" => apply_mixer(app, &data),
        "/api/profiles" => apply_profiles_api(app, &data),
        _ => {
            send_json(request, 404, &json!({"error": "not found"}));
            return;
        }
    };
    match result {
        // Collecting the state is slow, and a fader being dragged does not need it.
        Ok(()) if data["live"] == true => send_json(request, 200, &json!({})),
        Ok(()) => send_json(request, 200, &app.state()),
        Err(e) => send_json(request, e.status(), &json!({"error": e.message()})),
    }
}

/// Serve requests until `server` is unblocked.
fn run(server: &Server, port: u16, access: Option<Arc<Access>>) {
    let app = Arc::new(WebApp::new());
    for request in server.incoming_requests() {
        if request.remote_addr().is_some_and(|addr| addr.ip().is_loopback()) {
            handle_request(&app, None, request, port);
        } else {
            // A slow or stalled device must not hold up anyone else.
            let (app, access) = (Arc::clone(&app), access.clone());
            std::thread::spawn(move || handle_request(&app, access.as_deref(), request, port));
        }
    }
}

pub fn serve(host: &str, port: u16, open_browser: bool) -> Result<(), String> {
    if !["127.0.0.1", "localhost", "::1"].contains(&host) {
        return Err("refusing to bind the control panel to a non-loopback address".into());
    }
    let server = Server::http((host, port))
        .map_err(|e| format!("bind {host}:{port}: {e}"))?;
    let url = if host.contains(':') {
        format!("http://[{host}]:{port}/")
    } else {
        format!("http://{host}:{port}/")
    };
    println!("ColdSteel control panel: {url}");
    if open_browser {
        let _ = crate::replay::open_path(url.as_ref());
    }
    run(&server, port, None);
    Ok(())
}

/// The panel hosted by the desktop app; dropping it stops the server.
pub struct WebPanel {
    server: Option<Arc<Server>>,
    port: u16,
    join: Option<JoinHandle<()>>,
}

impl WebPanel {
    /// Serve this computer, and paired devices on the network if `access` is given.
    pub fn spawn(port: u16, access: Option<Arc<Access>>) -> Result<Self, String> {
        let address = match access {
            Some(_) => Ipv4Addr::UNSPECIFIED,
            None => Ipv4Addr::LOCALHOST,
        };
        // A server that was just dropped lets go of its port a moment later.
        let mut bound = Server::http((address, port));
        for _ in 0..10 {
            if bound.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            bound = Server::http((address, port));
        }
        let server =
            bound.map_err(|e| format!("web panel could not use port {port}: {e}"))?;
        let server = Arc::new(server);
        let thread_server = Arc::clone(&server);
        let join = std::thread::Builder::new()
            .name("web-panel".into())
            .spawn(move || run(&thread_server, port, access))
            .map_err(|e| format!("spawn web panel thread: {e}"))?;
        Ok(Self {
            server: Some(server),
            port,
            join: Some(join),
        })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }
}

/// This computer's address on the local network, if it has a private one.
pub fn lan_address() -> Option<IpAddr> {
    // Connecting a UDP socket sends nothing; it only picks the outgoing address.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    is_private(ip).then_some(ip)
}

impl Drop for WebPanel {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.unblock();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        self.server = None;
        // tiny_http stops listening at the next connection and makes one itself,
        // but Windows cannot connect to 0.0.0.0, so make sure one arrives.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)),
            Duration::from_millis(500),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::TempDir;

    fn temp_dir(name: &str) -> TempDir {
        TempDir::new(name)
    }

    #[test]
    fn rejects_unknown_and_invalid_settings_before_device() {
        assert!(validate_settings(&json!({"anc": "anc", "bogus": 1})).is_err());
        assert!(validate_settings(&json!({"brightness": 9, "auto_off": 99})).is_err());
        assert!(validate_settings(&json!({"brightness": true})).is_err());
        assert!(validate_settings(&json!({})).is_err());
    }

    #[test]
    fn validates_settings_values() {
        let settings = validate_settings(&json!({
            "anc": "on",
            "brightness": 7,
            "auto_off": 5,
            "sidetone": 2,
            "mic_gain": 4,
            "eq_preset": 3,
            "chatmix_reporting": true,
        }))
        .unwrap();
        assert_eq!(settings.len(), 7);
        assert_eq!(settings[0], Setting::Anc("anc".into()));
        assert!(validate_settings(&json!({"eq_bands": [0, 0, 0, 0, 0, 0, 0, 0, 0]})).is_err());
        assert!(validate_settings(&json!({"eq_bands": [11, 0, 0, 0, 0, 0, 0, 0, 0, 0]})).is_err());
        let rounded = validate_settings(&json!({"eq_bands": [-10, -2.6, 0, 1, 10, 0, 0, 0, 0, 0.4]})).unwrap();
        assert_eq!(
            rounded[0],
            Setting::EqBands(vec![-10.0, -2.5, 0.0, 1.0, 10.0, 0.0, 0.0, 0.0, 0.0, 0.5])
        );
    }

    #[test]
    fn allowed_host_checks_loopback_and_port() {
        assert!(allowed_host("127.0.0.1:8787", 8787));
        assert!(allowed_host("localhost:8787", 8787));
        assert!(allowed_host("[::1]:8787", 8787));
        assert!(!allowed_host("evil.com:8787", 8787));
        assert!(!allowed_host("127.0.0.1:9999", 8787));
        assert!(!allowed_host("127.0.0.1", 8787));
        assert!(allowed_host("127.0.0.1", 80));
        assert!(!allowed_host("[::1]", 8787));
    }

    #[test]
    fn origin_must_match_host_and_rejects_null() {
        assert!(origin_allowed("http://127.0.0.1:8787", "127.0.0.1:8787"));
        assert!(origin_allowed("https://localhost:8787", "localhost:8787"));
        assert!(!origin_allowed("null", "127.0.0.1:8787"));
        assert!(!origin_allowed("", "127.0.0.1:8787"));
        assert!(!origin_allowed("http://evil.com:8787", "127.0.0.1:8787"));
        assert!(!origin_allowed("http://127.0.0.1:8787", ""));
    }

    #[test]
    fn validates_display_actions() {
        let action = validate_display(&json!({"action": "text", "text": "Hi", "scale": 2, "invert": true})).unwrap();
        match action {
            DisplayAction::Text { text, scale, invert, .. } => {
                assert_eq!(text, "Hi");
                assert_eq!(scale, 2);
                assert!(invert);
            }
            _ => panic!("expected text action"),
        }
        assert!(matches!(validate_display(&json!({"action": "restore"})).unwrap(), DisplayAction::Restore));
        assert!(validate_display(&json!({"action": "text", "text": ""})).is_err());
        assert!(validate_display(&json!({"action": "text", "text": "x", "scale": 5})).is_err());
    }

    #[test]
    fn mixer_actions_update_state() {
        let dir = temp_dir("mixer");
        let path = dir.join("mixer.json");
        let app = WebApp::with_paths(path.clone(), dir.join("profiles"));
        apply_mixer(&app, &json!({"channel": "media", "percent": 35})).unwrap();
        assert_eq!(crate::config::load_mixer_state(&path).channels.media, 35);
        apply_mixer(&app, &json!({"balance": -40})).unwrap();
        let channels = crate::config::load_mixer_state(&path).channels;
        assert_eq!((channels.game, channels.chat), (100, 60));
        apply_mixer(&app, &json!({"dial_mode": "volume"})).unwrap();
        assert_eq!(
            crate::config::load_mixer_state(&path).dial_mode,
            crate::config::DialMode::Volume
        );
        apply_mixer(&app, &json!({"target": "auto"})).unwrap();
        assert!(crate::config::load_mixer_state(&path).target.is_none());
        assert!(apply_mixer(&app, &json!({"channel": "nope", "percent": 50})).is_err());
        assert!(apply_mixer(&app, &json!({"channel": "game", "percent": 101})).is_err());
        assert!(apply_mixer(&app, &json!({"target": "missing"})).is_err());
        apply_mixer(
            &app,
            &json!({"channel": "game", "spatial": true, "distance": 1.5, "immersion": 0.8}),
        )
        .unwrap();
        let game = crate::config::load_mixer_state(&path).sonar.game;
        assert!(game.spatial);
        assert!((game.spatial_distance - 1.5).abs() < 0.001);
        assert!((game.spatial_immersion - 0.8).abs() < 0.001);
        assert!(apply_mixer(&app, &json!({"channel": "chat", "spatial": true})).is_err());
        apply_mixer(&app, &json!({"mic_noise_suppression": true})).unwrap();
        assert!(crate::config::load_mixer_state(&path).mic_noise_suppression);
        assert!(apply_mixer(&app, &json!({"mic_noise_suppression": "yes"})).is_err());
    }

    #[test]
    fn profiles_api_save_apply_import_delete() {
        let dir = temp_dir("profilesapi");
        let state_path = dir.join("mixer.json");
        let profiles_dir = dir.join("profiles");
        crate::config::save_mixer_state(
            &state_path,
            &crate::config::MixerState {
                channels: crate::config::Channels {
                    game: 80,
                    chat: 65,
                    media: 40,
                    aux: 100,
                },
                ..Default::default()
            },
        )
        .unwrap();

        let app = WebApp::with_paths(state_path.clone(), profiles_dir.clone());
        apply_profiles_api(
            &app,
            &json!({
                "action": "save",
                "name": "Aim",
                "match": "cs2.exe, game*"
            }),
        )
        .unwrap();
        let saved = profiles::list_profiles(&profiles_dir);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].0, "aim");
        assert_eq!(saved[0].1.match_processes, vec!["cs2.exe", "game*"]);

        crate::config::update_mixer_state(&state_path, |s| {
            s.channels.media = 10;
            s.channels.game = 100;
        })
        .unwrap();
        apply_profiles_api(&app, &json!({"action": "apply", "name": "aim"})).unwrap();
        let state = crate::config::load_mixer_state(&state_path);
        assert_eq!(state.channels.game, 80);
        assert_eq!(state.channels.media, 40);

        let profile_json = serde_json::to_value(&saved[0].1).unwrap();
        apply_profiles_api(
            &app,
            &json!({
                "action": "import",
                "profile": profile_json,
                "name": "Imported"
            }),
        )
        .unwrap();
        assert_eq!(profiles::list_profiles(&profiles_dir).len(), 2);
        apply_profiles_api(&app, &json!({"action": "delete", "name": "imported"})).unwrap();
        assert_eq!(profiles::list_profiles(&profiles_dir).len(), 1);
        assert!(apply_profiles_api(&app, &json!({"action": "import", "profile": {}})).is_err());
    }

    #[test]
    fn state_includes_device_audio_and_ux() {
        let dir = temp_dir("state");
        let app = WebApp::with_paths(dir.join("mixer.json"), dir.join("profiles"));
        let state = app.state();
        assert!(state["device"].get("audio").is_some());
        assert!(state["device"].get("ux").is_some());
    }

    fn test_request(headers: &[(&str, &str)], body: &'static str) -> Request {
        let mut request = tiny_http::TestRequest::new()
            .with_method(Method::Post)
            .with_path("/api/device/settings")
            .with_body(body);
        for (name, value) in headers {
            request = request.with_header(Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap());
        }
        request.into()
    }

    fn json_request_error(headers: &[(&str, &str)], body: &'static str) -> WebError {
        let mut request = test_request(headers, body);
        read_json(&mut request).expect_err("request should be rejected")
    }

    #[test]
    fn web_error_status_mapping() {
        assert_eq!(WebError::BadRequest("x".into()).status(), 400);
        assert_eq!(WebError::Forbidden("x".into()).status(), 403);
        assert_eq!(
            WebError::UnsupportedMediaType("x".into()).status(),
            415
        );
        assert_eq!(WebError::Unavailable("x".into()).status(), 503);
        assert_eq!(
            WebError::from(AppError::InvalidInput("bad".into())).status(),
            400
        );
        assert_eq!(
            WebError::from(AppError::Unavailable("down".into())).status(),
            503
        );
        assert_eq!(
            WebError::from(AppError::Io("disk".into())).status(),
            503
        );
    }

    #[test]
    fn read_json_enforces_transport_origin_and_size() {
        let base = [("Host", "127.0.0.1:8787")];
        assert!(matches!(
            json_request_error(&base, "{}"),
            WebError::UnsupportedMediaType(_)
        ));
        assert!(matches!(
            json_request_error(
                &[("Host", "127.0.0.1:8787"), ("Content-Type", "text/plain")],
                "{}"
            ),
            WebError::UnsupportedMediaType(_)
        ));
        assert!(matches!(
            json_request_error(
                &[
                    ("Host", "127.0.0.1:8787"),
                    ("Content-Type", "application/json"),
                    ("Origin", "http://evil.example"),
                ],
                "{}"
            ),
            WebError::Forbidden(_)
        ));
        assert!(matches!(
            json_request_error(
                &[
                    ("Host", "127.0.0.1:8787"),
                    ("Content-Type", "application/json"),
                    ("Content-Length", "1000001"),
                ],
                "{}"
            ),
            WebError::BadRequest(_)
        ));
        assert!(matches!(
            json_request_error(
                &[
                    ("Host", "127.0.0.1:8787"),
                    ("Content-Type", "application/json"),
                    ("Content-Length", "nope"),
                ],
                "{}"
            ),
            WebError::BadRequest(_)
        ));
        assert!(matches!(
            json_request_error(
                &[("Host", "127.0.0.1:8787"), ("Content-Type", "application/json")],
                ""
            ),
            WebError::BadRequest(_)
        ));
        assert!(matches!(
            json_request_error(
                &[("Host", "127.0.0.1:8787"), ("Content-Type", "application/json")],
                "{not json"
            ),
            WebError::BadRequest(_)
        ));
        assert!(matches!(
            json_request_error(
                &[("Host", "127.0.0.1:8787"), ("Content-Type", "application/json")],
                "[]"
            ),
            WebError::BadRequest(_)
        ));

        let mut ok = test_request(
            &[
                ("Host", "127.0.0.1:8787"),
                ("Origin", "http://127.0.0.1:8787"),
                ("Content-Type", "application/json; charset=utf-8"),
            ],
            r#"{"brightness":5}"#,
        );
        assert_eq!(read_json(&mut ok).unwrap()["brightness"], 5);
    }

    #[test]
    fn hosted_panel_serves_and_frees_its_port_when_dropped() {
        use std::io::{Read, Write};

        let free = Server::http(("127.0.0.1", 0)).unwrap();
        let port = free.server_addr().to_ip().unwrap().port();
        assert!(WebPanel::spawn(port, None).is_err(), "port is taken");
        drop(free);
        let panel = WebPanel::spawn(port, None).unwrap();
        assert_eq!(panel.url(), format!("http://127.0.0.1:{port}/"));
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").unwrap();
        let mut page = String::new();
        stream.read_to_string(&mut page).unwrap();
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        drop(panel);
        let restarted = WebPanel::spawn(port, None).unwrap();
        drop(restarted);
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            TcpStream::connect(("127.0.0.1", port)).is_err()
        });
        assert!(gone, "the listener is still running");
    }

    #[test]
    fn unmuting_restores_the_last_level() {
        let dir = temp_dir("mute");
        let app = WebApp::with_paths(dir.join("mixer.json"), dir.join("profiles"));
        let level = || app.lock_app().mixer_snapshot().state.channels.get("game");
        let post = |body: Value| apply_mixer(&app, &body);
        post(json!({"channel": "game", "percent": 35})).unwrap();
        post(json!({"channel": "game", "mute": true})).unwrap();
        // A second device muting again must not lose the level.
        post(json!({"channel": "game", "mute": true})).unwrap();
        assert_eq!(level(), Some(0));
        post(json!({"channel": "game", "mute": false})).unwrap();
        assert_eq!(level(), Some(35));
        post(json!({"channel": "game", "mute": false})).unwrap();
        assert_eq!(level(), Some(35));
        assert!(post(json!({"channel": "nope", "mute": true})).is_err());
        assert!(post(json!({"channel": "game", "mute": 1})).is_err());

        // Dragged to 0 in small steps, with another device reading the state.
        for percent in [35, 12, 1] {
            post(json!({"channel": "game", "percent": percent, "live": true})).unwrap();
            app.state();
        }
        post(json!({"channel": "game", "percent": 0, "from": 35})).unwrap();
        app.state();
        post(json!({"channel": "game", "mute": false})).unwrap();
        assert_eq!(level(), Some(35));

        // Muted before the panel started: come back at a moderate level.
        post(json!({"channel": "game", "percent": 0})).unwrap();
        let app = WebApp::with_paths(dir.join("mixer.json"), dir.join("profiles"));
        apply_mixer(&app, &json!({"channel": "game", "mute": false})).unwrap();
        assert_eq!(app.lock_app().mixer_snapshot().state.channels.get("game"), Some(50));
    }

    /// Send one request as if from `peer` and return the raw response.
    fn respond_to(access: Option<&Access>, peer: &str, raw: &str) -> String {
        use std::io::Write;
        let dir = temp_dir("peer");
        let app = WebApp::with_paths(dir.join("mixer.json"), dir.join("profiles"));
        let server = Server::http(("127.0.0.1", 0)).unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.write_all(raw.replace("PORT", &port.to_string()).as_bytes()).unwrap();
        let request = server.recv().unwrap();
        // Tests only have loopback, so go through the network check directly.
        if let Some(request) = admit_device(access, peer.parse().unwrap(), request, port) {
            handle_request(&app, None, request, port);
        }
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response);
        String::from_utf8_lossy(&response).into_owned()
    }

    #[test]
    fn network_devices_must_pair_first() {
        let dir = temp_dir("lan");
        let access = Access::open(dir.join("web-devices.json")).unwrap();
        let get = |access, peer: &str, path: &str, host: &str, cookie: &str| {
            respond_to(access, peer, &format!(
                "GET {path} HTTP/1.1\r\nHost: {host}:PORT\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ))
        };
        let pair = |code: &str, origin: &str| {
            let body = json!({"code": code, "name": "Phone"}).to_string();
            respond_to(Some(&access), "192.168.1.5", &format!(
                "POST /api/pair HTTP/1.1\r\nHost: 192.168.1.2:PORT\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ))
        };
        let (phone, host) = ("192.168.1.5", "192.168.1.2");
        assert!(get(None, phone, "/", host, "").starts_with("HTTP/1.1 403"));
        assert!(get(Some(&access), "8.8.8.8", "/", host, "").starts_with("HTTP/1.1 403"));
        assert!(get(Some(&access), phone, "/", "evil.example", "").starts_with("HTTP/1.1 403"));
        assert!(get(Some(&access), phone, "/", host, "").contains("Pair this device"));
        assert!(get(Some(&access), phone, "/api/state", host, "").starts_with("HTTP/1.1 401"));
        assert!(get(Some(&access), phone, "/api/state", host, "coldsteel_device=nope")
            .starts_with("HTTP/1.1 401"));
        let post = respond_to(Some(&access), phone,
            "POST /api/mixer HTTP/1.1\r\nHost: 192.168.1.2:PORT\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        assert!(post.starts_with("HTTP/1.1 401"), "{post}");

        assert!(pair("000000", "http://192.168.1.2:PORT").starts_with("HTTP/1.1 403"));
        access.start_pairing().unwrap();
        let code = access.pairing().unwrap().0;
        assert!(pair(&code, "http://evil.example").starts_with("HTTP/1.1 403"));
        let paired = pair(&code, "http://192.168.1.2:PORT");
        assert!(paired.starts_with("HTTP/1.1 200"), "{paired}");
        assert!(paired.contains("HttpOnly; SameSite=Lax"), "{paired}");
        let start = paired.find("coldsteel_device=").unwrap();
        let cookie = paired[start..].split(';').next().unwrap().to_string();

        let admitted = |cookie: &str| {
            let token = cookie.split_once('=').unwrap().1;
            access.allows(token)
        };
        assert!(admitted(&cookie));
        access.remove(None).unwrap();
        assert!(!admitted(&cookie));
        assert!(get(Some(&access), phone, "/api/state", host, &cookie).starts_with("HTTP/1.1 401"));
    }

    #[test]
    fn network_hosts_and_addresses_are_limited() {
        assert!(allowed_lan_host("192.168.1.2:8787", 8787));
        assert!(allowed_lan_host("Desktop.local:8787", 8787));
        assert!(!allowed_lan_host("192.168.1.2:1", 8787));
        assert!(!allowed_lan_host("evil.example:8787", 8787));
        assert!(!allowed_lan_host("evil.local.example:8787", 8787));
        for (ip, ok) in [("10.0.0.4", true), ("172.16.0.9", true), ("8.8.8.8", false), ("::1", false)] {
            assert_eq!(is_private(ip.parse().unwrap()), ok, "{ip}");
        }
    }

    #[test]
    fn http_handler_rejects_bad_host_method_origin_and_oversized_body() {
        use std::io::{Read, Write};

        let dir = temp_dir("http");
        let app = Arc::new(WebApp::with_paths(
            dir.join("mixer.json"),
            dir.join("profiles"),
        ));
        let server = Server::http(("127.0.0.1", 0)).unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let server_app = Arc::clone(&app);
        let join = std::thread::spawn(move || {
            for _ in 0..4 {
                match server.recv_timeout(Duration::from_secs(3)) {
                    Ok(Some(request)) => handle_request(server_app.as_ref(), None, request, port),
                    _ => break,
                }
            }
        });
        let send = |raw: String| -> String {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(raw.as_bytes()).unwrap();
            let mut response = Vec::new();
            let _ = stream.read_to_end(&mut response);
            String::from_utf8_lossy(&response).into_owned()
        };

        let bad_host = send(format!(
            "GET /api/state HTTP/1.1\r\nHost: evil.example:{port}\r\nConnection: close\r\n\r\n"
        ));
        assert!(bad_host.starts_with("HTTP/1.1 403"), "{bad_host}");

        let method = send(format!(
            "PUT /api/state HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
        assert!(method.starts_with("HTTP/1.1 405"), "{method}");

        let too_big = send(format!(
            "POST /api/device/settings HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 1000001\r\nConnection: close\r\n\r\n"
        ));
        assert!(too_big.starts_with("HTTP/1.1 400"), "{too_big}");

        let cross_origin = send(format!(
            "POST /api/device/settings HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://evil.example\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        ));
        assert!(cross_origin.starts_with("HTTP/1.1 403"), "{cross_origin}");

        join.join().unwrap();
    }
}
