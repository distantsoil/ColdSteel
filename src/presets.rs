//! User preset library per Sonar channel, with atomic persistence and import/export.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::config_dir;
use crate::sonar::{self, ChannelFx, SONAR_CHANNELS};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresetLibrary {
    pub game: BTreeMap<String, ChannelFx>,
    pub chat: BTreeMap<String, ChannelFx>,
    pub media: BTreeMap<String, ChannelFx>,
    pub aux: BTreeMap<String, ChannelFx>,
    pub mic: BTreeMap<String, ChannelFx>,
}

impl PresetLibrary {
    pub fn channel(&self, channel: &str) -> Option<&BTreeMap<String, ChannelFx>> {
        match channel {
            "game" => Some(&self.game),
            "chat" => Some(&self.chat),
            "media" => Some(&self.media),
            "aux" => Some(&self.aux),
            "mic" => Some(&self.mic),
            _ => None,
        }
    }

    pub fn channel_mut(&mut self, channel: &str) -> Option<&mut BTreeMap<String, ChannelFx>> {
        match channel {
            "game" => Some(&mut self.game),
            "chat" => Some(&mut self.chat),
            "media" => Some(&mut self.media),
            "aux" => Some(&mut self.aux),
            "mic" => Some(&mut self.mic),
            _ => None,
        }
    }

    /// Trim keys, drop invalid names, clamp FX values, and pin fx.preset to the map key.
    pub fn normalize(&mut self) {
        for &channel in &SONAR_CHANNELS {
            let Some(map) = self.channel_mut(channel) else {
                continue;
            };
            let mut cleaned = BTreeMap::new();
            for (raw, fx) in std::mem::take(map) {
                let Ok(name) = validate_name(channel, &raw) else {
                    continue;
                };
                if cleaned.contains_key(&name) {
                    continue;
                }
                let mut fx = fx;
                fx.clamp();
                fx.preset = name.clone();
                cleaned.insert(name, fx);
            }
            *map = cleaned;
        }
    }
}

pub fn presets_path() -> PathBuf {
    config_dir().join("presets.json")
}

pub fn load(path: &Path) -> PresetLibrary {
    let mut lib = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<PresetLibrary>(&bytes).unwrap_or_default(),
        Err(_) => PresetLibrary::default(),
    };
    lib.normalize();
    lib
}

pub fn save(path: &Path, lib: &PresetLibrary) -> Result<(), String> {
    let mut normalized = lib.clone();
    normalized.normalize();
    let body = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| format!("encode presets: {e}"))?;
    write_atomic(path, &body)
}

fn write_atomic(path: &Path, body: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "presets.json".into());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Err(first) = fs::rename(&tmp, path) {
        // Windows cannot replace an existing destination with rename; retry.
        if fs::remove_file(path).is_ok() {
            fs::rename(&tmp, path).map_err(|e| format!("write {}: {e}", path.display()))?;
        } else {
            let _ = fs::remove_file(&tmp);
            return Err(format!("write {}: {first}", path.display()));
        }
    }
    Ok(())
}

pub fn validate_name(channel: &str, name: &str) -> Result<String, String> {
    if !SONAR_CHANNELS.contains(&channel) {
        return Err(format!("unknown channel: {channel}"));
    }
    if name.chars().any(char::is_control) {
        return Err("preset name cannot contain control characters".into());
    }
    let name = name.trim();
    if name.is_empty() {
        return Err("preset name cannot be empty".into());
    }
    if name.chars().count() > 48 {
        return Err("preset name must be 48 characters or fewer".into());
    }
    if name.eq_ignore_ascii_case("Flat") || name.eq_ignore_ascii_case("Custom") {
        return Err(format!("\"{name}\" is a reserved preset name"));
    }
    if sonar::preset_names(channel)
        .iter()
        .any(|builtin| builtin.eq_ignore_ascii_case(name))
    {
        return Err(format!("\"{name}\" is a built-in {channel} preset"));
    }
    Ok(name.to_string())
}

pub fn is_builtin_preset(channel: &str, name: &str) -> bool {
    if !SONAR_CHANNELS.contains(&channel) {
        return false;
    }
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    name.eq_ignore_ascii_case("Flat")
        || name.eq_ignore_ascii_case("Custom")
        || sonar::preset_names(channel)
            .iter()
            .any(|builtin| builtin.eq_ignore_ascii_case(name))
}

impl PresetLibrary {
    pub fn has_user_preset(&self, channel: &str, name: &str) -> bool {
        !is_builtin_preset(channel, name)
            && self.channel(channel).is_some_and(|map| map.contains_key(name.trim()))
    }

    /// Built-in presets first, then the user's own.
    pub fn preset_names(&self, channel: &str) -> Vec<String> {
        if !SONAR_CHANNELS.contains(&channel) {
            return Vec::new();
        }
        let mut names: Vec<String> = sonar::preset_names(channel)
            .into_iter()
            .map(String::from)
            .collect();
        if let Some(map) = self.channel(channel) {
            for name in map.keys() {
                if !names.iter().any(|n| n == name) {
                    names.push(name.clone());
                }
            }
        }
        names
    }
}

pub fn is_user_preset(lib_path: &Path, channel: &str, name: &str) -> bool {
    load(lib_path).has_user_preset(channel, name)
}

pub fn preset_names(channel: &str, lib_path: &Path) -> Vec<String> {
    load(lib_path).preset_names(channel)
}

pub fn lookup(channel: &str, name: &str, lib_path: &Path) -> Option<ChannelFx> {
    if !SONAR_CHANNELS.contains(&channel) {
        return None;
    }
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    if name == "Flat" {
        return Some(ChannelFx::flat());
    }
    if let Some(fx) = sonar::preset_fx(channel, name) {
        return Some(fx);
    }
    let lib = load(lib_path);
    lib.channel(channel)?.get(name).cloned().map(|mut fx| {
        fx.preset = name.to_string();
        fx
    })
}

pub fn save_preset(
    lib_path: &Path,
    channel: &str,
    name: &str,
    fx: &ChannelFx,
    overwrite: bool,
) -> Result<String, String> {
    let name = validate_name(channel, name)?;
    let mut lib = load(lib_path);
    let map = lib
        .channel_mut(channel)
        .ok_or_else(|| format!("unknown channel: {channel}"))?;
    if map.contains_key(&name) && !overwrite {
        return Err(format!("{channel} preset already exists: {name}"));
    }
    let mut fx = fx.clone();
    fx.clamp();
    fx.preset = name.clone();
    map.insert(name.clone(), fx);
    save(lib_path, &lib)?;
    Ok(name)
}

pub fn delete_preset(lib_path: &Path, channel: &str, name: &str) -> Result<(), String> {
    if !SONAR_CHANNELS.contains(&channel) {
        return Err(format!("unknown channel: {channel}"));
    }
    let name = name.trim();
    if name.is_empty() {
        return Err("preset name cannot be empty".into());
    }
    if name == "Flat" || name == "Custom" || sonar::preset_fx(channel, name).is_some() {
        return Err(format!("cannot delete built-in preset: {name}"));
    }
    let mut lib = load(lib_path);
    let removed = lib
        .channel_mut(channel)
        .map(|map| map.remove(name).is_some())
        .unwrap_or(false);
    if !removed {
        return Err(format!("unknown {channel} preset: {name}"));
    }
    save(lib_path, &lib)
}

pub fn rename_preset(
    lib_path: &Path,
    channel: &str,
    old: &str,
    new: &str,
) -> Result<String, String> {
    if !SONAR_CHANNELS.contains(&channel) {
        return Err(format!("unknown channel: {channel}"));
    }
    let new = validate_name(channel, new)?;
    let old = old.trim();
    if old.is_empty() {
        return Err("preset name cannot be empty".into());
    }
    if is_builtin_preset(channel, old) {
        return Err(format!("cannot rename built-in preset: {old}"));
    }
    let mut lib = load(lib_path);
    let map = lib
        .channel_mut(channel)
        .ok_or_else(|| format!("unknown channel: {channel}"))?;
    if !map.contains_key(old) {
        return Err(format!("unknown {channel} preset: {old}"));
    }
    if new == old {
        return Ok(new);
    }
    if map.contains_key(&new) {
        return Err(format!("{channel} preset already exists: {new}"));
    }
    let mut fx = map
        .remove(old)
        .ok_or_else(|| format!("unknown {channel} preset: {old}"))?;
    fx.preset = new.clone();
    map.insert(new.clone(), fx);
    save(lib_path, &lib)?;
    Ok(new)
}

pub fn export_library(lib_path: &Path, dest: &Path) -> Result<(), String> {
    let lib = load(lib_path);
    save(dest, &lib)
}

pub fn import_library(lib_path: &Path, src: &Path, overwrite: bool) -> Result<usize, String> {
    let bytes = fs::read(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    let incoming: PresetLibrary = serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid preset library {}: {e}", src.display()))?;
    let mut lib = load(lib_path);
    let mut staged: Vec<(&'static str, String, ChannelFx)> = Vec::new();
    for &channel in &SONAR_CHANNELS {
        let Some(map) = incoming.channel(channel) else {
            continue;
        };
        for (raw, fx) in map {
            let name = validate_name(channel, raw)?;
            if !overwrite && lib.channel(channel).map_or(false, |m| m.contains_key(&name)) {
                return Err(format!("{channel} preset already exists: {name}"));
            }
            let mut fx = fx.clone();
            fx.clamp();
            fx.preset = name.clone();
            staged.push((channel, name, fx));
        }
    }
    let count = staged.len();
    for (channel, name, fx) in staged {
        if let Some(map) = lib.channel_mut(channel) {
            map.insert(name, fx);
        }
    }
    save(lib_path, &lib)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "coldsteel-presets-{}-{}-{}",
                std::process::id(),
                name,
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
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

    fn sample_fx(bass: f32) -> ChannelFx {
        let mut fx = ChannelFx::flat();
        fx.bass = bass;
        fx.voice = 3.0;
        fx.preset = "ignored".into();
        fx
    }

    #[test]
    fn save_load_round_trip_and_clamp() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("presets.json");
        let mut fx = sample_fx(99.0);
        fx.spatial_distance = 100.0;
        let name = save_preset(&path, "game", "  My Mix  ", &fx, false).unwrap();
        assert_eq!(name, "My Mix");
        let lib = load(&path);
        let stored = lib.game.get("My Mix").unwrap();
        assert_eq!(stored.preset, "My Mix");
        assert_eq!(stored.bass, 12.0);
        assert_eq!(stored.spatial_distance, 8.0);
        assert_eq!(lookup("game", "My Mix", &path), Some(stored.clone()));
        let names = preset_names("game", &path);
        assert!(names.starts_with(&["Flat".to_string(), "Custom".to_string()]));
        assert_eq!(names.last().map(String::as_str), Some("My Mix"));
    }

    #[test]
    fn name_validation_rejects_reserved_builtin_and_bad_input() {
        let dir = temp_dir("names");
        let path = dir.join("presets.json");
        assert!(validate_name("bogus", "ok").is_err());
        assert!(validate_name("game", "   ").is_err());
        assert!(validate_name("game", "Flat").is_err());
        assert!(validate_name("game", "Custom").is_err());
        assert!(validate_name("game", "FPS Footsteps").is_err());
        assert!(validate_name("game", "bad\nname").is_err());
        assert!(validate_name("game", &"x".repeat(49)).is_err());
        assert_eq!(validate_name("game", "  Good Name  ").unwrap(), "Good Name");
        assert!(validate_name("game", &"x".repeat(48)).is_ok());
        assert!(validate_name("mic", "FPS Footsteps").is_ok());
        assert!(save_preset(&path, "game", "Flat", &sample_fx(0.0), false).is_err());
        assert!(save_preset(&path, "game", "FPS Footsteps", &sample_fx(0.0), false).is_err());
    }

    #[test]
    fn overwrite_requires_flag() {
        let dir = temp_dir("overwrite");
        let path = dir.join("presets.json");
        save_preset(&path, "chat", "Voice", &sample_fx(1.0), false).unwrap();
        let err = save_preset(&path, "chat", "Voice", &sample_fx(2.0), false).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(load(&path).chat.get("Voice").unwrap().bass, 1.0);
        save_preset(&path, "chat", "Voice", &sample_fx(2.0), true).unwrap();
        assert_eq!(load(&path).chat.get("Voice").unwrap().bass, 2.0);
    }

    #[test]
    fn delete_removes_user_preset_and_rejects_unknown_or_builtin() {
        let dir = temp_dir("delete");
        let path = dir.join("presets.json");
        save_preset(&path, "media", "Movie", &sample_fx(1.0), false).unwrap();
        delete_preset(&path, "media", "Movie").unwrap();
        assert!(lookup("media", "Movie", &path).is_none());
        assert!(delete_preset(&path, "media", "Movie").is_err());
        assert!(delete_preset(&path, "media", "Flat").is_err());
        assert!(delete_preset(&path, "media", "Custom").is_err());
        assert!(delete_preset(&path, "media", "Cinema").is_err());
        assert!(delete_preset(&path, "bogus", "Movie").is_err());
    }

    #[test]
    fn export_import_merge_conflict_and_overwrite() {
        let dir = temp_dir("import");
        let src = dir.join("src.json");
        let export = dir.join("export.json");
        let dst = dir.join("dst.json");
        save_preset(&src, "game", "Shared", &sample_fx(1.0), false).unwrap();
        save_preset(&src, "game", "New Game", &sample_fx(2.0), false).unwrap();
        save_preset(&src, "mic", "Mic Lab", &sample_fx(3.0), false).unwrap();
        export_library(&src, &export).unwrap();

        save_preset(&dst, "game", "Shared", &sample_fx(-1.0), false).unwrap();
        save_preset(&dst, "chat", "Local", &sample_fx(-2.0), false).unwrap();
        let before = load(&dst);

        let err = import_library(&dst, &export, false).unwrap_err();
        assert!(err.contains("Shared"), "{err}");
        assert_eq!(load(&dst), before);

        let count = import_library(&dst, &export, true).unwrap();
        assert_eq!(count, 3);
        let merged = load(&dst);
        assert_eq!(merged.game.get("Shared").unwrap().bass, 1.0);
        assert_eq!(merged.game.get("New Game").unwrap().bass, 2.0);
        assert_eq!(merged.mic.get("Mic Lab").unwrap().bass, 3.0);
        assert_eq!(merged.chat.get("Local").unwrap().bass, -2.0);
    }

    #[test]
    fn import_validates_entries_before_merging() {
        let dir = temp_dir("import-invalid");
        let src = dir.join("bad.json");
        let dst = dir.join("dst.json");
        save_preset(&dst, "game", "Keep", &sample_fx(1.0), false).unwrap();
        let mut bad = PresetLibrary::default();
        bad.game.insert("Good".into(), sample_fx(2.0));
        bad.game.insert("Flat".into(), sample_fx(3.0));
        // Write raw so the invalid entry survives to import validation.
        fs::write(&src, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(import_library(&dst, &src, true).is_err());
        let lib = load(&dst);
        assert!(lib.game.contains_key("Keep"));
        assert!(!lib.game.contains_key("Good"));
    }

    #[test]
    fn corrupt_file_loads_as_default() {
        let dir = temp_dir("corrupt");
        let path = dir.join("presets.json");
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(load(&path), PresetLibrary::default());
        assert_eq!(load(&dir.join("missing.json")), PresetLibrary::default());
    }

    #[test]
    fn channels_are_isolated() {
        let dir = temp_dir("isolation");
        let path = dir.join("presets.json");
        save_preset(&path, "game", "Warm", &sample_fx(1.0), false).unwrap();
        save_preset(&path, "chat", "Warm", &sample_fx(4.0), false).unwrap();
        assert_eq!(lookup("game", "Warm", &path).unwrap().bass, 1.0);
        assert_eq!(lookup("chat", "Warm", &path).unwrap().bass, 4.0);
        assert_eq!(lookup("media", "Warm", &path), None);
        assert!(preset_names("media", &path).iter().all(|n| n != "Warm"));
        delete_preset(&path, "game", "Warm").unwrap();
        assert!(lookup("game", "Warm", &path).is_none());
        assert_eq!(lookup("chat", "Warm", &path).unwrap().bass, 4.0);
    }

    #[test]
    fn builtin_and_user_preset_detection() {
        let dir = temp_dir("builtin-user");
        let path = dir.join("presets.json");
        assert!(is_builtin_preset("game", "Flat"));
        assert!(is_builtin_preset("game", "Custom"));
        assert!(is_builtin_preset("game", "FPS Footsteps"));
        assert!(is_builtin_preset("game", "  fps footsteps  "));
        assert!(is_builtin_preset("mic", "Less Nasal"));
        assert!(!is_builtin_preset("game", "Less Nasal"));
        assert!(!is_builtin_preset("game", "My Mix"));
        assert!(!is_builtin_preset("bogus", "Flat"));

        assert!(!is_user_preset(&path, "game", "My Mix"));
        save_preset(&path, "game", "My Mix", &sample_fx(1.0), false).unwrap();
        assert!(is_user_preset(&path, "game", "My Mix"));
        assert!(is_user_preset(&path, "game", "  My Mix  "));
        assert!(!is_user_preset(&path, "chat", "My Mix"));
        assert!(!is_user_preset(&path, "game", "Flat"));
        assert!(!is_user_preset(&path, "game", "FPS Footsteps"));
        assert!(!is_user_preset(&path, "bogus", "My Mix"));
        assert!(!is_user_preset(&dir.join("missing.json"), "game", "My Mix"));
    }

    #[test]
    fn rename_preset_preserves_fx_and_returns_new_name() {
        let dir = temp_dir("rename");
        let path = dir.join("presets.json");
        let mut fx = sample_fx(4.5);
        fx.treble = -2.0;
        fx.spatial = true;
        fx.spatial_distance = 2.5;
        fx.spatial_immersion = 0.75;
        fx.filters[2].gain = 3.5;
        fx.filters[3].enabled = false;
        save_preset(&path, "aux", "Old Aux", &fx, false).unwrap();
        save_preset(&path, "chat", "Old Aux", &sample_fx(-1.0), false).unwrap();

        let renamed = rename_preset(&path, "aux", "Old Aux", "  New Aux  ").unwrap();
        assert_eq!(renamed, "New Aux");
        let lib = load(&path);
        assert!(!lib.aux.contains_key("Old Aux"));
        let stored = lib.aux.get("New Aux").unwrap();
        assert_eq!(stored.preset, "New Aux");
        assert_eq!(stored.bass, 4.5);
        assert_eq!(stored.voice, 3.0);
        assert_eq!(stored.treble, -2.0);
        assert!(stored.spatial);
        assert_eq!(stored.spatial_distance, 2.5);
        assert_eq!(stored.spatial_immersion, 0.75);
        assert_eq!(stored.filters[2].gain, 3.5);
        assert!(!stored.filters[3].enabled);
        assert_eq!(lookup("aux", "New Aux", &path).unwrap().preset, "New Aux");
        assert!(lookup("aux", "Old Aux", &path).is_none());
        assert!(preset_names("aux", &path).iter().any(|n| n == "New Aux"));
        assert!(!preset_names("aux", &path).iter().any(|n| n == "Old Aux"));
        assert_eq!(lib.chat.get("Old Aux").unwrap().bass, -1.0);

        // Renaming to the same (trimmed) name is a no-op success.
        assert_eq!(
            rename_preset(&path, "aux", "New Aux", "New Aux").unwrap(),
            "New Aux"
        );
        assert_eq!(load(&path).aux.get("New Aux").unwrap().bass, 4.5);
    }

    #[test]
    fn rename_preset_rejects_builtin_missing_conflicts_and_invalid_names() {
        let dir = temp_dir("rename-reject");
        let path = dir.join("presets.json");
        save_preset(&path, "game", "Old Mix", &sample_fx(1.0), false).unwrap();
        save_preset(&path, "game", "Taken", &sample_fx(2.0), false).unwrap();
        let before = load(&path);

        assert!(rename_preset(&dir.join("missing.json"), "game", "Old Mix", "New Mix").is_err());
        assert!(rename_preset(&path, "game", "Flat", "New Mix").is_err());
        assert!(rename_preset(&path, "game", "Custom", "New Mix").is_err());
        assert!(rename_preset(&path, "game", "FPS Footsteps", "New Mix").is_err());
        let err = rename_preset(&path, "game", "Missing", "New Mix").unwrap_err();
        assert!(err.contains("Missing"), "{err}");
        assert!(rename_preset(&path, "game", "Missing", "Missing").is_err());
        assert!(rename_preset(&path, "game", "  ", "New Mix").is_err());
        let err = rename_preset(&path, "game", "Old Mix", "Taken").unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        let long = "x".repeat(49);
        for bad in ["", "   ", "Flat", "Custom", "FPS Footsteps", "bad\nname", long.as_str()] {
            assert!(
                rename_preset(&path, "game", "Old Mix", bad).is_err(),
                "accepted {bad:?}"
            );
        }
        assert!(rename_preset(&path, "bogus", "Old Mix", "New Mix").is_err());

        let after = load(&path);
        assert_eq!(after, before);
        assert_eq!(after.game.get("Old Mix").unwrap().bass, 1.0);
        assert_eq!(after.game.get("Taken").unwrap().bass, 2.0);
    }
}
