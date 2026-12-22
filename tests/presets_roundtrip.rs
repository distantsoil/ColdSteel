//! Integration tests for the per-channel preset library using public APIs and temp dirs.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coldsteel::presets::{
    delete_preset, export_library, import_library, is_user_preset, load, lookup, preset_names,
    rename_preset, save_preset, validate_name,
};
use coldsteel::sonar::ChannelFx;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "coldsteel-it-presets-{name}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn custom_fx() -> ChannelFx {
    let mut fx = ChannelFx::flat();
    fx.preset = "ignored".into();
    fx.bass = 4.0;
    fx.voice = -2.5;
    fx.treble = 6.0;
    fx.spatial = true;
    fx.spatial_distance = 3.0;
    fx.spatial_immersion = 0.9;
    fx.filters[2].gain = 5.25;
    fx.filters[3].enabled = false;
    fx.filters[4].freq = 120.0;
    fx
}

#[test]
fn preset_save_lookup_rename_delete_and_export_import_roundtrip() {
    let dir = TempDir::new("roundtrip");
    let lib_path = dir.path().join("presets.json");
    let import_path = dir.path().join("presets-import.json");
    let other_lib = dir.path().join("other-presets.json");

    assert_eq!(
        save_preset(&lib_path, "game", "  Raid Night ", &custom_fx(), false).unwrap(),
        "Raid Night"
    );
    assert!(save_preset(&lib_path, "game", "Raid Night", &custom_fx(), false).is_err());
    assert!(save_preset(&lib_path, "game", "Raid Night", &custom_fx(), true).is_ok());
    save_preset(&lib_path, "chat", "Raid Night", &custom_fx(), false).unwrap();
    save_preset(&lib_path, "mic", "Soak Mic", &ChannelFx::flat(), false).unwrap();

    let lib = load(&lib_path);
    assert!(is_user_preset(&lib_path, "game", "Raid Night"));
    assert!(!is_user_preset(&lib_path, "media", "Raid Night"));
    assert!(is_user_preset(&lib_path, "chat", "Raid Night"));
    assert!(is_user_preset(&lib_path, "mic", "Soak Mic"));
    let names = preset_names("game", &lib_path);
    assert!(names.iter().any(|name| name == "Raid Night"));
    assert!(names.iter().any(|name| name == "Flat"));

    let fx = lookup("game", "Raid Night", &lib_path).unwrap();
    assert_eq!(fx.preset, "Raid Night");
    assert_eq!(fx.bass, 4.0);
    assert_eq!(fx.voice, -2.5);
    assert_eq!(fx.treble, 6.0);
    assert!(fx.spatial);
    assert_eq!(fx.spatial_distance, 3.0);
    assert_eq!(fx.spatial_immersion, 0.9);
    assert_eq!(fx.filters[2].gain, 5.25);
    assert!(!fx.filters[3].enabled);
    assert_eq!(fx.filters[4].freq, 120.0);
    assert_eq!(
        lib.channel("game")
            .and_then(|map| map.get("Raid Night"))
            .map(|fx| fx.preset.as_str()),
        Some("Raid Night")
    );
    assert_eq!(lookup("game", "Flat", &lib_path).unwrap(), ChannelFx::flat());

    assert_eq!(
        rename_preset(&lib_path, "game", "Raid Night", "Boss Fight").unwrap(),
        "Boss Fight"
    );
    assert!(lookup("game", "Raid Night", &lib_path).is_none());
    assert!(lookup("game", "Boss Fight", &lib_path).is_some());
    assert!(rename_preset(&lib_path, "game", "Flat", "Nope").is_err());
    assert!(rename_preset(&lib_path, "game", "Boss Fight", "Boss Fight").is_ok());

    export_library(&lib_path, &import_path).unwrap();
    let count = import_library(&other_lib, &import_path, false).unwrap();
    assert_eq!(count, 3);
    assert_eq!(
        lookup("game", "Boss Fight", &other_lib).unwrap().bass,
        4.0
    );
    assert!(is_user_preset(&other_lib, "chat", "Raid Night"));
    assert!(is_user_preset(&other_lib, "mic", "Soak Mic"));

    assert!(import_library(&other_lib, &import_path, false).is_err());
    assert_eq!(import_library(&other_lib, &import_path, true).unwrap(), 3);

    assert!(delete_preset(&lib_path, "game", "Flat").is_err());
    assert!(delete_preset(&lib_path, "game", "missing").is_err());
    delete_preset(&lib_path, "game", "Boss Fight").unwrap();
    assert!(lookup("game", "Boss Fight", &lib_path).is_none());
}

#[test]
fn preset_name_validation_and_invalid_import() {
    assert_eq!(validate_name("game", "  My Preset  ").unwrap(), "My Preset");
    assert!(validate_name("game", "").is_err());
    assert!(validate_name("game", "Flat").is_err());
    assert!(validate_name("game", "custom").is_err());
    assert!(validate_name("game", "bad\nname").is_err());
    assert!(validate_name("game", &"x".repeat(49)).is_err());
    assert!(validate_name("nope", "Valid").is_err());
    let builtin = coldsteel::sonar::preset_names("game")
        .into_iter()
        .find(|name| *name != "Flat" && *name != "Custom")
        .expect("built-in game presets exist");
    assert!(validate_name("game", builtin).is_err());
    assert!(validate_name("game", &builtin.to_ascii_uppercase()).is_err());

    let dir = TempDir::new("invalid");
    let source = dir.path().join("bad.json");
    fs::write(&source, b"{not json").unwrap();
    assert!(import_library(&dir.path().join("presets.json"), &source, false).is_err());

    // Import validates every entry before saving anything.
    let bad_library = dir.path().join("bad-entry.json");
    fs::write(
        &bad_library,
        br#"{"game":{"Raid":{},"Flat":{}}}"#,
    )
    .unwrap();
    let lib_path = dir.path().join("presets.json");
    assert!(import_library(&lib_path, &bad_library, false).is_err());
    assert!(load(&lib_path).channel("game").unwrap().is_empty());
}
