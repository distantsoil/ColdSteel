//! Session API for the CLI, desktop window, and temporary web panel.
//!
//! Holds a reconnecting HID handle. Mixer and profile files stay on disk so
//! `mix run` can pick them up without an IPC socket.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::config::{
    load_mixer_state, mixer_state_path, DialMode, MixerState, CHANNELS,
};
use crate::device::ArctisNovaPro;
use crate::mixer::{self, CheckState};
use crate::profiles::{self, ApplyResult, Profile, ProfileDevice};
use crate::protocol::{AudioSettings, DeviceStatus, UxSettings, NOISE_MODES};
use crate::sonar::ChannelFx;

#[derive(Debug, Clone, PartialEq)]
pub enum AppError {
    /// Caller supplied a bad name, channel, sink or value (HTTP 400).
    InvalidInput(String),
    /// Device, PipeWire or operations are unavailable (HTTP 503).
    Unavailable(String),
    /// Filesystem failure (HTTP 503).
    Io(String),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppError::InvalidInput(m) | AppError::Unavailable(m) | AppError::Io(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for AppError {}

pub struct App {
    device: Option<ArctisNovaPro>,
    description: String,
    state_path: PathBuf,
    profiles_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct DeviceSnapshot {
    pub connected: bool,
    pub description: String,
    pub status: Option<DeviceStatus>,
    pub audio: Option<AudioSettings>,
    pub ux: Option<UxSettings>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MixerSnapshot {
    pub available: bool,
    pub error: Option<String>,
    pub state: MixerState,
    pub info: Option<CheckState>,
    pub sinks: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AppSnapshot {
    pub device: DeviceSnapshot,
    pub mixer: MixerSnapshot,
    pub profiles: Vec<(String, Profile)>,
    /// Auto-activated profile slug from the watcher marker, if any.
    pub active_profile: Option<String>,
}

fn snapshot_from_cache(
    cache: mixer::DeviceCache,
    now_ms: u64,
    daemon_alive: bool,
    description: &str,
) -> Option<DeviceSnapshot> {
    if !daemon_alive || !cache.is_fresh(now_ms) {
        return None;
    }
    let connected = cache.connected && cache.status.is_some();
    Some(DeviceSnapshot {
        connected,
        description: description.to_string(),
        status: if connected { cache.status } else { None },
        audio: if connected { cache.audio } else { None },
        ux: if connected { cache.ux } else { None },
        error: if connected {
            None
        } else {
            Some(
                cache
                    .error
                    .unwrap_or_else(|| "base station disconnected (mixer daemon)".into()),
            )
        },
    })
}

impl MixerSnapshot {
    pub(crate) fn muted(&self, name: &str) -> Option<bool> {
        match name {
            "master" => self.info.as_ref()?.target_muted,
            "mic" => self.info.as_ref()?.mic_muted,
            _ if CHANNELS.contains(&name) => Some(self.state.muted_channels.contains(name)),
            _ => None,
        }
    }
}

impl App {
    pub fn new() -> Self {
        Self::with_paths(mixer_state_path(), profiles::profiles_dir())
    }

    /// Inject state and profile locations; used by tests to avoid global env vars.
    pub fn with_paths(state_path: PathBuf, profiles_dir: PathBuf) -> Self {
        Self {
            device: None,
            description: "Arctis Nova Pro Wireless".into(),
            state_path,
            profiles_dir,
        }
    }

    /// Daemon cache lives beside the mixer state file; tests injecting state_path
    /// also get an isolated cache instead of reading a live daemon's snapshot.
    fn cache_path(&self) -> PathBuf {
        self.state_path.with_file_name("device-cache.json")
    }

    pub fn with_device<T>(
        &mut self,
        f: impl Fn(&ArctisNovaPro) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut last_error = String::new();
        for _attempt in 0..2 {
            if self.device.is_none() {
                match ArctisNovaPro::open() {
                    Ok(device) => {
                        self.description = device.description();
                        self.device = Some(device);
                    }
                    Err(e) => {
                        // A missing device is not retried twice in one poll;
                        // the next snapshot tick will try again.
                        last_error = e;
                        break;
                    }
                }
            }
            let result = {
                let device = self.device.as_ref().expect("device just opened");
                f(device)
            };
            match result {
                Ok(value) => return Ok(value),
                Err(e) => {
                    last_error = e;
                    self.device = None;
                }
            }
        }
        Err(last_error)
    }

    fn cached_device_snapshot(&self) -> Option<DeviceSnapshot> {
        let cache = mixer::read_device_cache(&self.cache_path())?;
        let now = mixer::now_ms();
        if !cache.is_fresh(now) {
            return None;
        }
        let alive = mixer::cache_owner_alive(cache.pid);
        let snapshot = snapshot_from_cache(cache, now, alive, &self.description)?;
        // A partial poll (audio/UX timed out) is not a complete snapshot;
        // fall back to direct HID instead of letting profile saves omit fields.
        if snapshot.connected && (snapshot.audio.is_none() || snapshot.ux.is_none()) {
            return None;
        }
        Some(snapshot)
    }

    pub fn device_snapshot(&mut self) -> DeviceSnapshot {
        if let Some(snapshot) = self.cached_device_snapshot() {
            return snapshot;
        }
        match self.with_device(|d| d.status(800)) {
            Ok(status) => {
                let audio = self.with_device(|d| d.audio_settings(400)).ok();
                let ux = self.with_device(|d| d.ux_settings(400)).ok();
                DeviceSnapshot {
                    connected: true,
                    description: self.description.clone(),
                    status: Some(status),
                    audio,
                    ux,
                    error: None,
                }
            }
            Err(e) => DeviceSnapshot {
                connected: false,
                description: self.description.clone(),
                status: None,
                audio: None,
                ux: None,
                error: Some(e),
            },
        }
    }

    pub fn mixer_snapshot(&self) -> MixerSnapshot {
        let state = load_mixer_state(&self.state_path);
        match mixer::check_state() {
            Ok(info) => MixerSnapshot {
                available: true,
                error: None,
                state,
                sinks: mixer::selectable_sinks().unwrap_or_default(),
                info: Some(info),
            },
            Err(e) => MixerSnapshot {
                available: false,
                error: Some(e),
                state,
                info: None,
                sinks: Vec::new(),
            },
        }
    }

    pub fn snapshot(&mut self) -> AppSnapshot {
        AppSnapshot {
            device: self.device_snapshot(),
            mixer: self.mixer_snapshot(),
            profiles: profiles::list_profiles(&self.profiles_dir),
            active_profile: profiles::read_active_profile(&self.profiles_dir),
        }
    }

    // ------------------------------------------------------ mixer edits

    fn validate_sink(sink: &str) -> Result<(), AppError> {
        if mixer::is_coldsteel_sink(sink) {
            return Err(AppError::InvalidInput(
                "refusing to target a ColdSteel mixer sink".into(),
            ));
        }
        let available = mixer::selectable_sinks().map_err(AppError::Unavailable)?;
        if available.is_empty() {
            return Err(AppError::Unavailable(
                mixer::NO_OUTPUTS.into(),
            ));
        }
        if !available.iter().any(|s| s == sink) {
            return Err(AppError::InvalidInput("unknown output sink".into()));
        }
        Ok(())
    }

    pub fn set_target(&self, sink: Option<&str>) -> Result<MixerState, AppError> {
        if let Some(sink) = sink {
            Self::validate_sink(sink)?;
        }
        mixer::set_target(&self.state_path, sink).map_err(AppError::Unavailable)
    }

    pub fn set_channel_target(
        &self,
        channel: &str,
        sink: Option<&str>,
    ) -> Result<MixerState, AppError> {
        if !CHANNELS.contains(&channel) {
            return Err(AppError::InvalidInput(format!("unknown channel: {channel}")));
        }
        if let Some(sink) = sink {
            Self::validate_sink(sink)?;
        }
        mixer::set_channel_target(&self.state_path, channel, sink).map_err(AppError::Unavailable)
    }

    pub fn set_default_channel(&self, channel: &str) -> Result<(), AppError> {
        if !CHANNELS.contains(&channel) {
            return Err(AppError::InvalidInput("unknown mixer channel".into()));
        }
        if cfg!(not(target_os = "linux")) {
            return Err(AppError::Unavailable(
                "a default channel needs the PipeWire mixer; assign apps to channels instead"
                    .into(),
            ));
        }
        mixer::set_default_sink(&mixer::sink_name(channel)).map_err(AppError::Unavailable)
    }

    pub fn set_channel_volume(&self, channel: &str, percent: i32) -> Result<MixerState, AppError> {
        if !CHANNELS.contains(&channel) {
            return Err(AppError::InvalidInput(format!("unknown channel: {channel}")));
        }
        if !(0..=100).contains(&percent) {
            return Err(AppError::InvalidInput("volume must be 0..100".into()));
        }
        mixer::set_channel_volume(&self.state_path, channel, percent).map_err(AppError::Unavailable)
    }

    pub(crate) fn set_mute(
        &self,
        mixer: &mut MixerSnapshot,
        name: &str,
        muted: bool,
    ) -> Result<(), AppError> {
        if CHANNELS.contains(&name) {
            mixer.state = crate::config::update_mixer_state(&self.state_path, |state| {
                if muted {
                    state.muted_channels.insert(name.to_string());
                } else {
                    state.muted_channels.remove(name);
                }
            }).map_err(AppError::Io)?;
            return Ok(());
        }
        let endpoint = match name {
            "master" => crate::native::Endpoint::Output,
            "mic" => crate::native::Endpoint::Mic,
            _ => return Err(AppError::InvalidInput(format!("unknown channel: {name}"))),
        };
        let unavailable = || AppError::Unavailable(format!("{name} mute is unavailable"));
        let info = mixer.info.as_mut().ok_or_else(unavailable)?;
        let (device, flag) = match endpoint {
            crate::native::Endpoint::Output => (&info.target, &mut info.target_muted),
            crate::native::Endpoint::Mic => (&info.mic_source, &mut info.mic_muted),
        };
        let device = device.as_deref().ok_or_else(unavailable)?;
        endpoint.set_mute(device, muted).map_err(AppError::Unavailable)?;
        *flag = Some(muted);
        Ok(())
    }

    pub fn set_balance(&self, balance: i32) -> Result<(MixerState, u8, u8), AppError> {
        if !(-100..=100).contains(&balance) {
            return Err(AppError::InvalidInput(
                "balance must be -100..100 (-100 all game, +100 all chat)".into(),
            ));
        }
        mixer::set_balance(&self.state_path, balance).map_err(AppError::Unavailable)
    }

    pub fn set_dial_mode(&self, mode: DialMode) -> Result<MixerState, AppError> {
        mixer::set_dial_mode(&self.state_path, mode).map_err(AppError::Unavailable)
    }

    pub fn set_channel_spatial(
        &self,
        channel: &str,
        enabled: bool,
        distance: Option<f32>,
        immersion: Option<f32>,
    ) -> Result<MixerState, AppError> {
        if !matches!(channel, "game" | "media" | "aux") {
            return Err(AppError::InvalidInput(
                "spatial audio is available on game, media, and aux".into(),
            ));
        }
        mixer::set_channel_spatial(&self.state_path, channel, enabled, distance, immersion)
            .map_err(AppError::Unavailable)
    }

    pub fn set_channel_preset(
        &self,
        channel: &str,
        preset: &str,
    ) -> Result<MixerState, AppError> {
        if channel != "mic" && !CHANNELS.contains(&channel) {
            return Err(AppError::InvalidInput(format!("unknown channel: {channel}")));
        }
        mixer::set_channel_preset(&self.state_path, channel, preset)
            .map_err(AppError::InvalidInput)
    }

    pub fn set_channel_fx(&self, channel: &str, fx: ChannelFx) -> Result<MixerState, AppError> {
        if channel != "mic" && !CHANNELS.contains(&channel) {
            return Err(AppError::InvalidInput(format!("unknown channel: {channel}")));
        }
        mixer::set_channel_fx(&self.state_path, channel, fx).map_err(AppError::Unavailable)
    }

    pub fn move_stream(&self, index: u32, channel: &str) -> Result<(), AppError> {
        if !CHANNELS.contains(&channel) {
            return Err(AppError::InvalidInput(format!("unknown channel: {channel}")));
        }
        #[cfg(target_os = "linux")]
        return crate::native::move_stream(index, &mixer::sink_name(channel))
            .map_err(AppError::Unavailable);
        // The saved app route is the whole assignment; the daemon applies it.
        #[cfg(not(target_os = "linux"))]
        {
            let _ = index;
            Ok(())
        }
    }

    pub fn set_mic_noise_suppression(&self, enabled: bool) -> Result<MixerState, AppError> {
        mixer::set_mic_noise_suppression(&self.state_path, enabled)
            .map_err(AppError::Unavailable)
    }

    pub fn set_app_route(&self, app: &str, channel: &str) -> Result<MixerState, AppError> {
        mixer::set_app_route(&self.state_path, app, channel).map_err(AppError::InvalidInput)
    }

    pub fn set_default_source(&self, source: &str) -> Result<(), AppError> {
        if source.trim().is_empty() || source.starts_with("coldsteel_") {
            return Err(AppError::InvalidInput(
                "refusing to set a ColdSteel mixer sink/source as default source".into(),
            ));
        }
        mixer::set_default_source(source).map_err(AppError::Unavailable)
    }

    /// The output the mixer plays into.
    pub fn output_sink(&self) -> Option<String> {
        load_mixer_state(&self.state_path)
            .target
            .or_else(|| mixer::detect_output_sink().ok().flatten())
    }

    pub fn set_sink_volume(&self, sink: &str, percent: u8) -> Result<(), AppError> {
        if percent > 100 {
            return Err(AppError::InvalidInput("volume must be 0..100".into()));
        }
        mixer::set_sink_volume(sink, percent).map_err(AppError::Unavailable)
    }

    pub fn set_source_volume(&self, source: &str, percent: u8) -> Result<(), AppError> {
        if percent > 100 {
            return Err(AppError::InvalidInput("volume must be 0..100".into()));
        }
        mixer::set_source_volume(source, percent).map_err(AppError::Unavailable)
    }

    // ------------------------------------------------------ profiles

    /// Read device settings for profile save; explicit overrides win, readback is fallback.
    fn read_device_profile(&mut self, overrides: &ProfileDevice) -> ProfileDevice {
        let mut device = overrides.clone();
        let cached = self.cached_device_snapshot();
        let audio = match &cached {
            Some(snapshot) => snapshot.audio,
            None => self.with_device(|d| d.audio_settings(400)).ok(),
        };
        if let Some(settings) = audio {
            device.sidetone = device.sidetone.or(Some(settings.sidetone));
            device.mic_gain = device.mic_gain.or(Some(settings.mic_volume));
            if device.eq_bands.is_none() {
                let preset = *device.eq_preset.get_or_insert(settings.eq_preset);
                if preset == 4 {
                    device.eq_bands = Some(settings.eq_bands.to_vec());
                }
            }
        }
        if device.noise_control.is_none() {
            let status = match &cached {
                Some(snapshot) => snapshot.status,
                None => self.with_device(|d| d.status(500)).ok(),
            };
            if let Some(status) = status {
                device.noise_control =
                    Some(NOISE_MODES[status.noise_control as usize].to_string());
            }
        }
        device
    }

    /// Snapshot mixer state plus device settings (read back when available) in one write.
    pub fn save_profile(
        &mut self,
        name: &str,
        description: &str,
        matches: &[String],
        overrides: &ProfileDevice,
        force: bool,
        include_device: bool,
    ) -> Result<String, AppError> {
        let state = load_mixer_state(&self.state_path);
        if overrides.eq_bands.is_some() && overrides.eq_preset.is_some_and(|p| p != 4) {
            return Err(AppError::InvalidInput("custom EQ bands require preset 4".into()));
        }
        let mut profile = Profile::from_mixer(name, &state);
        profile.description = description.to_string();
        profile.match_processes = matches.to_vec();
        profile.device = if include_device {
            self.read_device_profile(overrides)
        } else {
            overrides.clone()
        };
        if profile.device.eq_bands.is_some() {
            profile.device.eq_preset = Some(4);
        }
        profiles::save_profile(&self.profiles_dir, &mut profile, force)
            .map_err(AppError::InvalidInput)
    }

    /// Validate and save an already-built profile (web import).
    pub fn save_profile_data(
        &self,
        mut profile: Profile,
        overwrite: bool,
    ) -> Result<String, AppError> {
        profiles::save_profile(&self.profiles_dir, &mut profile, overwrite)
            .map_err(AppError::InvalidInput)
    }

    /// Apply a saved profile: mixer state first, then device settings via `with_device`.
    pub fn apply_profile(&mut self, name: &str) -> Result<ApplyResult, AppError> {
        let (_, profile) =
            profiles::load_profile(&self.profiles_dir, name).map_err(AppError::InvalidInput)?;
        let state = profiles::apply_profile_mixer(&self.state_path, &profile)
            .map_err(AppError::Unavailable)?;
        let mut warning = None;
        if !profile.device.is_empty() {
            if let Err(e) =
                self.with_device(|device| profiles::apply_profile_device(&profile, device))
            {
                warning = Some(format!("device settings not applied: {e}"));
            }
        }
        Ok(ApplyResult { state, warning })
    }

    pub fn delete_profile(&self, name: &str) -> Result<(), AppError> {
        profiles::delete_profile(&self.profiles_dir, name).map_err(AppError::InvalidInput)
    }

    pub fn export_profile(&self, name: &str) -> Result<String, AppError> {
        profiles::export_profile(&self.profiles_dir, name).map_err(AppError::InvalidInput)
    }

    pub fn import_profile(
        &self,
        source: &Path,
        rename: Option<&str>,
        force: bool,
    ) -> Result<String, AppError> {
        profiles::import_profile(&self.profiles_dir, source, rename, force)
            .map_err(AppError::InvalidInput)
    }

    pub fn assign_match(&self, name: &str, patterns: &[String]) -> Result<Profile, AppError> {
        profiles::assign_match(&self.profiles_dir, name, patterns).map_err(AppError::InvalidInput)
    }

    pub fn unassign_match(&self, name: &str, patterns: &[String]) -> Result<Profile, AppError> {
        profiles::unassign_match(&self.profiles_dir, name, patterns)
            .map_err(AppError::InvalidInput)
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::TempDir;
    use crate::protocol::{Battery, SpareBattery};

    fn sample_cache() -> mixer::DeviceCache {
        mixer::DeviceCache {
            pid: 1234,
            updated_ms: 10_000,
            connected: true,
            status: Some(DeviceStatus {
                headset: Battery {
                    raw: 4,
                    percent: 50,
                    online: true,
                    charging: false,
                },
                spare: SpareBattery {
                    raw: 2,
                    percent: 25,
                    charging: false,
                    present: true,
                },
                noise_control: 2,
                brightness: 7,
                auto_off: 3,
                bluetooth_default: false,
                bluetooth_call: 1,
                wireless_mode: 0,
                transparent_level: 5,
                mic_muted: false,
            }),
            audio: Some(AudioSettings {
                gain_high: true,
                eq_preset: 2,
                eq_bands: [0.0; 10],
                mic_volume: 6,
                sidetone: 1,
                volume_attenuation: 12,
            }),
            ux: Some(UxSettings {
                dim_timer: 2,
                oled_brightness: 8,
                homescreen: 1,
            }),
            error: None,
        }
    }

    #[test]
    fn explicit_bands_override_the_connected_devices_preset() {
        use crate::device::tests::{test_device, MockTransport};
        use crate::protocol::{CMD_EQ_BANDS, CMD_EQ_PRESET};
        let mock = MockTransport::new();
        let writes = mock.shared_writes();
        let (dir, device) = test_device(mock);
        let mut app = App::with_paths(dir.join("mixer.json"), dir.join("profiles"));
        app.device = Some(device);
        let mut overrides = ProfileDevice {
            eq_bands: Some(vec![2.5; 10]),
            ..Default::default()
        };
        app.save_profile("Custom", "", &[], &overrides, false, true).unwrap();
        app.apply_profile("Custom").unwrap();
        {
            let frames = writes.lock().unwrap();
            assert!(frames.iter().any(|f| f[1..3] == [CMD_EQ_PRESET, 4]));
            assert!(frames.iter().any(|f| f[1] == CMD_EQ_BANDS && f[2..12] == [25; 10]));
        }
        overrides.eq_preset = Some(2);
        assert!(app.save_profile("Conflict", "", &[], &overrides, false, true).is_err());
        writes.lock().unwrap().clear();
        app.save_profile("Stock", "", &[], &ProfileDevice::default(), false, true).unwrap();
        app.apply_profile("Stock").unwrap();
        let frames = writes.lock().unwrap();
        assert!(frames.iter().any(|f| f[1..3] == [CMD_EQ_PRESET, 3]));
        assert!(!frames.iter().any(|f| f[1] == CMD_EQ_BANDS));
    }

    #[test]
    fn cache_snapshot_requires_freshness_and_live_daemon() {
        let snap = snapshot_from_cache(sample_cache(), 11_000, true, "dev").unwrap();
        assert!(snap.connected);
        assert_eq!(snap.status.unwrap().brightness, 7);
        assert_eq!(snap.audio.unwrap().mic_volume, 6);
        assert_eq!(snap.ux.unwrap().oled_brightness, 8);
        assert!(snapshot_from_cache(sample_cache(), 11_000, false, "dev").is_none());
        assert!(snapshot_from_cache(
            sample_cache(),
            10_000 + mixer::DEVICE_CACHE_MAX_AGE_MS + 1,
            true,
            "dev",
        )
        .is_none());
    }

    #[test]
    fn mute_indicators_follow_endpoint_flags_not_levels() {
        let mut mixer = MixerSnapshot {
            available: true,
            error: None,
            state: MixerState::default(),
            info: Some(CheckState {
                state: MixerState::default(),
                running: true,
                sinks: Default::default(),
                target: Some("Output".into()),
                target_volume: Some(5),
                target_muted: Some(true),
                channel_targets: Default::default(),
                default_sink: None,
                config_file: String::new(),
                mic_source: Some("Input".into()),
                mic_volume: Some(0),
                mic_muted: Some(false),
                sources: Vec::new(),
                streams: Vec::new(),
            }),
            sinks: Vec::new(),
        };
        assert_eq!(mixer.muted("master"), Some(true));
        assert_eq!(mixer.muted("mic"), Some(false));
        mixer.info.as_mut().unwrap().target_muted = Some(false);
        assert_eq!(mixer.muted("master"), Some(false));
        assert_eq!(mixer.info.as_ref().unwrap().target_volume, Some(5));
        mixer.info = None;
        assert_eq!(mixer.muted("master"), None);
        assert_eq!(mixer.muted("mic"), None);
    }

    #[test]
    fn injected_state_path_gets_isolated_device_cache_path() {
        let dir = temp_dir("cache-path");
        let app = App::with_paths(dir.join("mixer.json"), dir.join("profiles"));
        assert_eq!(app.cache_path(), dir.join("device-cache.json"));
    }

    #[test]
    fn cache_snapshot_reports_daemon_device_loss_as_disconnected() {
        let mut cache = sample_cache();
        cache.connected = false;
        cache.status = None;
        cache.audio = None;
        cache.ux = None;
        cache.error = Some("device unplugged".into());
        let snap = snapshot_from_cache(cache, 10_500, true, "dev").unwrap();
        assert!(!snap.connected);
        assert!(snap.status.is_none());
        assert_eq!(snap.error.as_deref(), Some("device unplugged"));
    }

    fn temp_dir(name: &str) -> TempDir {
        TempDir::new(name)
    }

    #[test]
    fn snapshot_reports_connection_state() {
        let mut app = App::new();
        let snap = app.snapshot();
        if snap.device.connected {
            assert!(snap.device.status.is_some());
            assert!(snap.device.error.is_none());
        } else {
            assert!(snap.device.status.is_none());
            assert!(snap.device.error.is_some());
        }
        assert!((0..=100).contains(&snap.mixer.state.channels.game));
    }

    #[test]
    fn with_paths_uses_injected_state_and_profiles() {
        let dir = temp_dir("paths");
        let state_path = dir.join("mixer.json");
        let profiles_dir = dir.join("profiles");
        crate::config::save_mixer_state(
            &state_path,
            &MixerState {
                channels: crate::config::Channels {
                    game: 73,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        let mut app = App::with_paths(state_path.clone(), profiles_dir.clone());
        let slug = app
            .save_profile(
                "Test",
                "",
                &[],
                &ProfileDevice {
                    sidetone: Some(2),
                    ..Default::default()
                },
                false,
                false,
            )
            .unwrap();
        assert_eq!(slug, "test");
        assert!(profiles_dir.join("test.json").exists());
        assert_eq!(profiles::load_profile(&profiles_dir, "test").unwrap().1.device.sidetone, Some(2));
        let snap = app.snapshot();
        assert_eq!(snap.mixer.state.channels.game, 73);
        assert_eq!(snap.profiles.len(), 1);
        assert_eq!(snap.active_profile, None);
        std::fs::write(profiles_dir.join(".active_profile"), "test\n").unwrap();
        let snap = app.snapshot();
        assert_eq!(snap.active_profile.as_deref(), Some("test"));
        assert_eq!(snap.profiles.len(), 1, "marker must not be listed as a profile");
        app.set_channel_volume("game", 101).unwrap_err();
    }
}
