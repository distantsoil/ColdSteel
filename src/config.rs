//! Configuration paths and the shared mixer state file.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fsutil::{back_up_corrupt, home_dir, lock_file, read_for_update, write_atomic};
use crate::sonar::SonarFx;

pub const CHANNELS: [&str; 4] = ["game", "chat", "media", "aux"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Channels {
    pub game: i32,
    pub chat: i32,
    pub media: i32,
    pub aux: i32,
}

impl Default for Channels {
    fn default() -> Self {
        Self {
            game: 100,
            chat: 100,
            media: 100,
            aux: 100,
        }
    }
}

impl Channels {
    pub fn get(&self, name: &str) -> Option<i32> {
        match name {
            "game" => Some(self.game),
            "chat" => Some(self.chat),
            "media" => Some(self.media),
            "aux" => Some(self.aux),
            _ => None,
        }
    }

    pub fn set(&mut self, name: &str, value: i32) -> bool {
        match name {
            "game" => self.game = value,
            "chat" => self.chat = value,
            "media" => self.media = value,
            "aux" => self.aux = value,
            _ => return false,
        }
        true
    }

    fn clamp(&mut self) {
        self.game = self.game.clamp(0, 100);
        self.chat = self.chat.clamp(0, 100);
        self.media = self.media.clamp(0, 100);
        self.aux = self.aux.clamp(0, 100);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DialMode {
    /// Base-station dial controls Game/Chat levels.
    #[default]
    Chatmix,
    /// Base-station dial controls the selected output sink volume.
    Volume,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ChannelTargets {
    pub game: Option<String>,
    pub chat: Option<String>,
    pub media: Option<String>,
    pub aux: Option<String>,
}

impl ChannelTargets {
    pub fn get(&self, name: &str) -> Option<&str> {
        match name {
            "game" => self.game.as_deref(),
            "chat" => self.chat.as_deref(),
            "media" => self.media.as_deref(),
            "aux" => self.aux.as_deref(),
            _ => None,
        }
    }

    pub fn set(&mut self, name: &str, value: Option<String>) -> bool {
        match name {
            "game" => self.game = value,
            "chat" => self.chat = value,
            "media" => self.media = value,
            "aux" => self.aux = value,
            _ => return false,
        }
        true
    }

    fn normalize(&mut self) {
        for slot in [&mut self.game, &mut self.chat, &mut self.media, &mut self.aux] {
            if let Some(target) = slot.as_mut() {
                let trimmed = target.trim().to_string();
                if trimmed.is_empty() {
                    *slot = None;
                } else {
                    *target = trimmed;
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MixerState {
    pub target: Option<String>,
    pub channels: Channels,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub muted_channels: BTreeSet<String>,
    pub dial_mode: DialMode,
    /// Per-channel playback sinks. `None` follows the master `target`.
    pub channel_targets: ChannelTargets,
    /// Per-channel Sonar profiles and parametric EQ.
    pub sonar: SonarFx,
    /// Stable application key (`application.process.binary`, else `application.name`) → channel.
    #[serde(default)]
    pub app_routes: BTreeMap<String, String>,
    /// Insert RNNoise into the ColdSteel mic graph when the LADSPA plugin is installed.
    #[serde(default)]
    pub mic_noise_suppression: bool,
}

impl Default for MixerState {
    fn default() -> Self {
        Self {
            target: None,
            channels: Channels::default(),
            muted_channels: BTreeSet::new(),
            dial_mode: DialMode::Chatmix,
            channel_targets: ChannelTargets::default(),
            sonar: SonarFx::default(),
            app_routes: BTreeMap::new(),
            mic_noise_suppression: false,
        }
    }
}

impl MixerState {
    pub fn normalize(&mut self) {
        self.channels.clamp();
        self.muted_channels.retain(|c| CHANNELS.contains(&c.as_str()));
        self.channel_targets.normalize();
        self.sonar.clamp();
        self.app_routes = std::mem::take(&mut self.app_routes)
            .into_iter()
            .filter_map(|(app, channel)| {
                let app = app.trim().to_string();
                let channel = channel.trim().to_string();
                (!app.is_empty() && CHANNELS.contains(&channel.as_str())).then_some((app, channel))
            })
            .collect();
        if let Some(target) = self.target.as_mut() {
            let trimmed = target.trim().to_string();
            if trimmed.is_empty() {
                self.target = None;
            } else {
                *target = trimmed;
            }
        }
    }

    /// Resolve the hardware sink for one mixer channel.
    pub fn resolved_channel_target<'a>(
        &'a self,
        channel: &str,
        fallback: Option<&'a str>,
    ) -> Option<&'a str> {
        self.channel_targets
            .get(channel)
            .or(self.target.as_deref())
            .or(fallback)
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        match serde_json::from_slice::<MixerState>(bytes) {
            Ok(mut state) => {
                state.normalize();
                state
            }
            Err(_) => Self::default(),
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut state = self.clone();
        state.normalize();
        let mut body = serde_json::to_string_pretty(&state).unwrap_or_else(|_| "{}".into());
        body.push('\n');
        body.into_bytes()
    }
}

pub fn config_dir() -> PathBuf {
    if let Ok(override_dir) = env::var("COLDSTEEL_CONFIG_DIR") {
        if !override_dir.is_empty() {
            return PathBuf::from(override_dir);
        }
    }
    #[cfg(windows)]
    {
        let base = env::var("APPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().unwrap_or_default().join("AppData").join("Roaming"));
        return base.join("coldsteel");
    }
    #[cfg(not(windows))]
    {
        let base = env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().unwrap_or_default().join(".config"));
        base.join("coldsteel")
    }
}

pub fn mixer_state_path() -> PathBuf {
    config_dir().join("mixer.json")
}

fn lock_state(path: &Path) -> Result<fs::File, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    lock_file(&path.with_file_name(format!("{name}.lock")))
}

pub fn load_mixer_state(path: &Path) -> MixerState {
    let _lock = lock_state(path);
    match fs::read(path) {
        Ok(bytes) => parse_state_or_backup(path, &bytes),
        Err(_) => MixerState::default(),
    }
}

fn parse_state_or_backup(path: &Path, bytes: &[u8]) -> MixerState {
    match serde_json::from_slice::<MixerState>(bytes) {
        Ok(mut state) => {
            state.normalize();
            state
        }
        Err(_) => {
            back_up_corrupt(path, bytes);
            MixerState::default()
        }
    }
}

pub fn save_mixer_state(path: &Path, state: &MixerState) -> Result<(), String> {
    let _lock = lock_state(path)?;
    let mut normalized = state.clone();
    normalized.normalize();
    write_atomic(path, &normalized.to_bytes())
}

pub fn update_mixer_state(
    path: &Path,
    mutate: impl FnOnce(&mut MixerState),
) -> Result<MixerState, String> {
    let _lock = lock_state(path)?;
    let mut state = match read_for_update(path)? {
        Some(bytes) => parse_state_or_backup(path, &bytes),
        None => MixerState::default(),
    };
    state.normalize();
    mutate(&mut state);
    state.normalize();
    write_atomic(path, &state.to_bytes())?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::TempDir;

    fn temp_dir(name: &str) -> TempDir {
        TempDir::new(name)
    }

    #[test]
    fn missing_state_is_defaults() {
        let dir = temp_dir("missing");
        let state = load_mixer_state(&dir.join("nested").join("mixer.json"));
        assert_eq!(state, MixerState::default());
        assert_eq!(state.channels.game, 100);
        assert_eq!(state.dial_mode, DialMode::Chatmix);
    }

    #[test]
    fn corrupt_state_is_backed_up_before_overwrite() {
        let dir = temp_dir("corrupt");
        let path = dir.join("mixer.json");
        fs::write(&path, b"{not json").unwrap();
        let state = load_mixer_state(&path);
        assert_eq!(state, MixerState::default());
        let backup = path.with_extension("json.corrupt.bak");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{not json");
    }

    #[test]
    fn save_load_clamps_and_preserves_compat() {
        let dir = temp_dir("clamp");
        let path = dir.join("mixer.json");
        let state = MixerState {
            target: Some("  sink name ".into()),
            channels: Channels {
                game: 150,
                chat: -5,
                media: 42,
                aux: 100,
            },
            muted_channels: Default::default(),
            dial_mode: DialMode::Volume,
            channel_targets: ChannelTargets {
                game: Some("  speakers ".into()),
                chat: None,
                media: None,
                aux: None,
            },
            sonar: SonarFx::default(),
            app_routes: Default::default(),
            mic_noise_suppression: false,
        };
        save_mixer_state(&path, &state).unwrap();
        let loaded = load_mixer_state(&path);
        assert_eq!(loaded.target.as_deref(), Some("sink name"));
        assert_eq!(loaded.channel_targets.game.as_deref(), Some("speakers"));
        assert_eq!(loaded.channels.game, 100);
        assert_eq!(loaded.channels.chat, 0);
        assert_eq!(loaded.channels.media, 42);
        assert_eq!(loaded.dial_mode, DialMode::Volume);

        // Python-era state without dial_mode loads as chatmix.
        fs::write(
            &path,
            br#"{"target": null, "channels": {"game": 10, "chat": 20, "media": 30, "aux": 40}}"#,
        )
        .unwrap();
        let old = load_mixer_state(&path);
        assert_eq!(old.dial_mode, DialMode::Chatmix);
        assert_eq!(old.channels.aux, 40);
    }

    #[test]
    fn corrupt_state_falls_back() {
        let dir = temp_dir("corrupt");
        let path = dir.join("mixer.json");
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(load_mixer_state(&path), MixerState::default());
        fs::write(&path, b"[]").unwrap();
        assert_eq!(load_mixer_state(&path), MixerState::default());
    }

    #[test]
    fn update_mutates_and_saves() {
        let dir = temp_dir("update");
        let path = dir.join("mixer.json");
        let state = update_mixer_state(&path, |s| s.target = Some("speakers".into())).unwrap();
        assert_eq!(state.target.as_deref(), Some("speakers"));
        assert_eq!(load_mixer_state(&path).target.as_deref(), Some("speakers"));
    }

    #[test]
    fn update_refuses_to_replace_a_file_it_cannot_read() {
        let dir = temp_dir("unreadable");
        let path = dir.join("mixer.json");
        fs::create_dir(&path).unwrap();
        let err = update_mixer_state(&path, |s| s.channels.game = 5).unwrap_err();
        assert!(err.starts_with("read "), "{err}");
    }

    #[test]
    fn channel_targets_are_trimmed_and_fall_back() {
        let mut state = MixerState {
            target: Some("speakers".into()),
            channel_targets: ChannelTargets {
                game: Some("   ".into()),
                chat: Some("  chat-out ".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        state.normalize();
        assert_eq!(state.channel_targets.game, None);
        assert_eq!(state.resolved_channel_target("chat", Some("fallback")), Some("chat-out"));
        assert_eq!(state.resolved_channel_target("media", Some("fallback")), Some("speakers"));
        state.target = Some("   ".into());
        state.normalize();
        assert_eq!(state.target, None);
    }

    #[test]
    fn app_routes_and_mic_suppression_roundtrip_compat_and_normalize() {
        let dir = temp_dir("routes");
        let path = dir.join("mixer.json");
        let mut state = MixerState::default();
        state.app_routes.insert(" firefox ".into(), " media ".into());
        state.mic_noise_suppression = true;
        save_mixer_state(&path, &state).unwrap();
        let loaded = load_mixer_state(&path);
        assert_eq!(
            loaded.app_routes.get("firefox").map(String::as_str),
            Some("media")
        );
        assert!(loaded.mic_noise_suppression);

        // Older mixer.json without the new fields keeps working.
        fs::write(&path, br#"{"channels":{"game":50}}"#).unwrap();
        let old = load_mixer_state(&path);
        assert!(old.app_routes.is_empty());
        assert!(!old.mic_noise_suppression);
        assert_eq!(old.channels.game, 50);

        // Invalid channels and empty keys are pruned on load.
        fs::write(
            &path,
            br#"{"app_routes":{"firefox":"game","bad":"nope","":"chat","empty":""," spotify ":" aux "}}"#,
        )
        .unwrap();
        let pruned = load_mixer_state(&path);
        assert_eq!(pruned.app_routes.len(), 2);
        assert_eq!(
            pruned.app_routes.get("firefox").map(String::as_str),
            Some("game")
        );
        assert_eq!(
            pruned.app_routes.get("spotify").map(String::as_str),
            Some("aux")
        );
    }
}
