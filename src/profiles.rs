//! Per-game/custom audio profiles: create, save, import/export, apply.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::{
    config_dir, load_mixer_state, update_mixer_state, ChannelTargets, Channels, DialMode,
    MixerState, CHANNELS,
};
use crate::sonar::SonarFx;
use crate::device::ArctisNovaPro;
use crate::mixer;
use crate::protocol::NOISE_MODES;

pub const SCHEMA_VERSION: u32 = 1;

fn default_schema() -> u32 {
    SCHEMA_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProfileMixer {
    pub channels: Channels,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub dial_mode: DialMode,
    #[serde(default)]
    pub channel_targets: ChannelTargets,
    #[serde(default)]
    pub sonar: SonarFx,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_noise_suppression: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_routes: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(deny_unknown_fields, default)]
pub struct ProfileDevice {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise_control: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidetone: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mic_gain: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eq_preset: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eq_bands: Option<Vec<f64>>,
}

impl ProfileDevice {
    pub fn is_empty(&self) -> bool {
        self.noise_control.is_none()
            && self.sidetone.is_none()
            && self.mic_gain.is_none()
            && self.eq_preset.is_none()
            && self.eq_bands.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(default = "default_schema")]
    pub schema: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Process names/globs that automatically activate this profile.
    #[serde(rename = "match", default)]
    pub match_processes: Vec<String>,
    pub mixer: ProfileMixer,
    #[serde(default, skip_serializing_if = "ProfileDevice::is_empty")]
    pub device: ProfileDevice,
}

impl Profile {
    pub fn from_mixer(name: &str, state: &MixerState) -> Self {
        Self {
            schema: SCHEMA_VERSION,
            name: name.trim().to_string(),
            description: String::new(),
            match_processes: Vec::new(),
            mixer: ProfileMixer {
                channels: state.channels.clone(),
                target: state.target.clone(),
                dial_mode: state.dial_mode,
                channel_targets: state.channel_targets.clone(),
                sonar: state.sonar.clone(),
                mic_noise_suppression: Some(state.mic_noise_suppression),
                app_routes: Some(state.app_routes.clone()),
            },
            device: ProfileDevice::default(),
        }
    }
}

pub fn profiles_dir() -> PathBuf {
    config_dir().join("profiles")
}

pub fn slugify(name: &str) -> Result<String, String> {
    let mut out = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, ' ' | '_' | '-' | '.') {
            if !out.ends_with('-') && !out.is_empty() {
                out.push('-');
            }
        }
    }
    let slug = out.trim_matches('-').to_string();
    if slug.is_empty() || slug.len() > 64 || slug == "." || slug == ".." {
        return Err("profile name must contain letters or digits".into());
    }
    Ok(slug)
}

fn normalize_pattern(pattern: &str) -> Result<String, String> {
    let p = pattern.trim().to_ascii_lowercase();
    if p.is_empty() || p.len() > 128 || p.contains('/') || p.contains('\\') || p.contains('\0') {
        return Err(format!("invalid process match pattern: {pattern:?}"));
    }
    Ok(p)
}

fn invalid_sink(sink: &str) -> bool {
    mixer::is_coldsteel_sink(sink) || sink.chars().any(|c| matches!(c, '\n' | '\r' | '"' | '\\'))
}

fn invalid_app_name(app: &str) -> bool {
    app.is_empty()
        || app.chars().count() > 128
        || app.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | '"'))
        || app.to_ascii_lowercase().starts_with("coldsteel")
}

fn normalize_app_routes(
    routes: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let mut normalized = BTreeMap::new();
    for (app, channel) in routes {
        let app = app.trim();
        if invalid_app_name(app) {
            return Err(format!("invalid app_routes app name: {app:?}"));
        }
        let channel = channel.trim();
        if !CHANNELS.contains(&channel) {
            return Err(format!("invalid app_routes channel for '{app}': {channel}"));
        }
        normalized.insert(app.to_string(), channel.to_string());
    }
    Ok(normalized)
}

fn normalize_sink(slot: &mut Option<String>, label: &str) -> Result<(), String> {
    if let Some(sink) = slot.as_mut() {
        let trimmed = sink.trim().to_string();
        if trimmed.is_empty() {
            *slot = None;
        } else if invalid_sink(&trimmed) {
            return Err(format!("invalid {label} sink"));
        } else {
            *sink = trimmed;
        }
    }
    Ok(())
}

pub fn validate_profile(profile: &mut Profile) -> Result<(), String> {
    if profile.schema != SCHEMA_VERSION {
        return Err(format!(
            "unsupported profile schema {} (expected {SCHEMA_VERSION})",
            profile.schema
        ));
    }
    profile.name = profile.name.trim().to_string();
    if profile.name.is_empty() || profile.name.chars().count() > 64 {
        return Err("profile name must be 1..64 characters".into());
    }
    if profile.name.chars().any(|c| c.is_control()) {
        return Err("profile name must not contain control characters".into());
    }
    if profile.description.chars().count() > 500 || profile.description.chars().any(|c| c.is_control()) {
        return Err("profile description must be at most 500 printable characters".into());
    }
    let mut patterns = Vec::new();
    for pattern in &profile.match_processes {
        let p = normalize_pattern(pattern)?;
        if !patterns.contains(&p) {
            patterns.push(p);
        }
    }
    profile.match_processes = patterns;

    for (name, value) in [
        ("game", profile.mixer.channels.game),
        ("chat", profile.mixer.channels.chat),
        ("media", profile.mixer.channels.media),
        ("aux", profile.mixer.channels.aux),
    ] {
        if !(0..=100).contains(&value) {
            return Err(format!("channel {name} must be 0..100"));
        }
    }
    normalize_sink(&mut profile.mixer.target, "mixer target")?;
    for (channel, slot) in [
        ("game", &mut profile.mixer.channel_targets.game),
        ("chat", &mut profile.mixer.channel_targets.chat),
        ("media", &mut profile.mixer.channel_targets.media),
        ("aux", &mut profile.mixer.channel_targets.aux),
    ] {
        normalize_sink(slot, &format!("channel_targets.{channel}"))?;
    }
    if let Some(routes) = profile.mixer.app_routes.as_mut() {
        *routes = normalize_app_routes(routes)?;
    }
    if let Some(noise) = profile.device.noise_control.as_mut() {
        let mode = noise.trim().to_ascii_lowercase();
        let mode = if mode == "on" { "anc".to_string() } else { mode };
        if !NOISE_MODES.contains(&mode.as_str()) {
            return Err("device.noise_control must be off, transparency, or anc".into());
        }
        *noise = mode;
    }
    if let Some(level) = profile.device.sidetone {
        if level > 3 {
            return Err("device.sidetone must be 0..3".into());
        }
    }
    if let Some(level) = profile.device.mic_gain {
        if !(1..=10).contains(&level) {
            return Err("device.mic_gain must be 1..10".into());
        }
    }
    if let Some(preset) = profile.device.eq_preset {
        if preset > 18 {
            return Err("device.eq_preset must be 0..18".into());
        }
    }
    if let Some(bands) = profile.device.eq_bands.as_mut() {
        if bands.len() != 10 {
            return Err("device.eq_bands must contain 10 values".into());
        }
        for db in bands.iter_mut() {
            if !db.is_finite() || !(-10.0..=10.0).contains(db) {
                return Err("device.eq_bands values must be -10..10 dB".into());
            }
            *db = (*db * 2.0).round() / 2.0;
        }
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "profile.json".into());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Err(first) = fs::rename(&tmp, path) {
        if fs::remove_file(path).is_ok() {
            fs::rename(&tmp, path).map_err(|e| format!("write {}: {e}", path.display()))?;
        } else {
            let _ = fs::remove_file(&tmp);
            return Err(format!("write {}: {first}", path.display()));
        }
    }
    Ok(())
}

fn parse_profile(bytes: &[u8]) -> Result<Profile, String> {
    if bytes.len() > 256 * 1024 {
        return Err("profile file is too large".into());
    }
    let mut profile: Profile =
        serde_json::from_slice(bytes).map_err(|e| format!("invalid profile JSON: {e}"))?;
    validate_profile(&mut profile)?;
    Ok(profile)
}

pub fn profile_path(dir: &Path, name: &str) -> Result<(String, PathBuf), String> {
    let slug = slugify(name)?;
    Ok((slug.clone(), dir.join(format!("{slug}.json"))))
}

pub fn save_profile(dir: &Path, profile: &mut Profile, overwrite: bool) -> Result<String, String> {
    validate_profile(profile)?;
    let (slug, path) = profile_path(dir, &profile.name)?;
    if path.exists() && !overwrite {
        return Err(format!(
            "profile '{slug}' already exists; use --force or a different --name"
        ));
    }
    let mut body = serde_json::to_string_pretty(profile).map_err(|e| e.to_string())?;
    body.push('\n');
    write_atomic(&path, body.as_bytes())?;
    Ok(slug)
}

pub fn load_profile(dir: &Path, name: &str) -> Result<(String, Profile), String> {
    let (slug, path) = profile_path(dir, name)?;
    let bytes = fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let profile = parse_profile(&bytes)?;
    if slugify(&profile.name)? != slug {
        return Err(format!(
            "profile file {} name '{}' does not match its file name",
            path.display(),
            profile.name
        ));
    }
    Ok((slug, profile))
}

/// Load every valid profile; invalid files are skipped (callers can list files).
pub fn list_profiles(dir: &Path) -> Vec<(String, Profile)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut profiles = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with('.'))
        {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(slug) = path.file_stem().and_then(|s| s.to_str()).map(str::to_string) else {
            continue;
        };
        let Some(bytes) = fs::read(&path).ok() else {
            continue;
        };
        let Ok(profile) = parse_profile(&bytes) else {
            continue;
        };
        if slugify(&profile.name).ok().as_deref() == Some(slug.as_str()) {
            profiles.push((slug, profile));
        }
    }
    profiles.sort_by(|a, b| a.0.cmp(&b.0));
    profiles
}

pub fn delete_profile(dir: &Path, name: &str) -> Result<(), String> {
    let (_, path) = profile_path(dir, name)?;
    fs::remove_file(&path).map_err(|e| format!("delete {}: {e}", path.display()))
}

pub fn import_profile(
    dir: &Path,
    source: &Path,
    rename: Option<&str>,
    overwrite: bool,
) -> Result<String, String> {
    let bytes = fs::read(source).map_err(|e| format!("read {}: {e}", source.display()))?;
    let mut profile = parse_profile(&bytes)?;
    if let Some(name) = rename {
        profile.name = name.trim().to_string();
    }
    save_profile(dir, &mut profile, overwrite)
}

pub fn export_profile(dir: &Path, name: &str) -> Result<String, String> {
    let (_, profile) = load_profile(dir, name)?;
    let mut body = serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())?;
    body.push('\n');
    Ok(body)
}

/// Snapshot the current mixer state as a profile (used by CLI/web save).
pub fn save_current_profile(
    dir: &Path,
    state_path: &Path,
    name: &str,
    description: &str,
    matches: &[String],
    anc: Option<&str>,
    force: bool,
) -> Result<String, String> {
    let state = load_mixer_state(state_path);
    let mut profile = Profile::from_mixer(name, &state);
    profile.description = description.to_string();
    profile.match_processes = matches.to_vec();
    if let Some(anc) = anc {
        profile.device.noise_control = Some(anc.to_string());
    }
    save_profile(dir, &mut profile, force)
}

pub fn assign_match(dir: &Path, name: &str, patterns: &[String]) -> Result<Profile, String> {
    let (_, mut profile) = load_profile(dir, name)?;
    let mut additions = Vec::new();
    for p in patterns {
        additions.push(normalize_pattern(p)?);
    }
    for p in additions {
        if !profile.match_processes.contains(&p) {
            profile.match_processes.push(p);
        }
    }
    profile.match_processes.sort();
    save_profile(dir, &mut profile, true)?;
    Ok(profile)
}

pub fn unassign_match(dir: &Path, name: &str, patterns: &[String]) -> Result<Profile, String> {
    let (_, mut profile) = load_profile(dir, name)?;
    for p in patterns {
        let p = normalize_pattern(p)?;
        profile.match_processes.retain(|m| m != &p);
    }
    save_profile(dir, &mut profile, true)?;
    Ok(profile)
}

// ----------------------------------------------------------- apply

/// Update mixer.json for a profile. Returns the new state.
pub fn apply_profile_mixer(state_path: &Path, profile: &Profile) -> Result<MixerState, String> {
    let mut sinks: Vec<&str> = Vec::new();
    if let Some(target) = &profile.mixer.target {
        let target = target.trim();
        if invalid_sink(target) {
            return Err("invalid mixer target sink".into());
        }
        sinks.push(target);
    }
    for (channel, slot) in [
        ("game", &profile.mixer.channel_targets.game),
        ("chat", &profile.mixer.channel_targets.chat),
        ("media", &profile.mixer.channel_targets.media),
        ("aux", &profile.mixer.channel_targets.aux),
    ] {
        if let Some(sink) = slot.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if invalid_sink(sink) {
                return Err(format!("invalid channel_targets.{channel} sink"));
            }
            sinks.push(sink);
        }
    }
    if !sinks.is_empty() {
        let available = mixer::selectable_sinks()?;
        for sink in sinks {
            if !available.iter().any(|s| s == sink) {
                return Err(format!(
                    "profile '{}' target sink is not available: {sink}",
                    profile.name
                ));
            }
        }
    }
    let app_routes = profile
        .mixer
        .app_routes
        .as_ref()
        .map(normalize_app_routes)
        .transpose()?;
    update_mixer_state(state_path, |state| {
        state.channels = profile.mixer.channels.clone();
        state.target = profile.mixer.target.clone();
        state.dial_mode = profile.mixer.dial_mode;
        state.channel_targets = profile.mixer.channel_targets.clone();
        state.sonar = profile.mixer.sonar.clone();
        if let Some(suppression) = profile.mixer.mic_noise_suppression {
            state.mic_noise_suppression = suppression;
        }
        if let Some(routes) = &app_routes {
            state.app_routes = routes.clone();
        }
    })
}

pub fn apply_profile_device(profile: &Profile, device: &ArctisNovaPro) -> Result<(), String> {
    if let Some(mode) = &profile.device.noise_control {
        device.set_noise_control(mode)?;
    }
    if let Some(level) = profile.device.sidetone {
        device.set_sidetone(level)?;
    }
    if let Some(level) = profile.device.mic_gain {
        device.set_mic_gain(level)?;
    }
    if let Some(preset) = profile.device.eq_preset {
        device.set_eq_preset(preset)?;
    }
    if let Some(bands) = &profile.device.eq_bands {
        // set_eq selects the Custom preset (4); only send bands when the saved
        // profile actually ends on Custom, otherwise Flat/preset would be overwritten.
        if profile.device.eq_preset.unwrap_or(4) == 4 {
            device.set_eq(bands)?;
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct ApplyResult {
    pub state: MixerState,
    /// Device HID settings could not be applied (base station absent or write failed).
    pub warning: Option<String>,
}

/// Apply mixer settings and, if present, HID device settings.
/// Mixer state is saved even if device settings then fail (base station absent).
/// Pass `device` when the caller already holds the HID handle so a second open is not needed.
pub fn apply_profile_with(
    state_path: &Path,
    profile: &Profile,
    device: Option<&ArctisNovaPro>,
) -> Result<ApplyResult, String> {
    let state = apply_profile_mixer(state_path, profile)?;
    let mut warning = None;
    if !profile.device.is_empty() {
        if let Some(device) = device {
            if let Err(e) = apply_profile_device(profile, device) {
                warning = Some(format!("device settings not applied: {e}"));
            }
        } else {
            match ArctisNovaPro::open() {
                Ok(opened) => {
                    if let Err(e) = apply_profile_device(profile, &opened) {
                        warning = Some(format!("device settings not applied: {e}"));
                    }
                }
                Err(e) => {
                    warning = Some(format!(
                        "device settings not applied (base station unavailable): {e}"
                    ));
                }
            }
        }
    }
    Ok(ApplyResult { state, warning })
}

pub fn apply_profile(state_path: &Path, profile: &Profile) -> Result<ApplyResult, String> {
    apply_profile_with(state_path, profile, None)
}

fn restore_mixer_state(state_path: &Path, snapshot: &MixerState) -> Result<(), String> {
    update_mixer_state(state_path, |state| {
        *state = snapshot.clone();
    })
    .map(|_| ())
}

const WATCH_INTERVAL: Duration = Duration::from_secs(1);
const ACTIVE_MARKER: &str = ".active_profile";
const PRE_STATE_FILE: &str = ".pre_profile_state.json";

fn active_marker_path(dir: &Path) -> PathBuf {
    dir.join(ACTIVE_MARKER)
}

fn pre_state_path(dir: &Path) -> PathBuf {
    dir.join(PRE_STATE_FILE)
}

fn write_active_profile(dir: &Path, slug: &str) {
    if fs::create_dir_all(dir).is_ok() {
        let _ = fs::write(active_marker_path(dir), format!("{slug}\n"));
    }
}

fn clear_active_profile(dir: &Path) {
    let _ = fs::remove_file(active_marker_path(dir));
}

/// Slug of the profile currently auto-activated in `dir`, if any.
pub fn read_active_profile(dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(active_marker_path(dir)).ok()?;
    let slug = raw.trim();
    (!slug.is_empty()).then(|| slug.to_string())
}

fn save_pre_profile_state(dir: &Path, snapshot: &MixerState) {
    let mut normalized = snapshot.clone();
    normalized.normalize();
    if let Ok(bytes) = serde_json::to_vec(&normalized) {
        let _ = write_atomic(&pre_state_path(dir), &bytes);
    }
}

fn clear_pre_profile_state(dir: &Path) {
    let _ = fs::remove_file(pre_state_path(dir));
}

fn load_pre_profile_state(dir: &Path) -> Option<MixerState> {
    let path = pre_state_path(dir);
    if fs::metadata(&path).ok()?.len() > 256 * 1024 {
        return None;
    }
    let bytes = fs::read(&path).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let object = value.as_object()?;
    if !["channels", "sonar", "dial_mode"]
        .iter()
        .all(|key| object.contains_key(*key))
    {
        return None;
    }
    let mut state: MixerState = serde_json::from_value(value).ok()?;
    state.normalize();
    Some(state)
}

fn recover_pre_profile_state(dir: &Path) -> (Option<String>, Option<MixerState>) {
    let Some(active) = read_active_profile(dir) else {
        return (None, None);
    };
    match load_pre_profile_state(dir) {
        Some(before) => (Some(active), Some(before)),
        None => {
            clear_pre_profile_state(dir);
            (None, None)
        }
    }
}

/// Tracks the active auto-profile and the mixer snapshot taken before it.
pub struct ProfileWatcher {
    dir: PathBuf,
    active: Option<String>,
    before: Option<MixerState>,
    next_scan: Instant,
    last_error: String,
}

impl ProfileWatcher {
    pub fn new() -> Self {
        Self::with_dir(profiles_dir())
    }

    fn with_dir(dir: PathBuf) -> Self {
        let (active, before) = recover_pre_profile_state(&dir);
        Self {
            dir,
            active,
            before,
            next_scan: Instant::now(),
            last_error: String::new(),
        }
    }

    pub fn due(&self) -> bool {
        Instant::now() >= self.next_scan
    }

    /// Scan processes and apply/restore profiles. Returns log lines.
    pub fn tick(&mut self, state_path: &Path, device: Option<&ArctisNovaPro>) -> Vec<String> {
        self.next_scan = Instant::now() + WATCH_INTERVAL;
        let profiles = list_profiles(&self.dir);
        if !profiles
            .iter()
            .any(|(_, profile)| !profile.match_processes.is_empty())
        {
            // No auto-switch rules configured: avoid scanning /proc every second.
            if self.active.is_some() {
                return self.restore(state_path, "no profile process running");
            }
            return Vec::new();
        }
        match running_process_names() {
            Ok(names) => self.tick_names(state_path, &names, device),
            Err(e) => self.note_error(format!("profile watch: {e}")),
        }
    }

    pub fn tick_names(
        &mut self,
        state_path: &Path,
        names: &[String],
        device: Option<&ArctisNovaPro>,
    ) -> Vec<String> {
        let mut logs = Vec::new();
        match find_matching_profile(&self.dir, names) {
            Some((slug, profile)) => {
                if self.active.as_deref() != Some(slug.as_str()) {
                    let previous_active = self.active.clone();
                    if self.active.is_none() {
                        let before = load_mixer_state(state_path);
                        save_pre_profile_state(&self.dir, &before);
                        self.before = Some(before);
                    }
                    // Write the marker before applying so a crash mid-apply can
                    // recover the pre-profile snapshot on the next start.
                    write_active_profile(&self.dir, &slug);
                    match apply_profile_with(state_path, &profile, device) {
                        Ok(result) => {
                            self.last_error.clear();
                            logs.push(format!("profile activated: {} ({slug})", profile.name));
                            if let Some(warning) = result.warning {
                                logs.push(format!("profile warning: {warning}"));
                            }
                            self.active = Some(slug);
                        }
                        Err(e) => {
                            // Restore the previous marker/snapshot state so a
                            // failed first activation does not poison recovery.
                            match previous_active {
                                Some(prev) => write_active_profile(&self.dir, &prev),
                                None => {
                                    clear_active_profile(&self.dir);
                                    clear_pre_profile_state(&self.dir);
                                    self.before = None;
                                }
                            }
                            logs.extend(self.note_error(format!(
                                "profile '{}' failed: {e}",
                                profile.name
                            )));
                        }
                    }
                }
            }
            None => {
                if self.active.is_some() {
                    logs.extend(self.restore(state_path, "no profile process running"));
                }
            }
        }
        logs
    }

    /// Restore the pre-profile mixer snapshot if a profile is still active.
    pub fn finish(&mut self, state_path: &Path) -> Vec<String> {
        if self.active.is_some() {
            self.restore(state_path, "stopping")
        } else {
            clear_active_profile(&self.dir);
            clear_pre_profile_state(&self.dir);
            Vec::new()
        }
    }

    fn restore(&mut self, state_path: &Path, reason: &str) -> Vec<String> {
        let mut logs = Vec::new();
        if let Some(snapshot) = self.before.clone() {
            match restore_mixer_state(state_path, &snapshot) {
                Ok(()) => logs.push(format!("{reason}; restored pre-profile mixer state")),
                Err(e) => {
                    // Keep the snapshot and active marker so the next scan retries
                    // instead of permanently losing the user's mixer state.
                    return self.note_error(format!("could not restore mixer state: {e}"));
                }
            }
        }
        clear_active_profile(&self.dir);
        clear_pre_profile_state(&self.dir);
        self.active = None;
        self.before = None;
        logs
    }

    fn note_error(&mut self, message: String) -> Vec<String> {
        if message == self.last_error {
            Vec::new()
        } else {
            self.last_error = message.clone();
            vec![message]
        }
    }
}

impl Default for ProfileWatcher {
    fn default() -> Self {
        Self::new()
    }
}

/// Foreground watcher: activate the first profile whose `match` pattern matches
/// a running process; restore the pre-profile mixer snapshot when none match.
pub fn watch_profiles(state_path: &Path) -> Result<(), String> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = state_path;
        return Err("process matching is only implemented on Linux".into());
    }
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::{AtomicBool, Ordering};

        static STOP: AtomicBool = AtomicBool::new(false);
        extern "C" fn handle_stop(_sig: libc::c_int) {
            STOP.store(true, Ordering::Relaxed);
        }

        println!(
            "Watching profiles in {} for matching processes (Ctrl+C to stop)",
            profiles_dir().display()
        );
        STOP.store(false, Ordering::Relaxed);
        let handler = handle_stop as *const () as libc::sighandler_t;
        let old_term = unsafe { libc::signal(libc::SIGTERM, handler) };
        let old_int = unsafe { libc::signal(libc::SIGINT, handler) };
        let mut watcher = ProfileWatcher::new();
        while !STOP.load(Ordering::Relaxed) {
            for line in watcher.tick(state_path, None) {
                eprintln!("coldsteel: {line}");
            }
            thread::sleep(WATCH_INTERVAL);
        }
        for line in watcher.finish(state_path) {
            eprintln!("coldsteel: {line}");
        }
        unsafe {
            libc::signal(libc::SIGTERM, old_term);
            libc::signal(libc::SIGINT, old_int);
        }
        Ok(())
    }
}

// ------------------------------------------------- per-game matching

/// Glob match with `*` and `?`; case-insensitive callers pass lowercase.
pub fn process_pattern_matches(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let n: Vec<char> = name.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = ni;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Lowercase process/exe names for GUI applications currently running
/// (processes with DISPLAY or WAYLAND_DISPLAY), omitting ColdSteel/shell noise.
pub fn running_app_names() -> Result<Vec<String>, String> {
    #[cfg(target_os = "linux")]
    {
        let mut names = Vec::new();
        let entries = fs::read_dir("/proc").map_err(|e| format!("read /proc: {e}"))?;
        for entry in entries.flatten() {
            let Some(pid_str) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !pid_str.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let env = fs::read(entry.path().join("environ")).unwrap_or_default();
            let has_display = env.split(|b| *b == 0).any(|kv| {
                kv.starts_with(b"WAYLAND_DISPLAY=") || kv.starts_with(b"DISPLAY=")
            });
            if !has_display {
                continue;
            }
            let mut found = Vec::new();
            if let Ok(comm) = fs::read_to_string(entry.path().join("comm")) {
                let comm = comm.trim().to_ascii_lowercase();
                if !comm.is_empty() {
                    found.push(comm);
                }
            }
            if let Ok(exe) = fs::read_link(entry.path().join("exe")) {
                if let Some(base) = exe.file_name().and_then(|n| n.to_str()) {
                    found.push(base.to_ascii_lowercase());
                }
            }
            for name in found {
                if name.starts_with("coldsteel")
                    || name.starts_with("parec")
                    || name.starts_with("pw-")
                    || name.starts_with("kwin")
                    || name.starts_with("xdg-desktop")
                    || name.starts_with("kded")
                    || name.starts_with("plasmashell")
                    || name == "pipewire"
                    || name == "pulseaudio"
                    || name == "spectacle"
                {
                    continue;
                }
                names.push(name);
            }
        }
        names.sort();
        names.dedup();
        Ok(names)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("process matching is only implemented on Linux".into())
    }
}

/// Lowercase process names currently visible: `/proc/<pid>/comm` and exe basename.
pub fn running_process_names() -> Result<Vec<String>, String> {
    #[cfg(target_os = "linux")]
    {
        let mut names = Vec::new();
        let entries = fs::read_dir("/proc").map_err(|e| format!("read /proc: {e}"))?;
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(pid_str) = file_name.to_str() else {
                continue;
            };
            if !pid_str.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if let Ok(comm) = fs::read_to_string(entry.path().join("comm")) {
                let comm = comm.trim().to_ascii_lowercase();
                if !comm.is_empty() {
                    names.push(comm);
                }
            }
            if let Ok(exe) = fs::read_link(entry.path().join("exe")) {
                if let Some(base) = exe.file_name().and_then(|n| n.to_str()) {
                    names.push(base.to_ascii_lowercase());
                }
            }
        }
        names.sort();
        names.dedup();
        Ok(names)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err("process matching is only implemented on Linux".into())
    }
}

/// First profile (sorted by slug) with a match pattern matching any process name.
pub fn find_matching_profile(dir: &Path, process_names: &[String]) -> Option<(String, Profile)> {
    for (slug, profile) in list_profiles(dir) {
        if profile.match_processes.iter().any(|pattern| {
            process_names
                .iter()
                .any(|name| process_pattern_matches(pattern, name))
        }) {
            return Some((slug, profile));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "coldsteel-profiles-{}-{}-{}",
                std::process::id(),
                name,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(name: &str) -> TempDir {
        TempDir::new(name)
    }

    fn sample_profile(name: &str) -> Profile {
        Profile {
            schema: SCHEMA_VERSION,
            name: name.into(),
            description: "test".into(),
            match_processes: vec!["CS2.exe".into()],
            mixer: ProfileMixer {
                channels: Channels {
                    game: 90,
                    chat: 70,
                    media: 55,
                    aux: 100,
                },
                target: None,
                dial_mode: DialMode::Chatmix,
                channel_targets: ChannelTargets::default(),
                sonar: SonarFx::default(),
                mic_noise_suppression: Some(false),
                app_routes: Some(BTreeMap::new()),
            },
            device: ProfileDevice {
                noise_control: Some("anc".into()),
                sidetone: Some(1),
                mic_gain: Some(6),
                eq_preset: Some(4),
                eq_bands: Some(vec![0.0; 10]),
            },
        }
    }

    #[test]
    fn slugify_and_patterns() {
        assert_eq!(slugify("My Game! 2026").unwrap(), "my-game-2026");
        assert!(slugify("!!!").is_err());
        assert!(process_pattern_matches("cs2", "cs2"));
        assert!(process_pattern_matches("cs*", "cs2.exe"));
        assert!(process_pattern_matches("*.exe", "game.exe"));
        assert!(!process_pattern_matches("dota2", "cs2"));
        assert!(process_pattern_matches("a?c", "abc"));
    }

    #[test]
    fn validate_rejects_bad_profiles() {
        let mut p = sample_profile("Good");
        validate_profile(&mut p).unwrap();
        assert_eq!(p.match_processes, vec!["cs2.exe"]);
        p.mixer.channels.game = 101;
        assert!(validate_profile(&mut p).is_err());
        let mut p = sample_profile("Good");
        p.mixer.target = Some("coldsteel_chat".into());
        assert!(validate_profile(&mut p).is_err());
        for bad in ["coldsteel_game", "sink\nx", "sink\rx", "sink\"x", "sink\\x"] {
            let mut p = sample_profile("Good");
            p.mixer.channel_targets.game = Some(bad.into());
            assert!(validate_profile(&mut p).is_err(), "should reject {bad:?}");
        }
        let mut p = sample_profile("Good");
        p.mixer.channel_targets.media = Some("  speakers  ".into());
        validate_profile(&mut p).unwrap();
        assert_eq!(p.mixer.channel_targets.media.as_deref(), Some("speakers"));
        let mut p = sample_profile("Good");
        p.device.eq_bands = Some(vec![0.0; 9]);
        assert!(validate_profile(&mut p).is_err());
        let mut p = sample_profile("Good");
        p.schema = 2;
        assert!(validate_profile(&mut p).is_err());
    }

    #[test]
    fn save_list_export_import_delete() {
        let dir = temp_dir("crud");
        let mut p = sample_profile("Ranked CS2");
        let slug = save_profile(&dir, &mut p, false).unwrap();
        assert_eq!(slug, "ranked-cs2");
        assert!(save_profile(&dir, &mut p, false).is_err());
        let listed = list_profiles(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].1.name, "Ranked CS2");

        let exported = export_profile(&dir, "ranked cs2").unwrap();
        assert!(exported.contains("\"match\""));
        let source = dir.join("export.json");
        fs::write(&source, exported).unwrap();

        let mut other = sample_profile("Other");
        other.description = "other".into();
        save_profile(&dir, &mut other, false).unwrap();
        let imported = import_profile(&dir, &source, Some("Ranked CS2 Copy"), false).unwrap();
        assert_eq!(imported, "ranked-cs2-copy");
        assert_eq!(load_profile(&dir, "ranked-cs2-copy").unwrap().1.name, "Ranked CS2 Copy");
        assert!(import_profile(&dir, &source, None, false).is_err());
        assert!(import_profile(&dir, &source, None, true).is_ok());

        delete_profile(&dir, "ranked-cs2-copy").unwrap();
        assert_eq!(list_profiles(&dir).len(), 2);
    }

    #[test]
    fn adding_match_and_finding_active_profile() {
        let dir = temp_dir("match");
        let mut p = sample_profile("Shooter");
        save_profile(&dir, &mut p, false).unwrap();
        let p = assign_match(&dir, "shooter", &["game.exe".into(), "*.exe".into()]).unwrap();
        assert_eq!(p.match_processes, vec!["*.exe", "cs2.exe", "game.exe"]);
        let found = find_matching_profile(&dir, &["Firefox".into(), "Game.EXE".into()]).unwrap();
        assert_eq!(found.0, "shooter");
        assert!(find_matching_profile(&dir, &["firefox".into()]).is_none());
    }

    #[test]
    fn apply_mixer_profile() {
        let dir = temp_dir("apply");
        let state_path = dir.join("mixer.json");
        let mut p = sample_profile("Quiet");
        p.mixer.target = None;
        p.device = ProfileDevice::default();
        let state = apply_profile(&state_path, &p).unwrap().state;
        assert_eq!(state.channels.game, 90);
        assert_eq!(state.channels.chat, 70);
        assert_eq!(state.channels.media, 55);
        assert_eq!(state.target, None);
    }

    #[test]
    fn apply_rejects_bad_or_missing_channel_targets() {
        let dir = temp_dir("apply-targets");
        let state_path = dir.join("mixer.json");
        for bad in ["coldsteel_chat", "sink\nx", "sink\"x", "sink\\x"] {
            let mut p = sample_profile("Bad");
            p.mixer.channel_targets.game = Some(bad.into());
            assert!(apply_profile_mixer(&state_path, &p).is_err(), "should reject {bad:?}");
        }
        let mut p = sample_profile("Missing");
        p.mixer.target = None;
        p.mixer.channel_targets.game = Some("definitely-missing-sink-xyz".into());
        assert!(apply_profile_mixer(&state_path, &p).is_err());
    }

    #[test]
    fn watcher_applies_retries_and_restores() {
        let dir = temp_dir("watch");
        let state_path = dir.join("mixer.json");
        crate::config::save_mixer_state(
            &state_path,
            &MixerState {
                channels: Channels {
                    game: 40,
                    chat: 40,
                    media: 40,
                    aux: 40,
                },
                ..Default::default()
            },
        )
        .unwrap();
        let mut profile = sample_profile("Shooter");
        profile.mixer.target = None;
        profile.device = ProfileDevice::default();
        save_profile(&dir, &mut profile, false).unwrap();

        let mut watcher = ProfileWatcher {
            dir: dir.to_path_buf(),
            active: None,
            before: None,
            next_scan: Instant::now(),
            last_error: String::new(),
        };
        assert!(watcher
            .tick_names(&state_path, &["firefox".into()], None)
            .is_empty());
        assert_eq!(load_mixer_state(&state_path).channels.game, 40);

        let logs = watcher.tick_names(&state_path, &["cs2.exe".into()], None);
        assert!(logs.iter().any(|l| l.contains("profile activated")));
        assert_eq!(load_mixer_state(&state_path).channels.game, 90);
        assert_eq!(watcher.active.as_deref(), Some("shooter"));

        let logs = watcher.tick_names(&state_path, &["firefox".into()], None);
        assert!(logs.iter().any(|l| l.contains("restored pre-profile mixer state")));
        assert_eq!(load_mixer_state(&state_path).channels.game, 40);
        assert!(watcher.active.is_none());

        let mut broken = sample_profile("Broken");
        broken.mixer.target = Some("missing-sink".into());
        broken.device = ProfileDevice::default();
        broken.match_processes = vec!["broken.exe".into()];
        save_profile(&dir, &mut broken, false).unwrap();
        let logs = watcher.tick_names(&state_path, &["broken.exe".into()], None);
        assert!(logs.iter().any(|l| l.contains("failed")));
        assert!(watcher.active.is_none());
        assert_eq!(load_mixer_state(&state_path).channels.game, 40);
        let logs = watcher.tick_names(&state_path, &["broken.exe".into()], None);
        assert!(logs.is_empty(), "repeat failures should not spam");
        assert!(watcher.active.is_none());
    }

    #[test]
    fn profile_mixer_carries_and_applies_routes_and_mic_suppression() {
        let mut routes = BTreeMap::new();
        routes.insert("firefox".into(), "media".into());
        let state = MixerState {
            mic_noise_suppression: true,
            app_routes: routes.clone(),
            ..Default::default()
        };
        let captured = Profile::from_mixer("Captured", &state);
        assert_eq!(captured.mixer.mic_noise_suppression, Some(true));
        assert_eq!(captured.mixer.app_routes, Some(routes.clone()));

        let dir = temp_dir("extended-apply");
        let state_path = dir.join("mixer.json");

        // Old profiles without the new fields leave current mixer values untouched.
        let old_state = MixerState {
            mic_noise_suppression: true,
            app_routes: routes_from(&[("spotify", "chat")]),
            ..Default::default()
        };
        crate::config::save_mixer_state(&state_path, &old_state).unwrap();
        let mut legacy = sample_profile("Legacy");
        legacy.mixer.mic_noise_suppression = None;
        legacy.mixer.app_routes = None;
        legacy.device = ProfileDevice::default();
        let applied = apply_profile_mixer(&state_path, &legacy).unwrap();
        assert!(applied.mic_noise_suppression);
        assert_eq!(applied.app_routes, routes_from(&[("spotify", "chat")]));

        // Profiles carrying the new fields replace them.
        let mut modern = sample_profile("Modern");
        modern.mixer.mic_noise_suppression = Some(false);
        modern.mixer.app_routes = Some(routes.clone());
        modern.device = ProfileDevice::default();
        let applied = apply_profile_mixer(&state_path, &modern).unwrap();
        assert!(!applied.mic_noise_suppression);
        assert_eq!(applied.app_routes, routes);
        let saved = load_mixer_state(&state_path);
        assert!(!saved.mic_noise_suppression);
        assert_eq!(saved.app_routes, routes);
    }

    fn routes_from(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(app, channel)| ((*app).to_string(), (*channel).to_string()))
            .collect()
    }

    #[test]
    fn old_profiles_without_new_fields_still_validate() {
        let mut p = sample_profile("Old");
        let mut value = serde_json::to_value(&p).unwrap();
        let mixer = value["mixer"].as_object_mut().unwrap();
        assert!(mixer.contains_key("mic_noise_suppression"));
        assert!(mixer.contains_key("app_routes"));
        mixer.remove("mic_noise_suppression");
        mixer.remove("app_routes");
        let mut parsed: Profile = serde_json::from_value(value).unwrap();
        validate_profile(&mut parsed).unwrap();
        assert!(parsed.mixer.mic_noise_suppression.is_none());
        assert!(parsed.mixer.app_routes.is_none());
        p.mixer.mic_noise_suppression = None;
        validate_profile(&mut p).unwrap();
    }

    #[test]
    fn invalid_app_routes_are_rejected() {
        let mut routes = BTreeMap::new();
        routes.insert("firefox".into(), "media".into());
        let good = routes.clone();
        for (app, channel) in [
            ("", "game"),
            ("   ", "game"),
            ("coldsteel_game", "game"),
            ("ColdSteel", "chat"),
            ("bad/name", "game"),
            ("bad\nname", "game"),
            ("firefox", "mic"),
            ("firefox", "coldsteel_game"),
            ("firefox", "  "),
        ] {
            let mut p = sample_profile("BadRoutes");
            let mut bad = good.clone();
            bad.insert(app.into(), channel.into());
            p.mixer.app_routes = Some(bad);
            assert!(
                validate_profile(&mut p).is_err(),
                "should reject {app:?} -> {channel:?}"
            );
        }
        let mut p = sample_profile("BadRoutes");
        let mut bad = BTreeMap::new();
        bad.insert("firefox".into(), "nope".into());
        p.mixer.app_routes = Some(bad);
        let dir = temp_dir("bad-routes-apply");
        let state_path = dir.join("mixer.json");
        assert!(apply_profile_mixer(&state_path, &p).is_err());
    }

    #[test]
    fn watcher_writes_and_clears_active_profile_marker() {
        let dir = temp_dir("marker");
        let state_path = dir.join("mixer.json");
        let mut profile = sample_profile("Shooter");
        profile.mixer.target = None;
        profile.device = ProfileDevice::default();
        save_profile(&dir, &mut profile, false).unwrap();
        let mut watcher = ProfileWatcher {
            dir: dir.to_path_buf(),
            active: None,
            before: None,
            next_scan: Instant::now(),
            last_error: String::new(),
        };
        assert_eq!(read_active_profile(&dir), None);
        watcher.tick_names(&state_path, &["cs2.exe".into()], None);
        assert_eq!(read_active_profile(&dir), Some("shooter".to_string()));
        assert_eq!(list_profiles(&dir).len(), 1, "marker must not be listed as a profile");

        watcher.tick_names(&state_path, &["firefox".into()], None);
        assert_eq!(read_active_profile(&dir), None);

        watcher.tick_names(&state_path, &["cs2.exe".into()], None);
        assert_eq!(read_active_profile(&dir), Some("shooter".to_string()));
        watcher.finish(&state_path);
        assert_eq!(read_active_profile(&dir), None);
    }

    #[test]
    fn watcher_persists_pre_profile_snapshot_and_recovers_it() {
        let dir = temp_dir("prestate");
        let state_path = dir.join("mixer.json");
        crate::config::save_mixer_state(
            &state_path,
            &MixerState {
                channels: Channels {
                    game: 40,
                    chat: 40,
                    media: 40,
                    aux: 40,
                },
                ..Default::default()
            },
        )
        .unwrap();
        let mut profile = sample_profile("Shooter");
        profile.mixer.target = None;
        profile.device = ProfileDevice::default();
        save_profile(&dir, &mut profile, false).unwrap();

        let mut watcher = ProfileWatcher::with_dir(dir.to_path_buf());
        let logs = watcher.tick_names(&state_path, &["cs2.exe".into()], None);
        assert!(logs.iter().any(|l| l.contains("profile activated")));
        assert_eq!(load_mixer_state(&state_path).channels.game, 90);
        assert_eq!(list_profiles(&dir).len(), 1, "hidden snapshot must not be listed");
        let saved = load_pre_profile_state(&dir).expect("snapshot written");
        assert_eq!(saved.channels.game, 40);

        // Simulate daemon crash/restart while the profile is active.
        let mut restarted = ProfileWatcher::with_dir(dir.to_path_buf());
        assert_eq!(restarted.active.as_deref(), Some("shooter"));
        assert_eq!(restarted.before.as_ref().map(|s| s.channels.game), Some(40));
        let logs = restarted.tick_names(&state_path, &[], None);
        assert!(logs.iter().any(|l| l.contains("restored pre-profile mixer state")));
        assert_eq!(load_mixer_state(&state_path).channels.game, 40);
        assert_eq!(read_active_profile(&dir), None);
        assert!(!pre_state_path(&dir).exists());
    }

    #[test]
    fn failed_restore_keeps_snapshot_and_active_marker() {
        let dir = temp_dir("restore-fail");
        fs::write(active_marker_path(&dir), "shooter\n").unwrap();
        save_pre_profile_state(&dir, &MixerState::default());
        let mut watcher = ProfileWatcher::with_dir(dir.to_path_buf());
        assert!(watcher.active.is_some());
        assert!(watcher.before.is_some());
        let bad_state = dir.join("state-is-a-directory");
        fs::create_dir_all(&bad_state).unwrap();
        let logs = watcher.restore(&bad_state, "no profile process running");
        assert!(logs.iter().any(|line| line.contains("could not restore")));
        assert!(watcher.active.is_some());
        assert!(watcher.before.is_some());
        assert!(active_marker_path(&dir).exists());
        assert!(pre_state_path(&dir).exists());
    }

    #[test]
    fn corrupt_or_missing_pre_state_is_ignored() {
        let dir = temp_dir("prestate-bad");
        fs::write(active_marker_path(&dir), "shooter\n").unwrap();
        fs::write(pre_state_path(&dir), b"{not json").unwrap();
        assert!(load_pre_profile_state(&dir).is_none());
        let watcher = ProfileWatcher::with_dir(dir.to_path_buf());
        assert!(watcher.active.is_none());
        assert!(watcher.before.is_none());
        assert!(!pre_state_path(&dir).exists());

        fs::write(pre_state_path(&dir), b"{}").unwrap();
        assert!(load_pre_profile_state(&dir).is_none());
        fs::write(active_marker_path(&dir), "shooter\n").unwrap();
        let watcher = ProfileWatcher::with_dir(dir.to_path_buf());
        assert!(watcher.active.is_none());
        assert!(watcher.before.is_none());
        clear_active_profile(&dir);
    }

    #[test]
    fn finish_clears_persisted_pre_state() {
        let dir = temp_dir("prestate-finish");
        let state_path = dir.join("mixer.json");
        crate::config::save_mixer_state(&state_path, &MixerState::default()).unwrap();
        let mut p = sample_profile("Shooter");
        p.mixer.target = None;
        p.device = ProfileDevice::default();
        save_profile(&dir, &mut p, false).unwrap();
        let mut watcher = ProfileWatcher::with_dir(dir.to_path_buf());
        watcher.tick_names(&state_path, &["cs2.exe".into()], None);
        assert!(pre_state_path(&dir).exists());
        watcher.finish(&state_path);
        assert!(!pre_state_path(&dir).exists());
        assert_eq!(read_active_profile(&dir), None);
    }
}
