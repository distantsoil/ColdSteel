//! Integration tests for config state clamping, Sonar FX defaults, and OLED framing.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use coldsteel::config::{
    load_mixer_state, save_mixer_state, update_mixer_state, ChannelTargets, Channels, DialMode,
    MixerState,
};
use coldsteel::oled::{screen_reports, Bitmap, CHUNK_WIDTH, HEIGHT, REPORT_LEN, WIDTH};
use coldsteel::protocol::{CMD_OLED_DRAW, REPORT_ID};
use coldsteel::sonar::{
    default_spatial_azimuth, ChannelFx, EqFilter, FilterType, SonarFx,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "coldsteel-it-core-{name}-{}-{n}",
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

#[test]
fn config_state_load_save_and_clamp() {
    let dir = TempDir::new("config");
    let path = dir.path().join("nested").join("mixer.json");

    assert_eq!(load_mixer_state(&path), MixerState::default());

    let mut state = MixerState {
        target: Some("  speakers  ".into()),
        channels: Channels {
            game: 150,
            chat: -5,
            media: 42,
            aux: 100,
        },
        dial_mode: DialMode::Volume,
        channel_targets: ChannelTargets {
            game: Some("   ".into()),
            chat: Some("  chat-out ".into()),
            media: None,
            aux: Some("aux-out".into()),
        },
        sonar: SonarFx::default(),
        app_routes: Default::default(),
        mic_noise_suppression: true,
    };
    state.app_routes.insert(" firefox ".into(), " media ".into());
    state.app_routes.insert("bad".into(), "nope".into());
    state.app_routes.insert("".into(), "game".into());
    save_mixer_state(&path, &state).unwrap();

    let loaded = load_mixer_state(&path);
    assert_eq!(loaded.target.as_deref(), Some("speakers"));
    assert_eq!(loaded.channel_targets.game, None);
    assert_eq!(loaded.channel_targets.chat.as_deref(), Some("chat-out"));
    assert_eq!(loaded.channel_targets.aux.as_deref(), Some("aux-out"));
    assert_eq!(loaded.channels.game, 100);
    assert_eq!(loaded.channels.chat, 0);
    assert_eq!(loaded.channels.media, 42);
    assert_eq!(loaded.channels.aux, 100);
    assert_eq!(loaded.dial_mode, DialMode::Volume);
    assert!(loaded.mic_noise_suppression);
    assert_eq!(loaded.app_routes.len(), 1);
    assert_eq!(loaded.app_routes.get("firefox").map(String::as_str), Some("media"));
    assert_eq!(
        loaded.resolved_channel_target("chat", Some("fallback")),
        Some("chat-out")
    );
    assert_eq!(
        loaded.resolved_channel_target("media", Some("fallback")),
        Some("speakers")
    );

    let updated = update_mixer_state(&path, |s| {
        s.channels.media = 200;
        s.target = Some("   ".into());
    })
    .unwrap();
    assert_eq!(updated.channels.media, 100);
    assert_eq!(updated.target, None);
    assert_eq!(load_mixer_state(&path).channels.media, 100);

    // Corrupt and legacy inputs fall back safely.
    fs::write(&path, b"{not json").unwrap();
    assert_eq!(load_mixer_state(&path), MixerState::default());
    assert_eq!(MixerState::from_bytes(b"[]"), MixerState::default());
    fs::write(&path, br#"{"channels":{"game":50}}"#).unwrap();
    let legacy = load_mixer_state(&path);
    assert_eq!(legacy.channels.game, 50);
    assert_eq!(legacy.channels.chat, 100);
    assert_eq!(legacy.dial_mode, DialMode::Chatmix);
    assert!(legacy.app_routes.is_empty());
    assert!(!legacy.mic_noise_suppression);
}

#[test]
fn sonar_filter_defaults_and_clamping() {
    assert_eq!(FilterType::default(), FilterType::Peaking);
    let kinds = [
        FilterType::Peaking,
        FilterType::LowShelf,
        FilterType::HighShelf,
        FilterType::LowPass,
        FilterType::HighPass,
        FilterType::Notch,
    ];
    for kind in kinds {
        assert!(!kind.label().is_empty());
        assert!(kind.pipewire_label().starts_with("bq_"));
    }
    let default_filter = EqFilter::default();
    assert!(!default_filter.enabled);
    assert_eq!(default_filter.kind, FilterType::Peaking);
    assert_eq!(default_filter.freq, 1000.0);
    assert!((default_filter.q - 0.7071).abs() < 1e-6);
    assert_eq!(default_filter.gain, 0.0);

    let mut filter = EqFilter {
        enabled: true,
        kind: FilterType::Notch,
        freq: -5.0,
        q: 0.01,
        gain: 50.0,
    };
    filter.clamp();
    assert_eq!((filter.freq, filter.q, filter.gain), (20.0, 0.5, 12.0));
    filter.freq = 1_000_000.0;
    filter.q = 100.0;
    filter.gain = -50.0;
    filter.clamp();
    assert_eq!((filter.freq, filter.q, filter.gain), (20_000.0, 10.0, -12.0));
    filter.freq = f32::NAN;
    filter.q = f32::INFINITY;
    filter.gain = f32::NEG_INFINITY;
    filter.clamp();
    assert_eq!(filter.freq, 1000.0);
    assert!((filter.q - 0.7071).abs() < 1e-6);
    assert_eq!(filter.gain, 0.0);

    let flat = ChannelFx::flat();
    assert_eq!(flat.preset, "Flat");
    assert_eq!(flat.filters.len(), 10);
    assert_eq!(flat.spatial_azimuth, default_spatial_azimuth());
    assert_eq!(flat.filters[0].kind, FilterType::LowShelf);
    assert_eq!(flat.filters[0].freq, 31.0);
    assert_eq!(flat.filters[9].kind, FilterType::HighShelf);
    assert_eq!(flat.filters[9].freq, 16_000.0);
    assert!(flat.filters[1..9].iter().all(|f| f.kind == FilterType::Peaking));
    assert!(flat.filters.iter().all(|f| f.enabled && f.gain == 0.0));

    let mut fx = ChannelFx::flat();
    fx.bass = f32::INFINITY;
    fx.voice = 40.0;
    fx.treble = -40.0;
    fx.spatial_distance = -3.0;
    fx.spatial_immersion = 4.0;
    fx.spatial_azimuth = [f32::NAN, -90.0, 450.0, 720.0, -360.0, 90.0, 270.0];
    fx.preset = "  ".into();
    fx.filters[0].freq = 1.0;
    fx.filters[9].gain = 99.0;
    fx.clamp();
    assert_eq!(fx.bass, 0.0);
    assert_eq!(fx.voice, 12.0);
    assert_eq!(fx.treble, -12.0);
    assert_eq!(fx.spatial_distance, 1.0);
    assert_eq!(fx.spatial_immersion, 1.0);
    assert_eq!(fx.preset, "Custom");
    let defaults = default_spatial_azimuth();
    assert_eq!(fx.spatial_azimuth[0], defaults[0]);
    assert_eq!(fx.spatial_azimuth[1], 270.0);
    assert_eq!(fx.spatial_azimuth[2], 90.0);
    assert_eq!(fx.spatial_azimuth[3], 0.0);
    assert_eq!(fx.spatial_azimuth[4], 0.0);
    assert_eq!(fx.filters[0].freq, 20.0);
    assert_eq!(fx.filters[9].gain, 12.0);

    let mut fx = ChannelFx::flat();
    fx.spatial_distance = 100.0;
    fx.clamp();
    assert_eq!(fx.spatial_distance, 8.0);

    let mut macro_fx = ChannelFx::flat();
    macro_fx.bass = 3.0;
    macro_fx.voice = -2.0;
    macro_fx.treble = 4.0;
    let filters = macro_fx.graph_filters();
    assert_eq!(filters.len(), 13);
    assert_eq!(filters[10].kind, FilterType::LowShelf);
    assert_eq!(filters[10].freq, 100.0);
    assert_eq!(filters[10].gain, 3.0);
    assert_eq!(filters[11].kind, FilterType::Peaking);
    assert_eq!(filters[11].freq, 1500.0);
    assert_eq!(filters[11].gain, -2.0);
    assert_eq!(filters[12].kind, FilterType::HighShelf);
    assert_eq!(filters[12].freq, 8000.0);
    assert_eq!(filters[12].gain, 4.0);

    let mut empty = ChannelFx::flat();
    for filter in &mut empty.filters {
        filter.enabled = false;
    }
    let fallback = empty.graph_filters();
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].kind, FilterType::Peaking);
    assert_eq!(fallback[0].freq, 1000.0);
    assert_eq!(fallback[0].gain, 0.0);

    let mut sonar = SonarFx::default();
    assert!(sonar.get("aux").is_some());
    assert!(sonar.get("nope").is_none());
    sonar.get_mut("mic").unwrap().bass = 99.0;
    sonar.get_mut("game").unwrap().spatial_immersion = -1.0;
    sonar.clamp();
    assert_eq!(sonar.mic.bass, 12.0);
    assert_eq!(sonar.game.spatial_immersion, 0.0);
}

#[test]
fn oled_bitmap_text_and_screen_report_framing() {
    let mut bitmap = Bitmap::new();
    assert_eq!((bitmap.width, bitmap.height), (WIDTH, HEIGHT));
    assert_eq!(bitmap.data.len(), WIDTH * HEIGHT);
    assert_eq!(Bitmap::text_size("", 1), (0, 7));
    assert_eq!(Bitmap::text_size("AB\nC", 2), (22, 30));

    bitmap.set_pixel(0, 0, true);
    bitmap.set_pixel(127, 63, true);
    bitmap.set_pixel(-1, 0, true);
    bitmap.set_pixel(128, 0, true);
    bitmap.set_pixel(0, 64, true);
    assert_eq!(bitmap.get_pixel(0, 0), 1);
    assert_eq!(bitmap.get_pixel(127, 63), 1);
    assert_eq!(bitmap.get_pixel(-1, 0), 0);
    assert_eq!(bitmap.get_pixel(128, 0), 0);
    assert_eq!(bitmap.get_pixel(0, 64), 0);
    bitmap.fill_rect(-2, -2, 4, 4, true);
    assert_eq!(bitmap.get_pixel(1, 1), 1);
    assert_eq!(bitmap.get_pixel(2, 2), 0);
    let mut text = Bitmap::new();
    let (x, y) = text.draw_text(0, 0, "A", 1, true, false);
    assert_eq!((x, y), (6, 0));
    assert!(text.data.iter().any(|&pixel| pixel != 0));

    let reports = screen_reports(&bitmap).unwrap();
    assert_eq!(reports.len(), 2);
    for (index, report) in reports.iter().enumerate() {
        assert_eq!(report.len(), REPORT_LEN);
        assert_eq!(report[0], REPORT_ID);
        assert_eq!(report[1], CMD_OLED_DRAW);
        assert_eq!(report[2], (index * CHUNK_WIDTH) as u8);
        assert_eq!(report[3], 0);
        assert_eq!(report[4], CHUNK_WIDTH as u8);
        assert_eq!(report[5], HEIGHT as u8);
    }

    let mut pixels = Bitmap::new();
    pixels.set_pixel(0, 0, true);
    pixels.set_pixel(0, 63, true);
    pixels.set_pixel(63, 10, true);
    pixels.set_pixel(64, 5, true);
    pixels.set_pixel(127, 63, true);
    let reports = screen_reports(&pixels).unwrap();
    let first = &reports[0];
    assert_ne!(first[6] & 0x01, 0);
    assert_ne!(first[6 + 7] & 0x80, 0);
    assert_ne!(first[6 + 63 * 8 + 1] & 0x04, 0);
    let second = &reports[1];
    assert_eq!(second[6], 0x20);
    assert_ne!(second[6 + 63 * 8 + 7] & 0x80, 0);
    assert_eq!(first[6 + 63 * 8 + 7] & 0x80, 0);

    assert!(screen_reports(&Bitmap::with_size(10, 10)).is_err());
}
