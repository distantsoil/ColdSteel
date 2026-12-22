//! Integration tests for profile save/apply/export/import using only public APIs and temp dirs.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coldsteel::config::{
    load_mixer_state, save_mixer_state, update_mixer_state, ChannelTargets, Channels, DialMode,
    MixerState,
};
use coldsteel::profiles::{
    apply_profile_mixer, apply_profile_with, delete_profile, export_profile, import_profile,
    list_profiles, load_profile, save_profile, slugify, validate_profile, Profile,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "coldsteel-it-profiles-{name}-{}-{n}",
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

fn sample_state() -> MixerState {
    let mut state = MixerState {
        target: None,
        channels: Channels {
            game: 75,
            chat: 60,
            media: 40,
            aux: 90,
        },
        dial_mode: DialMode::Volume,
        channel_targets: ChannelTargets::default(),
        sonar: Default::default(),
        app_routes: Default::default(),
        mic_noise_suppression: true,
    };
    state.app_routes.insert("firefox".into(), "media".into());
    state.sonar.game.bass = 3.5;
    state.sonar.game.spatial = true;
    state.sonar.game.spatial_distance = 2.0;
    state.sonar.game.spatial_immersion = 0.75;
    state.sonar.game.filters[0].gain = -2.5;
    state.sonar.game.filters[1].enabled = false;
    state
}

#[test]
fn profile_save_load_apply_export_import_roundtrip() {
    let dir = TempDir::new("roundtrip");
    let profiles_a = dir.path().join("profiles-a");
    let profiles_b = dir.path().join("profiles-b");
    let state_path = dir.path().join("mixer.json");

    save_mixer_state(&state_path, &sample_state()).unwrap();
    let mut profile = Profile::from_mixer("  Night Mode  ", &sample_state());
    profile.description = "Late night setup".into();
    profile.match_processes = vec![
        "CS2.EXE".into(),
        " cs2.exe ".into(),
        "  Steam_App* ".into(),
    ];

    let slug = save_profile(&profiles_a, &mut profile, false).unwrap();
    assert_eq!(slug, "night-mode");
    assert!(save_profile(&profiles_a, &mut profile, false).is_err());
    save_profile(&profiles_a, &mut profile, true).unwrap();

    let (loaded_slug, loaded) = load_profile(&profiles_a, "Night Mode").unwrap();
    assert_eq!(loaded_slug, "night-mode");
    assert_eq!(loaded.name, "Night Mode");
    assert_eq!(loaded.description, "Late night setup");
    assert_eq!(loaded.match_processes, vec!["cs2.exe", "steam_app*"]);
    assert_eq!(loaded.mixer.channels, sample_state().channels);
    assert_eq!(loaded.mixer.dial_mode, DialMode::Volume);
    assert!(loaded.mixer.mic_noise_suppression.unwrap_or(false));
    assert_eq!(
        loaded
            .mixer
            .app_routes
            .as_ref()
            .and_then(|routes| routes.get("firefox"))
            .map(String::as_str),
        Some("media")
    );
    assert_eq!(loaded.mixer.sonar.game.bass, 3.5);
    assert!(loaded.mixer.sonar.game.spatial);
    assert_eq!(loaded.mixer.sonar.game.spatial_distance, 2.0);
    assert_eq!(loaded.mixer.sonar.game.spatial_immersion, 0.75);
    assert_eq!(loaded.mixer.sonar.game.filters[0].gain, -2.5);
    assert!(!loaded.mixer.sonar.game.filters[1].enabled);

    let exported = export_profile(&profiles_a, "night-mode").unwrap();
    let export_path = dir.path().join("night-mode.json");
    fs::write(&export_path, exported).unwrap();
    assert_eq!(import_profile(&profiles_b, &export_path, None, false).unwrap(), "night-mode");
    assert!(import_profile(&profiles_b, &export_path, None, false).is_err());
    assert_eq!(
        import_profile(&profiles_b, &export_path, Some("Imported Setup"), true).unwrap(),
        "imported-setup"
    );
    let (_, imported) = load_profile(&profiles_b, "imported-setup").unwrap();
    assert_eq!(imported.name, "Imported Setup");
    assert_eq!(imported.mixer.channels, loaded.mixer.channels);
    assert_eq!(imported.mixer.sonar, loaded.mixer.sonar);

    let mut listed = list_profiles(&profiles_b);
    listed.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        listed.iter().map(|(slug, _)| slug.as_str()).collect::<Vec<_>>(),
        vec!["imported-setup", "night-mode"]
    );

    // Applying overwrites mixer state with the profile's mixer snapshot.
    update_mixer_state(&state_path, |state| {
        state.channels = Channels::default();
        state.sonar.game.spatial = false;
        state.mic_noise_suppression = false;
    })
    .unwrap();
    let applied = apply_profile_mixer(&state_path, &loaded).unwrap();
    assert_eq!(applied.channels, loaded.mixer.channels);
    assert_eq!(applied.sonar, loaded.mixer.sonar);
    assert_eq!(applied.dial_mode, DialMode::Volume);
    assert!(applied.mic_noise_suppression);
    assert_eq!(applied.app_routes.get("firefox").map(String::as_str), Some("media"));
    let on_disk = load_mixer_state(&state_path);
    assert_eq!(on_disk.channels, loaded.mixer.channels);
    assert_eq!(on_disk.sonar, loaded.mixer.sonar);

    // Device-empty profiles apply without opening HID.
    update_mixer_state(&state_path, |state| state.channels.game = 5).unwrap();
    let result = apply_profile_with(&state_path, &loaded, None).unwrap();
    assert!(result.warning.is_none());
    assert_eq!(result.state.channels.game, 75);
    assert_eq!(load_mixer_state(&state_path).channels.game, 75);

    delete_profile(&profiles_b, "imported-setup").unwrap();
    assert!(load_profile(&profiles_b, "imported-setup").is_err());
}

#[test]
fn profile_validation_rejects_unsafe_and_out_of_range_fields() {
    assert_eq!(slugify("Night Mode").unwrap(), "night-mode");
    assert!(slugify("   ").is_err());
    assert!(slugify(&"a".repeat(65)).is_err());

    let mut profile = Profile::from_mixer("Valid", &sample_state());
    validate_profile(&mut profile).unwrap();

    let mut bad_schema = profile.clone();
    bad_schema.schema = 99;
    assert!(validate_profile(&mut bad_schema).is_err());

    let mut bad_name = profile.clone();
    bad_name.name = "bad\nname".into();
    assert!(validate_profile(&mut bad_name).is_err());

    let mut bad_match = profile.clone();
    bad_match.match_processes = vec!["../evil".into()];
    assert!(validate_profile(&mut bad_match).is_err());

    let mut bad_channel = profile.clone();
    bad_channel.mixer.channels.game = 101;
    assert!(validate_profile(&mut bad_channel).is_err());

    let mut feedback_sink = profile.clone();
    feedback_sink.mixer.target = Some("coldsteel_game".into());
    assert!(validate_profile(&mut feedback_sink).is_err());

    let mut newline_sink = profile.clone();
    newline_sink.mixer.channel_targets.media = Some("alsa_output\nbad".into());
    assert!(validate_profile(&mut newline_sink).is_err());

    let mut bad_route = profile.clone();
    bad_route
        .mixer
        .app_routes
        .get_or_insert_with(Default::default)
        .insert("firefox".into(), "nope".into());
    assert!(validate_profile(&mut bad_route).is_err());

    let mut bad_device = profile.clone();
    bad_device.device.noise_control = Some("loud".into());
    assert!(validate_profile(&mut bad_device).is_err());
    bad_device.device.noise_control = Some("off".into());
    bad_device.device.mic_gain = Some(0);
    assert!(validate_profile(&mut bad_device).is_err());
    bad_device.device.mic_gain = Some(5);
    bad_device.device.eq_bands = Some(vec![0.0; 9]);
    assert!(validate_profile(&mut bad_device).is_err());
    bad_device.device.eq_bands = Some(vec![0.0; 10]);
    validate_profile(&mut bad_device).unwrap();

    let dir = TempDir::new("invalid");
    let source = dir.path().join("bad.json");
    fs::write(&source, b"{not json").unwrap();
    assert!(import_profile(&dir.path().join("profiles"), &source, None, false).is_err());
}
