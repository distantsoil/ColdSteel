//! PipeWire mixer graph and the ChatMix/output-volume dial daemon. On Windows
//! and macOS the same daemon drives per-app volumes through `native::AppMixer`.

#[cfg(any(target_os = "linux", test))]
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{
    config_dir, load_mixer_state, mixer_state_path, update_mixer_state, DialMode, MixerState,
    CHANNELS,
};
use crate::device::{ArctisNovaPro, DeviceReadings};
#[cfg(target_os = "linux")]
use crate::fsutil::find_in_path;
pub use crate::fsutil::now_ms;
use crate::fsutil::{open_lock_file, write_atomic};
#[cfg(target_os = "linux")]
use crate::native::{move_stream, pactl_json, run_ok, sink_index_map};
pub use crate::native::{
    get_default_sink, get_default_source, get_sink_volume, get_source_volume,
    list_playback_streams, list_sinks, list_sources, set_default_sink, set_default_source,
    set_sink_volume, set_source_volume,
};
use crate::profiles::ProfileWatcher;
use crate::protocol::{AudioSettings, DeviceStatus, Event, UxSettings};
use crate::sonar::ChannelFx;

pub const LABELS: [(&str, &str); 4] = [
    ("game", "ColdSteel Game"),
    ("chat", "ColdSteel Chat"),
    ("media", "ColdSteel Media"),
    ("aux", "ColdSteel Aux"),
];
pub const SINK_NAMES: [(&str, &str); 4] = [
    ("game", "coldsteel_game"),
    ("chat", "coldsteel_chat"),
    ("media", "coldsteel_media"),
    ("aux", "coldsteel_aux"),
];
pub const OUT_NAMES: [(&str, &str); 4] = [
    ("game", "coldsteel_game_out"),
    ("chat", "coldsteel_chat_out"),
    ("media", "coldsteel_media_out"),
    ("aux", "coldsteel_aux_out"),
];

pub const NO_OUTPUTS: &str = if cfg!(target_os = "linux") {
    "pactl found no output sinks; is PipeWire running?"
} else {
    "no audio output device found"
};

/// EQ, spatial audio, noise suppression and per-channel outputs need PipeWire.
pub const HAS_EFFECTS: bool = cfg!(target_os = "linux");
pub const NO_EFFECTS: &str = "Channel EQ, spatial audio, microphone effects and per-channel outputs need the Linux mixer. Headset EQ on the Engine page works here.";

const DIAL_MIN_INTERVAL: Duration = Duration::from_millis(60);
const STREAM_SCAN: Duration = Duration::from_millis(500);
const DEVICE_RETRY: Duration = Duration::from_secs(2);
const REPORTING_REASSERT: Duration = Duration::from_secs(2);
const DEVICE_CACHE_INTERVAL: Duration = Duration::from_millis(1000);
const DEVICE_CACHE_TIMEOUT_MS: u32 = 800;
const SETUP_SCAN: Duration = Duration::from_secs(5);
#[cfg_attr(not(unix), allow(dead_code))]
const TICK: Duration = Duration::from_millis(50);

const RNNOISE_LADSPA_FILE: &str = "librnnoise_ladspa.so";
const RNNOISE_LADSPA_PATHS: [&str; 5] = [
    "/usr/lib64/ladspa/librnnoise_ladspa.so",
    "/usr/lib/ladspa/librnnoise_ladspa.so",
    "/usr/lib/librnnoise_ladspa.so",
    "/usr/lib/x86_64-linux-gnu/librnnoise_ladspa.so",
    "/usr/lib/aarch64-linux-gnu/librnnoise_ladspa.so",
];

fn rnnoise_ladspa_paths_available(paths: &[&str]) -> bool {
    paths.iter().any(|path| Path::new(path).is_file())
}

pub fn rnnoise_ladspa_available() -> bool {
    if let Some(ladspa_path) = std::env::var_os("LADSPA_PATH") {
        let text = ladspa_path.to_string_lossy();
        if !text.is_empty() {
            return text
                .split(':')
                .filter(|entry| !entry.is_empty())
                .any(|dir| Path::new(dir).join(RNNOISE_LADSPA_FILE).is_file());
        }
        // Empty LADSPA_PATH means "use PipeWire's default search dirs".
    }
    rnnoise_ladspa_paths_available(&RNNOISE_LADSPA_PATHS)
}

pub fn label(channel: &str) -> &'static str {
    LABELS
        .iter()
        .find(|(name, _)| *name == channel)
        .map(|(_, label)| *label)
        .unwrap_or("ColdSteel")
}

pub fn sink_name(channel: &str) -> String {
    SINK_NAMES
        .iter()
        .find(|(name, _)| *name == channel)
        .map(|(_, value)| (*value).to_string())
        .unwrap_or_default()
}

pub fn out_name(channel: &str) -> String {
    OUT_NAMES
        .iter()
        .find(|(name, _)| *name == channel)
        .map(|(_, value)| (*value).to_string())
        .unwrap_or_default()
}

// ------------------------------------------------------------- pure logic

pub fn clamp_balance(balance: i32) -> i32 {
    balance.clamp(-100, 100)
}

/// Balance -100 (all game) .. +100 (all chat); centre is both 100.
pub fn levels_for_balance(balance: i32) -> (u8, u8) {
    let b = clamp_balance(balance);
    if b <= 0 {
        (100, (100 + b) as u8)
    } else {
        ((100 - b) as u8, 100)
    }
}

pub fn balance_from_levels(game: u8, chat: u8) -> i32 {
    let g = game.min(100) as i32;
    let c = chat.min(100) as i32;
    if g >= c {
        (c - 100).clamp(-100, 0)
    } else {
        (100 - g).clamp(0, 100)
    }
}

/// Dial volume events carry attenuation: 0 = full, 56 = mute (0..56).
pub fn volume_percent_from_attenuation(raw: u8) -> u8 {
    let attenuation = raw.min(56) as u32;
    (((56 - attenuation) * 100 + 28) / 56) as u8
}

/// Inverse of [`volume_percent_from_attenuation`] for a 0..100 UI slider.
pub fn attenuation_from_volume_percent(percent: u8) -> u8 {
    let percent = percent.min(100) as u32;
    (((100 - percent) * 56 + 50) / 100) as u8
}

pub fn parse_dial_mode(value: &str) -> Result<DialMode, String> {
    match value {
        "chatmix" => Ok(DialMode::Chatmix),
        "volume" | "output" => Ok(DialMode::Volume),
        _ => Err("dial mode must be chatmix or volume".into()),
    }
}

pub fn dial_mode_name(mode: DialMode) -> &'static str {
    match mode {
        DialMode::Chatmix => "chatmix",
        DialMode::Volume => "volume",
    }
}

#[cfg(windows)]
use crate::native::dial_available;

#[cfg(not(windows))]
fn dial_available() -> bool {
    true
}

fn valid_sink_name(target: &str) -> bool {
    !target.is_empty()
        && !target.starts_with("coldsteel_")
        && !target
            .chars()
            .any(|c| c == '\n' || c == '\r' || c == '"' || c == '\\')
}

fn render_eq_graph(fx: &ChannelFx) -> String {
    let filters = fx.graph_filters();
    let mut nodes = String::from(
        "          { type = builtin label = copy name = inL }\n\
           { type = builtin label = copy name = inR }\n",
    );
    let mut links = String::new();
    for (i, filter) in filters.iter().enumerate() {
        let label = filter.kind.pipewire_label();
        nodes.push_str(&format!(
            "          {{ type = builtin label = {label} name = f{i}L control = {{ Freq = {freq:.2} Q = {q:.3} Gain = {gain:.2} }} }}\n\
             \x20         {{ type = builtin label = {label} name = f{i}R control = {{ Freq = {freq:.2} Q = {q:.3} Gain = {gain:.2} }} }}\n",
            freq = filter.freq,
            q = filter.q,
            gain = filter.gain,
        ));
        if i == 0 {
            links.push_str("          { output = \"inL:Out\" input = \"f0L:In\" }\n");
            links.push_str("          { output = \"inR:Out\" input = \"f0R:In\" }\n");
        } else {
            let prev = i - 1;
            links.push_str(&format!(
                "          {{ output = \"f{prev}L:Out\" input = \"f{i}L:In\" }}\n\
                 \x20         {{ output = \"f{prev}R:Out\" input = \"f{i}R:In\" }}\n"
            ));
        }
    }
    let last = filters.len() - 1;
    let outputs = format!("\"f{last}L:Out\" \"f{last}R:Out\"");
    format!(
        "        filter.graph = {{\n\
         \x20       nodes = [\n\
         {nodes}\
         \x20       ]\n\
         \x20       links = [\n\
         {links}\
         \x20       ]\n\
         \x20       inputs = [ \"inL:In\" \"inR:In\" ]\n\
         \x20       outputs = [ {outputs} ]\n\
         \x20     }}\n"
    )
}

fn wants_surround(channel: &str, fx: &ChannelFx) -> bool {
    fx.spatial && matches!(channel, "game" | "media" | "aux")
}

fn valid_hrtf_path(path: &str) -> bool {
    !path.is_empty()
        && !path
            .chars()
            .any(|c| c == '\n' || c == '\r' || c == '"' || c == '\\')
}

pub fn find_hrtf_path() -> Option<String> {
    if let Ok(path) = std::env::var("COLDSTEEL_HRTF") {
        if Path::new(&path).is_file() && valid_hrtf_path(&path) {
            return Some(path);
        }
    }
    let local = config_dir().join("hrtf.sofa");
    if local.is_file() {
        let path = local.to_string_lossy().into_owned();
        if valid_hrtf_path(&path) {
            return Some(path);
        }
    }
    for path in [
        "/usr/share/libmysofa/default.sofa",
        "/usr/share/libmysofa/MIT_KEMAR_normal_pinna.sofa",
        "/usr/share/mysofa/default.sofa",
    ] {
        if Path::new(path).is_file() {
            return Some(path.into());
        }
    }
    None
}

fn render_spatial_graph(fx: &ChannelFx, sofa: &str) -> Result<String, String> {
    if !valid_hrtf_path(sofa) {
        return Err("invalid HRTF SOFA path".into());
    }
    let radius = fx.spatial_distance;
    let immersion = fx.spatial_immersion;
    // Stereo clients are upmixed by PipeWire before they reach this 7.1 sink.
    // Keep discrete surround channels intact and only spatialize what arrived.
    let side_hrtf = 0.45 + 0.55 * immersion;
    let rear_hrtf = 0.35 + 0.65 * immersion;
    let speakers = [
        ("FL", fx.spatial_azimuth[0]),
        ("FR", fx.spatial_azimuth[1]),
        ("FC", fx.spatial_azimuth[2]),
        ("RL", fx.spatial_azimuth[3]),
        ("RR", fx.spatial_azimuth[4]),
        ("SL", fx.spatial_azimuth[5]),
        ("SR", fx.spatial_azimuth[6]),
    ];
    let mut nodes = String::from(
        "          { type = builtin name = inFL label = copy }\n\
         \x20         { type = builtin name = inFR label = copy }\n\
         \x20         { type = builtin name = inFC label = copy }\n\
         \x20         { type = builtin name = inLFE label = copy }\n\
         \x20         { type = builtin name = inRL label = copy }\n\
         \x20         { type = builtin name = inRR label = copy }\n\
         \x20         { type = builtin name = inSL label = copy }\n\
         \x20         { type = builtin name = inSR label = copy }\n",
    );
    for (name, azimuth) in speakers {
        nodes.push_str(&format!(
            "          {{ type = sofa name = sofa_{name} label = spatializer config = {{ filename = \"{sofa}\" }} control = {{ \"Azimuth\" = {azimuth:.1} \"Elevation\" = 0 \"Radius\" = {radius:.2} }} }}\n"
        ));
    }
    nodes.push_str("          { type = builtin name = copyLFE label = copy }\n");
    nodes.push_str(&format!(
        "          {{ type = builtin name = mixerL label = mixer control = {{ \"Gain 1\" = 1.0 \"Gain 2\" = 1.0 \"Gain 3\" = 1.0 \"Gain 4\" = {side_hrtf:.3} \"Gain 5\" = {side_hrtf:.3} \"Gain 6\" = {rear_hrtf:.3} \"Gain 7\" = {rear_hrtf:.3} \"Gain 8\" = 0.5 }} }}\n\
         \x20         {{ type = builtin name = mixerR label = mixer control = {{ \"Gain 1\" = 1.0 \"Gain 2\" = 1.0 \"Gain 3\" = 1.0 \"Gain 4\" = {side_hrtf:.3} \"Gain 5\" = {side_hrtf:.3} \"Gain 6\" = {rear_hrtf:.3} \"Gain 7\" = {rear_hrtf:.3} \"Gain 8\" = 0.5 }} }}\n"
    ));
    let mut links = String::from(
        "          { output = \"inFL:Out\" input = \"sofa_FL:In\" }\n\
         \x20         { output = \"inFR:Out\" input = \"sofa_FR:In\" }\n\
         \x20         { output = \"inFC:Out\" input = \"sofa_FC:In\" }\n\
         \x20         { output = \"inLFE:Out\" input = \"copyLFE:In\" }\n\
         \x20         { output = \"inRL:Out\" input = \"sofa_RL:In\" }\n\
         \x20         { output = \"inRR:Out\" input = \"sofa_RR:In\" }\n\
         \x20         { output = \"inSL:Out\" input = \"sofa_SL:In\" }\n\
         \x20         { output = \"inSR:Out\" input = \"sofa_SR:In\" }\n\
         \x20         { output = \"sofa_FL:Out L\" input = \"mixerL:In 1\" }\n\
         \x20         { output = \"sofa_FR:Out L\" input = \"mixerL:In 2\" }\n\
         \x20         { output = \"sofa_FC:Out L\" input = \"mixerL:In 3\" }\n\
         \x20         { output = \"sofa_SL:Out L\" input = \"mixerL:In 4\" }\n\
         \x20         { output = \"sofa_SR:Out L\" input = \"mixerL:In 5\" }\n\
         \x20         { output = \"sofa_RL:Out L\" input = \"mixerL:In 6\" }\n\
         \x20         { output = \"sofa_RR:Out L\" input = \"mixerL:In 7\" }\n\
         \x20         { output = \"copyLFE:Out\" input = \"mixerL:In 8\" }\n\
         \x20         { output = \"sofa_FL:Out R\" input = \"mixerR:In 1\" }\n\
         \x20         { output = \"sofa_FR:Out R\" input = \"mixerR:In 2\" }\n\
         \x20         { output = \"sofa_FC:Out R\" input = \"mixerR:In 3\" }\n\
         \x20         { output = \"sofa_SL:Out R\" input = \"mixerR:In 4\" }\n\
         \x20         { output = \"sofa_SR:Out R\" input = \"mixerR:In 5\" }\n\
         \x20         { output = \"sofa_RL:Out R\" input = \"mixerR:In 6\" }\n\
         \x20         { output = \"sofa_RR:Out R\" input = \"mixerR:In 7\" }\n\
         \x20         { output = \"copyLFE:Out\" input = \"mixerR:In 8\" }\n",
    );
    let filters = fx.graph_filters();
    nodes.push_str(
        "          { type = builtin label = copy name = inL }\n\
         \x20         { type = builtin label = copy name = inR }\n",
    );
    links.push_str("          { output = \"mixerL:Out\" input = \"inL:In\" }\n");
    links.push_str("          { output = \"mixerR:Out\" input = \"inR:In\" }\n");
    for (i, filter) in filters.iter().enumerate() {
        let label = filter.kind.pipewire_label();
        nodes.push_str(&format!(
            "          {{ type = builtin label = {label} name = f{i}L control = {{ Freq = {freq:.2} Q = {q:.3} Gain = {gain:.2} }} }}\n\
             \x20         {{ type = builtin label = {label} name = f{i}R control = {{ Freq = {freq:.2} Q = {q:.3} Gain = {gain:.2} }} }}\n",
            freq = filter.freq,
            q = filter.q,
            gain = filter.gain,
        ));
        if i == 0 {
            links.push_str("          { output = \"inL:Out\" input = \"f0L:In\" }\n");
            links.push_str("          { output = \"inR:Out\" input = \"f0R:In\" }\n");
        } else {
            let prev = i - 1;
            links.push_str(&format!(
                "          {{ output = \"f{prev}L:Out\" input = \"f{i}L:In\" }}\n\
                 \x20         {{ output = \"f{prev}R:Out\" input = \"f{i}R:In\" }}\n"
            ));
        }
    }
    let last = filters.len() - 1;
    Ok(format!(
        "        filter.graph = {{\n\
         \x20       nodes = [\n\
         {nodes}\
         \x20       ]\n\
         \x20       links = [\n\
         {links}\
         \x20       ]\n\
         \x20       inputs = [ \"inFL:In\" \"inFR:In\" \"inFC:In\" \"inLFE:In\" \"inRL:In\" \"inRR:In\" \"inSL:In\" \"inSR:In\" ]\n\
         \x20       outputs = [ \"f{last}L:Out\" \"f{last}R:Out\" ]\n\
         \x20     }}\n"
    ))
}

fn render_mic_graph(fx: &ChannelFx, suppression: bool, rnnoise: bool) -> String {
    let filters = fx.graph_filters();
    let noise_suppression = suppression && rnnoise;
    let mut nodes = String::from("          { type = builtin label = copy name = in }\n");
    if noise_suppression {
        nodes.push_str(
            "          { type = ladspa name = ns plugin = \"librnnoise_ladspa\" label = noise_suppressor_mono control = { \"VAD Threshold (%)\" = 50.0 } }\n",
        );
    }
    let mut links = String::new();
    if noise_suppression {
        links.push_str("          { output = \"in:Out\" input = \"ns:Input\" }\n");
    }
    for (i, filter) in filters.iter().enumerate() {
        let label = filter.kind.pipewire_label();
        nodes.push_str(&format!(
            "          {{ type = builtin label = {label} name = f{i} control = {{ Freq = {freq:.2} Q = {q:.3} Gain = {gain:.2} }} }}\n",
            freq = filter.freq,
            q = filter.q,
            gain = filter.gain,
        ));
        if i == 0 {
            if noise_suppression {
                links.push_str("          { output = \"ns:Output\" input = \"f0:In\" }\n");
            } else {
                links.push_str("          { output = \"in:Out\" input = \"f0:In\" }\n");
            }
        } else {
            let prev = i - 1;
            links.push_str(&format!(
                "          {{ output = \"f{prev}:Out\" input = \"f{i}:In\" }}\n"
            ));
        }
    }
    let output = if let Some(last) = filters.len().checked_sub(1) {
        format!("\"f{last}:Out\"")
    } else if noise_suppression {
        "\"ns:Output\"".to_string()
    } else {
        "\"in:Out\"".to_string()
    };
    format!(
        "        filter.graph = {{\n\
         \x20       nodes = [\n\
         {nodes}\
         \x20       ]\n\
         \x20       links = [\n\
         {links}\
         \x20       ]\n\
         \x20       inputs = [ \"in:In\" ]\n\
         \x20       outputs = [ {output} ]\n\
         \x20     }}\n"
    )
}

fn mic_rate_props(suppression: bool, rnnoise: bool) -> &'static str {
    if suppression && rnnoise {
        " audio.rate = 48000"
    } else {
        ""
    }
}

/// Per-channel playback targets and Sonar EQ for the private PipeWire graph.
#[derive(Debug, Clone)]
pub struct GraphSpec {
    pub targets: [String; 4],
    pub fx: [ChannelFx; 4],
    pub mic_source: Option<String>,
    pub mic_fx: ChannelFx,
    pub mic_suppression: bool,
    pub sofa_path: Option<String>,
}

impl GraphSpec {
    pub fn from_state(state: &MixerState, fallback: &str) -> Result<Self, String> {
        let mut targets = Vec::new();
        let mut fx = Vec::new();
        for channel in CHANNELS {
            let target = state
                .resolved_channel_target(channel, Some(fallback))
                .unwrap_or(fallback)
                .to_string();
            if !valid_sink_name(&target) {
                return Err("invalid PipeWire target sink name".into());
            }
            targets.push(target);
            let mut channel_fx = state
                .sonar
                .get(channel)
                .cloned()
                .unwrap_or_else(ChannelFx::flat);
            channel_fx.clamp();
            fx.push(channel_fx);
        }
        let mut mic_fx = state.sonar.mic.clone();
        mic_fx.clamp();
        Ok(Self {
            targets: targets.try_into().unwrap(),
            fx: fx.try_into().unwrap(),
            mic_source: None,
            mic_fx,
            mic_suppression: state.mic_noise_suppression,
            sofa_path: None,
        })
    }

    pub fn uniform(target: &str) -> Result<Self, String> {
        if !valid_sink_name(target) {
            return Err("invalid PipeWire target sink name".into());
        }
        Ok(Self {
            targets: [
                target.to_string(),
                target.to_string(),
                target.to_string(),
                target.to_string(),
            ],
            fx: [
                ChannelFx::flat(),
                ChannelFx::flat(),
                ChannelFx::flat(),
                ChannelFx::flat(),
            ],
            mic_source: None,
            mic_fx: ChannelFx::flat(),
            mic_suppression: false,
            sofa_path: None,
        })
    }
}

pub fn render_pipewire_config(target: &str) -> Result<String, String> {
    render_graph(&GraphSpec::uniform(target)?)
}

/// `node.linger` keeps channels alive while their device is briefly gone;
/// otherwise a replug between two setup scans would lose them for good.
pub fn render_graph(spec: &GraphSpec) -> Result<String, String> {
    let mut blocks = String::new();
    for (i, channel) in CHANNELS.iter().enumerate() {
        let target = &spec.targets[i];
        if !valid_sink_name(target) {
            return Err("invalid PipeWire target sink name".into());
        }
        let sink = sink_name(channel);
        let out = out_name(channel);
        let name = label(channel);
        let surround = wants_surround(channel, &spec.fx[i]) && spec.sofa_path.is_some();
        let graph = if surround {
            render_spatial_graph(&spec.fx[i], spec.sofa_path.as_deref().unwrap())?
        } else {
            render_eq_graph(&spec.fx[i])
        };
        let (capture_audio, playback_audio) = if surround {
            (
                "audio.channels = 8 audio.position = [ FL FR FC LFE RL RR SL SR ]",
                "audio.channels = 2 audio.position = [ FL FR ]",
            )
        } else {
            (
                "audio.channels = 2 audio.position = [ FL FR ]",
                "audio.channels = 2 audio.position = [ FL FR ]",
            )
        };
        blocks.push_str(&format!(
            "  {{ name = libpipewire-module-filter-chain\n\
             \x20   args = {{\n\
             \x20     node.description = \"{name}\"\n\
             \x20     media.name = \"{name}\"\n\
             {graph}\
             \x20     capture.props = {{ node.name = \"{sink}\" node.description = \"{name}\" media.class = Audio/Sink {capture_audio} }}\n\
             \x20     playback.props = {{ node.name = \"{out}\" node.passive = true node.dont-fallback = true node.linger = true stream.dont-remix = true target.object = \"{target}\" {playback_audio} }}\n\
             \x20   }}\n\
             \x20 }}\n"
        ));
    }
    if let Some(mic) = &spec.mic_source {
        if !valid_sink_name(mic) {
            return Err("invalid PipeWire microphone source name".into());
        }
        let rnnoise = rnnoise_ladspa_available();
        let graph = render_mic_graph(&spec.mic_fx, spec.mic_suppression, rnnoise);
        let rate = mic_rate_props(spec.mic_suppression, rnnoise);
        blocks.push_str(&format!(
            "  {{ name = libpipewire-module-filter-chain\n\
             \x20   args = {{\n\
             \x20     node.description = \"ColdSteel Mic\"\n\
             \x20     media.name = \"ColdSteel Mic\"\n\
             {graph}\
             \x20     audio.channels = 1\n\
             \x20     audio.position = [ MONO ]\n\
             \x20     capture.props = {{ node.name = \"coldsteel_mic_cap\" node.passive = true node.dont-fallback = true node.linger = true target.object = \"{mic}\"{rate} }}\n\
             \x20     playback.props = {{ node.name = \"coldsteel_mic\" media.class = Audio/Source{rate} }}\n\
             \x20   }}\n\
             \x20 }}\n"
        ));
    }
    Ok(format!(
        "# Generated by ColdSteel. Change mixer state with `coldsteel mix`, not here.\n\
context.properties = {{ log.level = 2 }}\n\
context.spa-libs = {{\n\
  audio.convert.* = audioconvert/libspa-audioconvert\n\
  support.*       = support/libspa-support\n\
  filter.graph.plugin.builtin = filter-graph/libspa-filter-graph-plugin-builtin\n\
  filter.graph.plugin.ladspa = filter-graph/libspa-filter-graph-plugin-ladspa\n\
  filter.graph.plugin.sofa = filter-graph/libspa-filter-graph-plugin-sofa\n\
  filter.graph = filter-graph/libspa-filter-graph\n\
}}\n\
context.modules = [\n\
  {{ name = libpipewire-module-rt flags = [ ifexists nofail ] }}\n\
  {{ name = libpipewire-module-protocol-native }}\n\
  {{ name = libpipewire-module-client-node }}\n\
  {{ name = libpipewire-module-adapter }}\n\
{blocks}]\n"
    ))
}

// -------------------------------------------------------- host commands

/// Windows and macOS name devices for people, e.g. "Speakers (Arctis Nova Pro)".
fn is_arctis_device_name(name: &str) -> bool {
    cfg!(not(target_os = "linux")) && name.contains("Arctis ")
}

pub fn is_arctis_sink(name: &str) -> bool {
    is_arctis_device_name(name)
        || (name.starts_with("alsa_output.")
            && !name.ends_with(".monitor")
            && (name.contains("SteelSeries_Arctis") || name.contains("Arctis_")))
}

pub fn is_coldsteel_sink(name: &str) -> bool {
    name.starts_with("coldsteel_")
}

/// Sinks the mixer may target (never our own loopback sinks).
pub fn selectable_sinks() -> Result<Vec<String>, String> {
    Ok(list_sinks()?
        .into_iter()
        .filter(|name| !is_coldsteel_sink(name))
        .collect())
}

/// Treat saved outputs that are unplugged as unset until they return, so
/// channels play somewhere audible instead of waiting for a missing device.
fn with_available_targets(state: &MixerState, sinks: &[String]) -> MixerState {
    let mut state = state.clone();
    let targets = &mut state.channel_targets;
    for slot in [
        &mut state.target,
        &mut targets.game,
        &mut targets.chat,
        &mut targets.media,
        &mut targets.aux,
    ] {
        slot.take_if(|target| !sinks.contains(target));
    }
    state
}

/// The state with only plugged-in outputs, and its main output: the saved one,
/// then what the daemon is using, then what it would pick when it starts.
pub fn effective_outputs(state: &MixerState) -> Result<(MixerState, Option<String>), String> {
    let sinks = selectable_sinks()?;
    let state = with_available_targets(state, &sinks);
    let target = state
        .target
        .clone()
        .or_else(|| {
            output_in_use(&output_in_use_path(&device_cache_path()))
                .filter(|output| sinks.contains(output))
        })
        .or_else(|| pick_output_sink(&sinks, get_default_sink().as_deref()));
    Ok((state, target))
}

/// Holds the daemon's pid and its main output, next to the device cache.
fn output_in_use_path(cache_path: &Path) -> PathBuf {
    cache_path.with_file_name("mixer-output")
}

fn output_in_use(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let (pid, output) = text.split_once('\n')?;
    cache_owner_alive(pid.parse().ok()?).then(|| output.to_string())
}

pub fn pick_output_sink(sinks: &[String], default: Option<&str>) -> Option<String> {
    if let Some(arctis) = sinks.iter().find(|name| is_arctis_sink(name)) {
        return Some(arctis.clone());
    }
    if let Some(default) = default {
        if !is_coldsteel_sink(default) && sinks.iter().any(|name| name == default) {
            return Some(default.to_string());
        }
    }
    sinks.first().cloned()
}

/// Auto-target resolution that does not drift after `coldsteel_game` becomes
/// the default sink: prefer a plugged-in Arctis sink, then the currently used
/// target while it still exists, then normal default/first-sink fallback.
pub fn pick_sticky_output_sink(
    hardware: Option<&str>,
    current: Option<&str>,
    sinks: &[String],
    default: Option<&str>,
) -> Option<String> {
    if let Some(hardware) = hardware {
        if sinks.iter().any(|name| name == hardware) {
            return Some(hardware.to_string());
        }
    }
    if let Some(current) = current {
        if !is_coldsteel_sink(current) && sinks.iter().any(|name| name == current) {
            return Some(current.to_string());
        }
    }
    pick_output_sink(sinks, default)
}

#[cfg(target_os = "linux")]
pub fn node_ids(names: &[&str]) -> Result<HashMap<String, u32>, String> {
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let dump = run_ok(&["pw-dump"])?;
    let objects: Value =
        serde_json::from_str(&dump).map_err(|_| "pw-dump returned invalid JSON".to_string())?;
    let mut found = HashMap::new();
    if let Some(array) = objects.as_array() {
        for obj in array {
            let name = obj["info"]["props"]["node.name"].as_str();
            let id = obj["id"].as_u64();
            if let (Some(name), Some(id)) = (name, id) {
                if names.contains(&name) {
                    found.insert(name.to_string(), id as u32);
                }
            }
        }
    }
    Ok(found)
}

#[cfg(target_os = "linux")]
pub fn set_node_volume(node_id: u32, percent: u8) -> Result<(), String> {
    let value = percent.min(100) as f32 / 100.0;
    run_ok(&["wpctl", "set-volume", &node_id.to_string(), &format!("{value:.2}")])
        .map(|_| ())
}

pub fn parse_pactl_percent(text: &str) -> Option<u8> {
    text.split_whitespace().find_map(|token| {
        token
            .strip_suffix('%')
            .and_then(|n| n.parse::<u16>().ok())
            .map(|n| n.min(100) as u8)
    })
}

pub fn is_monitor_source(name: &str) -> bool {
    name.ends_with(".monitor")
}

pub fn is_arctis_source(name: &str) -> bool {
    is_arctis_device_name(name)
        || (name.starts_with("alsa_input.")
            && (name.contains("SteelSeries_Arctis") || name.contains("Arctis_")))
}

/// A real system default is also how the GUI selects a microphone.
pub fn pick_input_source(sources: &[String], default: Option<&str>) -> Option<String> {
    pick_sticky_input_source(None, None, sources, default)
}

/// Once coldsteel_mic is the default, keep its physical input until it disappears.
pub fn pick_sticky_input_source(
    hardware: Option<&str>,
    current: Option<&str>,
    sources: &[String],
    default: Option<&str>,
) -> Option<String> {
    input_source(sources, default, current, hardware).map(str::to_owned)
}

fn input_source<'a>(
    sources: &'a [String],
    default: Option<&str>,
    current: Option<&str>,
    hardware: Option<&str>,
) -> Option<&'a str> {
    let mut real = sources
        .iter()
        .map(String::as_str)
        .filter(|name| !is_monitor_source(name) && valid_sink_name(name));
    [default, current, hardware]
        .into_iter()
        .flatten()
        .find_map(|candidate| real.clone().find(|name| *name == candidate))
        .or_else(|| real.clone().find(|name| is_arctis_source(name)))
        .or_else(|| real.next())
}

#[cfg(target_os = "linux")]
fn mic_restore_command<'a>(sources: &'a [String], current: Option<&str>) -> [&'a str; 3] {
    match input_source(sources, None, current, None) {
        Some(source) => ["pactl", "set-default-source", source],
        // WirePlumber settings ID 1 clears only Audio/Source, not sink or video.
        None => ["wpctl", "clear-default", "1"],
    }
}

pub fn detect_input_source() -> Result<Option<String>, String> {
    let sources = list_sources()?;
    Ok(pick_input_source(&sources, get_default_source().as_deref()))
}

pub fn detect_hardware_source() -> Result<Option<String>, String> {
    Ok(list_sources()?.into_iter().find(|name| is_arctis_source(name)))
}

pub fn channel_for_sink(name: &str) -> Option<&'static str> {
    SINK_NAMES
        .iter()
        .find(|(_, sink)| *sink == name)
        .map(|(channel, _)| *channel)
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct StreamInfo {
    pub index: u32,
    pub sink: String,
    pub channel: Option<String>,
    pub name: String,
    /// Stable routing key: process binary, else application name; None when unknown.
    pub app_key: Option<String>,
}

pub fn parse_playback_streams(inputs: &Value, sinks: &HashMap<u32, String>) -> Vec<StreamInfo> {
    let mut streams = Vec::new();
    let Some(array) = inputs.as_array() else {
        return streams;
    };
    for input in array {
        let Some(index) = input["index"].as_u64() else {
            continue;
        };
        let Some(sink_index) = input["sink"].as_u64() else {
            continue;
        };
        let props = &input["properties"];
        let node_name = props["node.name"].as_str().unwrap_or("");
        if node_name.starts_with("coldsteel_") {
            continue;
        }
        let media_name = props["media.name"].as_str().unwrap_or("");
        if media_name.to_ascii_lowercase().contains("loopback") {
            continue;
        }
        let name = props["application.name"]
            .as_str()
            .or_else(|| props["application.process.binary"].as_str())
            .or_else(|| props["media.name"].as_str())
            .unwrap_or("App")
            .to_string();
        let app_key = ["application.process.binary", "application.name"]
            .iter()
            .filter_map(|key| props[*key].as_str())
            .map(str::trim)
            .find(|value| !value.is_empty())
            .map(str::to_string);
        let sink = sinks
            .get(&(sink_index as u32))
            .cloned()
            .unwrap_or_else(|| sink_index.to_string());
        streams.push(StreamInfo {
            index: index as u32,
            channel: channel_for_sink(&sink).map(str::to_string),
            sink,
            name,
            app_key,
        });
    }
    streams
}

#[cfg(any(target_os = "linux", test))]
type SeenRoutes = HashMap<u32, (String, &'static str)>;

#[cfg(target_os = "linux")]
fn retain_manual_routes(seen: &mut SeenRoutes, streams: &[StreamInfo]) {
    // Streams still on their assigned sink must be reattached after its node goes away.
    seen.retain(|index, (app, sink)| {
        streams.iter().any(|s| {
            s.index == *index && s.app_key.as_deref() == Some(app.as_str()) && s.sink != *sink
        })
    });
}

#[cfg(any(target_os = "linux", test))]
fn route_streams(
    streams: Vec<StreamInfo>,
    routes: &BTreeMap<String, String>,
    seen: &mut SeenRoutes,
    mut move_to: impl FnMut(u32, &str) -> Result<(), String>,
) {
    // Respect manual moves until this app's saved route changes or the stream ends.
    seen.retain(|index, (app, sink)| {
        routes.get(app.as_str()).map(String::as_str) == channel_for_sink(sink)
            && streams.iter().any(|s| {
                s.index == *index && s.app_key.as_deref() == Some(app.as_str())
            })
    });
    for stream in streams {
        if seen.contains_key(&stream.index) {
            continue;
        }
        let Some(app) = stream.app_key else { continue };
        let Some(channel) = routes.get(&app) else { continue };
        let Some(&(_, sink)) = SINK_NAMES.iter().find(|(key, _)| *key == channel.as_str()) else {
            continue;
        };
        if stream.sink != sink {
            if let Err(e) = move_to(stream.index, sink) {
                eprintln!("coldsteel: could not route app stream {} to {sink}: {e}", stream.index);
                continue;
            }
        }
        seen.insert(stream.index, (app, sink));
    }
}

pub fn mixer_mic_source() -> Option<String> {
    if let Some(default) = get_default_source() {
        if default == "coldsteel_mic" || (!is_monitor_source(&default) && !default.starts_with("coldsteel_"))
        {
            return Some(default);
        }
    }
    #[cfg(target_os = "linux")]
    if source_present("coldsteel_mic") {
        return Some("coldsteel_mic".into());
    }
    detect_hardware_source().ok().flatten()
}

#[cfg(target_os = "linux")]
fn source_present(name: &str) -> bool {
    run_ok(&["pactl", "list", "short", "sources"])
        .ok()
        .map(|out| {
            out.lines().any(|line| line.split('\t').nth(1) == Some(name))
        })
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn require_commands() -> Result<(), String> {
    for cmd in ["pipewire", "pactl", "wpctl", "pw-dump", "pw-cli"] {
        if find_in_path(cmd).is_none() {
            return Err(format!(
                "required command not found: {cmd} (install PipeWire + pipewire-pulse + wireplumber)"
            ));
        }
    }
    Ok(())
}

// --------------------------------------------------------- state edits

pub fn set_channel_volume(
    state_path: &Path,
    channel: &str,
    percent: i32,
) -> Result<MixerState, String> {
    if !CHANNELS.contains(&channel) {
        return Err(format!("unknown channel: {channel}"));
    }
    if !(0..=100).contains(&percent) {
        return Err("volume must be 0..100".into());
    }
    update_mixer_state(state_path, |state| {
        state.channels.set(channel, percent);
    })
}

pub fn set_balance(state_path: &Path, balance: i32) -> Result<(MixerState, u8, u8), String> {
    if !(-100..=100).contains(&balance) {
        return Err("balance must be -100..100 (-100 all game, +100 all chat)".into());
    }
    let (game, chat) = levels_for_balance(balance);
    let state = update_mixer_state(state_path, |state| {
        state.channels.game = game as i32;
        state.channels.chat = chat as i32;
    })?;
    Ok((state, game, chat))
}

pub fn set_target(state_path: &Path, sink: Option<&str>) -> Result<MixerState, String> {
    if let Some(sink) = sink {
        let available = selectable_sinks()?;
        if available.is_empty() {
            return Err(NO_OUTPUTS.into());
        }
        if is_coldsteel_sink(sink) {
            return Err("refusing to target a ColdSteel mixer sink (feedback loop)".into());
        }
        if !available.iter().any(|s| s == sink) {
            return Err(format!(
                "unknown sink '{sink}'; choose one with `coldsteel mix sinks`"
            ));
        }
    }
    update_mixer_state(state_path, |state| {
        state.target = sink.map(|s| s.to_string());
    })
}

pub fn set_channel_target(
    state_path: &Path,
    channel: &str,
    sink: Option<&str>,
) -> Result<MixerState, String> {
    if !CHANNELS.contains(&channel) {
        return Err(format!("unknown channel: {channel}"));
    }
    if let Some(sink) = sink {
        let available = selectable_sinks()?;
        if available.is_empty() {
            return Err(NO_OUTPUTS.into());
        }
        if is_coldsteel_sink(sink) {
            return Err("refusing to target a ColdSteel mixer sink (feedback loop)".into());
        }
        if !available.iter().any(|s| s == sink) {
            return Err(format!(
                "unknown sink '{sink}'; choose one with `coldsteel mix sinks`"
            ));
        }
    }
    update_mixer_state(state_path, |state| {
        state
            .channel_targets
            .set(channel, sink.map(|s| s.to_string()));
    })
}

/// Remember an application's channel; an empty channel removes the rule.
pub fn set_app_route(state_path: &Path, app: &str, channel: &str) -> Result<MixerState, String> {
    let app = app.trim();
    if app.is_empty() {
        return Err("app name must not be empty".into());
    }
    let channel = channel.trim();
    if !channel.is_empty() && !CHANNELS.contains(&channel) {
        return Err(format!("unknown channel: {channel}"));
    }
    update_mixer_state(state_path, |state| {
        if channel.is_empty() {
            state.app_routes.remove(app);
        } else {
            state.app_routes.insert(app.to_string(), channel.to_string());
        }
    })
}

pub fn set_channel_preset(
    state_path: &Path,
    channel: &str,
    preset: &str,
) -> Result<MixerState, String> {
    if channel != "mic" && !CHANNELS.contains(&channel) {
        return Err(format!("unknown channel: {channel}"));
    }
    let current = load_mixer_state(state_path)
        .sonar
        .get(channel)
        .cloned()
        .unwrap_or_else(ChannelFx::flat);
    let base_fx = if preset == "Custom" {
        let mut current = current;
        current.preset = "Custom".into();
        current
    } else {
        let lib_path = state_path.with_file_name("presets.json");
        crate::presets::lookup(channel, preset, &lib_path)
            .ok_or_else(|| format!("unknown {channel} preset: {preset}"))?
    };
    update_mixer_state(state_path, |state| {
        if let Some(slot) = state.sonar.get_mut(channel) {
            let mut next = base_fx.clone();
            // Keep the current spatial settings; read them under the state lock
            // so a concurrent spatial toggle is not overwritten.
            next.spatial = slot.spatial;
            next.spatial_distance = slot.spatial_distance;
            next.spatial_immersion = slot.spatial_immersion;
            next.spatial_azimuth = slot.spatial_azimuth;
            *slot = next;
        }
    })
}

pub fn set_channel_fx(
    state_path: &Path,
    channel: &str,
    mut fx: ChannelFx,
) -> Result<MixerState, String> {
    if channel != "mic" && !CHANNELS.contains(&channel) {
        return Err(format!("unknown channel: {channel}"));
    }
    if fx.preset.trim().is_empty() {
        fx.preset = "Custom".into();
    }
    fx.clamp();
    update_mixer_state(state_path, |state| {
        if let Some(slot) = state.sonar.get_mut(channel) {
            *slot = fx;
        }
    })
}

pub fn set_channel_spatial(
    state_path: &Path,
    channel: &str,
    enabled: bool,
    distance: Option<f32>,
    immersion: Option<f32>,
) -> Result<MixerState, String> {
    if !matches!(channel, "game" | "media" | "aux") {
        return Err("spatial audio is available on game, media, and aux".into());
    }
    update_mixer_state(state_path, |state| {
        if let Some(slot) = state.sonar.get_mut(channel) {
            slot.spatial = enabled;
            if let Some(distance) = distance {
                slot.spatial_distance = distance;
            }
            if let Some(immersion) = immersion {
                slot.spatial_immersion = immersion;
            }
            slot.clamp();
        }
    })
}

pub fn set_dial_mode(state_path: &Path, mode: DialMode) -> Result<MixerState, String> {
    update_mixer_state(state_path, |state| {
        state.dial_mode = mode;
    })
}

pub fn set_mic_noise_suppression(
    state_path: &Path,
    enabled: bool,
) -> Result<MixerState, String> {
    update_mixer_state(state_path, |state| {
        state.mic_noise_suppression = enabled;
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckState {
    pub state: MixerState,
    pub running: bool,
    pub sinks: HashMap<String, bool>,
    pub target: Option<String>,
    pub target_volume: Option<u8>,
    pub target_muted: Option<bool>,
    pub channel_targets: HashMap<String, String>,
    pub default_sink: Option<String>,
    pub config_file: String,
    pub mic_source: Option<String>,
    pub mic_volume: Option<u8>,
    pub mic_muted: Option<bool>,
    pub sources: Vec<String>,
    pub streams: Vec<StreamInfo>,
}

pub fn check_state() -> Result<CheckState, String> {
    let state_path = mixer_state_path();
    let state = load_mixer_state(&state_path);
    let sinks = list_sinks()?;
    // Windows and macOS have no virtual sinks: channels exist while the daemon does.
    let daemon = cfg!(not(target_os = "linux")) && daemon_running();
    let mut running_channels = HashMap::new();
    for channel in CHANNELS {
        running_channels.insert(
            channel.to_string(),
            daemon || sinks.contains(&sink_name(channel)),
        );
    }
    let running = running_channels.values().any(|&v| v);
    let (effective, target) = effective_outputs(&state)?;
    let mut channel_targets = HashMap::new();
    for channel in CHANNELS {
        if let Some(resolved) = effective.resolved_channel_target(channel, target.as_deref()) {
            channel_targets.insert(channel.to_string(), resolved.to_string());
        }
    }
    let (target_volume, target_muted) = target.as_deref()
        .map(|name| crate::native::Endpoint::Output.levels(name)).unwrap_or_default();
    let mic_source = mixer_mic_source();
    let (mic_volume, mic_muted) = mic_source.as_deref()
        .map(|name| crate::native::Endpoint::Mic.levels(name)).unwrap_or_default();
    let mut streams = list_playback_streams().unwrap_or_default();
    if cfg!(not(target_os = "linux")) {
        for stream in &mut streams {
            stream.channel = stream
                .app_key
                .as_ref()
                .and_then(|key| state.app_routes.get(key).cloned());
        }
    }
    Ok(CheckState {
        state,
        running,
        sinks: running_channels,
        target,
        target_volume,
        target_muted,
        channel_targets,
        default_sink: get_default_sink(),
        config_file: state_path.display().to_string(),
        mic_source,
        mic_volume,
        mic_muted,
        sources: list_sources().unwrap_or_default(),
        streams,
    })
}

// ------------------------------------------------------- device cache

/// Maximum age of the daemon-published device cache before App polls HID itself.
pub const DEVICE_CACHE_MAX_AGE_MS: u64 = 3000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceCache {
    pub pid: u32,
    pub updated_ms: u64,
    pub connected: bool,
    #[serde(default)]
    pub status: Option<DeviceStatus>,
    #[serde(default)]
    pub audio: Option<AudioSettings>,
    #[serde(default)]
    pub ux: Option<UxSettings>,
    #[serde(default)]
    pub error: Option<String>,
}

impl DeviceCache {
    pub fn is_fresh(&self, now_ms: u64) -> bool {
        now_ms.abs_diff(self.updated_ms) <= DEVICE_CACHE_MAX_AGE_MS
    }
}

pub fn device_cache_path() -> PathBuf {
    config_dir().join("device-cache.json")
}

pub fn read_device_cache(path: &Path) -> Option<DeviceCache> {
    let bytes = fs::read(path).ok()?;
    let mut cache: DeviceCache = serde_json::from_slice(&bytes).ok()?;
    // Never let a corrupt/hand-edited cache index protocol label arrays out of bounds.
    if let Some(status) = cache.status.as_mut() {
        status.noise_control = status.noise_control.min(2);
        status.auto_off = status.auto_off.min(6);
        status.brightness = status.brightness.clamp(1, 10);
        status.bluetooth_call = status.bluetooth_call.min(2);
        status.wireless_mode = status.wireless_mode.min(1);
        status.transparent_level = status.transparent_level.min(10);
        status.headset.percent = status.headset.percent.min(100);
        status.spare.percent = status.spare.percent.min(100);
    }
    if let Some(audio) = cache.audio.as_mut() {
        audio.eq_preset = audio.eq_preset.min(18);
        audio.mic_volume = audio.mic_volume.clamp(1, 10);
        audio.sidetone = audio.sidetone.min(3);
        audio.volume_attenuation = audio.volume_attenuation.min(56);
        for band in &mut audio.eq_bands {
            if !band.is_finite() {
                *band = 0.0;
            }
        }
    }
    if let Some(ux) = cache.ux.as_mut() {
        ux.dim_timer = ux.dim_timer.min(6);
        ux.oled_brightness = ux.oled_brightness.clamp(1, 10);
        ux.homescreen = ux.homescreen.min(1);
    }
    Some(cache)
}

pub fn write_device_cache(path: &Path, cache: &DeviceCache) -> Result<(), String> {
    write_atomic(path, &serde_json::to_vec(cache).map_err(|e| e.to_string())?)
}

pub fn remove_device_cache(path: &Path) {
    let _ = fs::remove_file(path);
}

#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Whether `mix run` (or the window hosting the mixer) is alive.
pub fn daemon_running() -> bool {
    let Ok(file) = open_daemon_lock() else {
        return false;
    };
    matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock))
}

fn open_daemon_lock() -> Result<fs::File, String> {
    open_lock_file(&config_dir().join("mixer.lock"))
}

/// True when the process that published the cache still owns the device.
pub fn cache_owner_alive(pid: u32) -> bool {
    #[cfg(unix)]
    if pid > 0 {
        return pid_alive(pid);
    }
    // Only the daemon publishes the cache, so its lock answers for any pid.
    let _ = pid;
    daemon_running()
}

// ------------------------------------------------------------- daemon

#[derive(Debug, Clone, Copy)]
enum PendingDial {
    Chatmix { game: u8, chat: u8 },
    Volume { raw: u8 },
}

fn graph_fields_differ(old: &MixerState, new: &MixerState) -> bool {
    old.target != new.target
        || old.channel_targets != new.channel_targets
        || old.sonar != new.sonar
        || old.mic_noise_suppression != new.mic_noise_suppression
        || old.app_routes != new.app_routes
}

pub struct MixerDaemon {
    state_path: PathBuf,
    #[cfg(target_os = "linux")]
    conf_path: PathBuf,
    target_override: Option<String>,
    state: MixerState,
    last_content: Option<Vec<u8>>,
    #[cfg(target_os = "linux")]
    child: Option<Child>,
    #[cfg(not(target_os = "linux"))]
    engine: Option<crate::native::AppMixer>,
    #[cfg(target_os = "linux")]
    ids: HashMap<String, u32>,
    target: Option<String>,
    graph_key: Option<String>,
    #[cfg(target_os = "linux")]
    previous_sink: Option<String>,
    #[cfg(target_os = "linux")]
    mic_source: Option<String>,
    device: Option<ArctisNovaPro>,
    next_device_open: Instant,
    last_device_query: Instant,
    cache_path: PathBuf,
    pending: Option<PendingDial>,
    last_dial: Instant,
    last_device_error: String,
    dial_owned: bool,
    last_reporting_assert: Instant,
    profiles: ProfileWatcher,
    #[cfg(target_os = "linux")]
    upmixed_streams: Vec<u32>,
    #[cfg(target_os = "linux")]
    seen_streams: SeenRoutes,
    last_stream_scan: Instant,
    last_setup_scan: Instant,
    state_meta: Option<(u64, std::time::SystemTime)>,
    #[cfg(target_os = "linux")]
    warned_missing_rnnoise: bool,
}

impl MixerDaemon {
    pub fn new(
        state_path: Option<PathBuf>,
        conf_path: Option<PathBuf>,
        target_override: Option<String>,
    ) -> Self {
        let state_path = state_path.unwrap_or_else(mixer_state_path);
        #[cfg(target_os = "linux")]
        let conf_path = conf_path.unwrap_or_else(|| config_dir().join("pipewire.conf"));
        #[cfg(not(target_os = "linux"))]
        let _ = conf_path;
        let cache_path = device_cache_path();
        let state = load_mixer_state(&state_path);
        let state_meta = fs::metadata(&state_path)
            .ok()
            .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
        let last_content = fs::read(&state_path).ok();
        Self {
            state_path,
            #[cfg(target_os = "linux")]
            conf_path,
            target_override,
            state,
            last_content,
            #[cfg(target_os = "linux")]
            child: None,
            #[cfg(not(target_os = "linux"))]
            engine: None,
            #[cfg(target_os = "linux")]
            ids: HashMap::new(),
            target: None,
            graph_key: None,
            #[cfg(target_os = "linux")]
            previous_sink: None,
            #[cfg(target_os = "linux")]
            mic_source: None,
            device: None,
            next_device_open: Instant::now(),
            last_device_query: Instant::now()
                .checked_sub(DEVICE_CACHE_INTERVAL)
                .unwrap_or_else(Instant::now),
            cache_path,
            pending: None,
            last_dial: Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now),
            last_device_error: String::new(),
            dial_owned: false,
            last_reporting_assert: Instant::now(),
            profiles: ProfileWatcher::new(),
            #[cfg(target_os = "linux")]
            upmixed_streams: Vec::new(),
            #[cfg(target_os = "linux")]
            seen_streams: HashMap::new(),
            last_stream_scan: Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now),
            last_setup_scan: Instant::now(),
            state_meta,
            #[cfg(target_os = "linux")]
            warned_missing_rnnoise: false,
        }
    }

    fn log(&self, message: impl AsRef<str>) {
        eprintln!("coldsteel: {}", message.as_ref());
    }

    fn log_device_error(&mut self, message: String) {
        if message != self.last_device_error {
            self.last_device_error = message.clone();
            self.log(format!("waiting for base station: {message}"));
        }
    }

    /// `state` must already be limited to the available `sinks`.
    fn desired_target(&self, state: &MixerState, sinks: &[String]) -> Result<String, String> {
        if let Some(target) = &self.target_override {
            if is_coldsteel_sink(target) {
                return Err("mixer target cannot be a ColdSteel sink (feedback loop)".into());
            }
            if !sinks.contains(target) {
                return Err(format!(
                    "output '{target}' is not available; choose one with `coldsteel mix sinks`"
                ));
            }
            return Ok(target.clone());
        }
        if let Some(target) = &state.target {
            return Ok(target.clone());
        }
        let hardware = sinks.iter().find(|name| is_arctis_sink(name));
        let default = get_default_sink();
        pick_sticky_output_sink(
            hardware.map(String::as_str),
            self.target.as_deref(),
            sinks,
            default.as_deref(),
        )
        .ok_or_else(|| {
            "no output sink found; plug in headphones or run `coldsteel mix target <sink>`"
                .to_string()
        })
    }

    /// Remember the main output and publish it: only the daemon knows which
    /// output it stayed on after `coldsteel_game` became the default.
    fn use_output(&mut self, output: String) {
        if self.target.as_ref() != Some(&output) {
            let text = format!("{}\n{output}", std::process::id());
            if let Err(e) = write_atomic(&output_in_use_path(&self.cache_path), text.as_bytes()) {
                self.log(format!("could not publish the output in use: {e}"));
            }
        }
        self.target = Some(output);
    }

    #[cfg(target_os = "linux")]
    fn sync_graph(&mut self) -> Result<bool, String> {
        let sinks = selectable_sinks()?;
        let mut state = with_available_targets(&self.state, &sinks);
        let master = self.desired_target(&state, &sinks)?;
        if self.target_override.is_some() {
            state.target = Some(master.clone());
            state.channel_targets = Default::default();
        }
        let mut spec = GraphSpec::from_state(&state, &master)?;
        // Resolve once, before tearing down virtual nodes changes the system defaults.
        spec.mic_source = pick_sticky_input_source(
            None,
            self.mic_source.as_deref(),
            &list_sources()?,
            get_default_source().as_deref(),
        );
        spec.sofa_path = find_hrtf_path();
        self.install_graph(master, spec)
    }

    #[cfg(target_os = "linux")]
    fn graph_default(&mut self, current: Option<&str>, spec: &GraphSpec) -> Option<String> {
        let current = current?;
        if channel_for_sink(current).is_some() {
            return Some(current.to_owned());
        }
        // Only take over on first start. A physical default during a rebuild is a user choice.
        if self.target.is_none() && current == spec.targets[0] {
            self.previous_sink = Some(current.to_owned());
            return Some(sink_name("game"));
        }
        self.previous_sink = None;
        None
    }

    #[cfg(target_os = "linux")]
    fn restore_sink(&self, current: Option<&str>) -> Option<&str> {
        channel_for_sink(current?)?;
        self.previous_sink.as_deref()
    }

    #[cfg(target_os = "linux")]
    fn install_graph(&mut self, master: String, spec: GraphSpec) -> Result<bool, String> {
        let config = render_graph(&spec)?;
        if self.graph_key.as_ref() == Some(&config) {
            // All four channels can override the master, leaving the graph identical.
            self.use_output(master);
            return Ok(false);
        }
        require_commands()?;
        if spec.sofa_path.is_none()
            && spec
                .fx
                .iter()
                .zip(CHANNELS)
                .any(|(fx, channel)| wants_surround(channel, fx))
        {
            self.log("spatial audio requested but no SOFA HRTF file found; using stereo EQ");
        }
        if spec.mic_source.is_some()
            && spec.mic_suppression
            && !rnnoise_ladspa_available()
            && !self.warned_missing_rnnoise
        {
            self.warned_missing_rnnoise = true;
            self.log(
                "mic noise suppression requested but librnnoise_ladspa.so was not found; using EQ-only mic graph",
            );
        }
        write_atomic(&self.conf_path, config.as_bytes())?;
        if !self.seen_streams.is_empty() {
            match list_playback_streams() {
                Ok(streams) => retain_manual_routes(&mut self.seen_streams, &streams),
                Err(e) => self.log(format!("could not check app routes before rebuild: {e}")),
            }
        }
        let before = get_default_sink();
        let default = self.graph_default(before.as_deref(), &spec);
        let replacing = self.child.is_some();
        if replacing {
            self.log("rebuilding mixer graph for routing or audio profile change");
        }
        self.stop_graph();
        let expected = if replacing && default.is_some() {
            self.previous_sink.clone().or_else(get_default_sink)
        } else {
            before
        };
        self.mic_source = spec.mic_source;
        let mut command = Command::new("pipewire");
        command
            .args(["-c", &self.conf_path.to_string_lossy()])
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(|| {
                // If the daemon dies abnormally, do not leave a private
                // PipeWire server with duplicate mixer node names behind.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command
            .spawn()
            .map_err(|e| format!("pipewire: {e}"))?;
        self.child = Some(child);
        if let Err(e) = self.wait_for_nodes() {
            if let Some(mut child) = self.child.take() {
                self.terminate_child(&mut child);
            }
            self.graph_key = None;
            return Err(e);
        }
        self.graph_key = Some(config);
        self.use_output(master);
        self.upmixed_streams.clear();
        if let Some(sink) = default {
            let now = get_default_sink();
            let current = now.as_ref() == Some(&sink);
            // On first start, set it even when it already is the default: PipeWire may
            // only have picked it for lack of another output, until one appears.
            if if current { !replacing } else { now == expected } {
                if let Err(e) = set_default_sink(&sink) {
                    self.previous_sink = None;
                    self.log(format!("could not set default sink: {e}"));
                }
            } else if !current {
                self.previous_sink = None;
            }
        }
        if let Some(mic) = &self.mic_source {
            if get_default_source().as_ref() == Some(mic) {
                if let Err(e) = set_default_source("coldsteel_mic") {
                    self.log(format!("could not set default microphone: {e}"));
                }
            }
        } else if !replacing {
            self.restore_mic();
        }
        Ok(true)
    }

    #[cfg(target_os = "linux")]
    fn wait_for_nodes(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut wanted: Vec<String> = CHANNELS.iter().map(|c| out_name(c)).collect();
        wanted.extend(CHANNELS.iter().map(|c| sink_name(c)));
        if self.mic_source.is_some() {
            wanted.push("coldsteel_mic".into());
        }
        while Instant::now() < deadline {
            if let Some(child) = self.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(format!(
                        "PipeWire graph exited with code {:?}; check `pipewire -c {}`",
                        status.code(),
                        self.conf_path.display()
                    ));
                }
            }
            let refs: Vec<&str> = wanted.iter().map(|s| s.as_str()).collect();
            let ids = match node_ids(&refs) {
                Ok(ids) => ids,
                Err(_) => {
                    // Transient pw-dump failures while the graph starts up are
                    // retried until the deadline instead of aborting recovery.
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            if wanted.iter().all(|name| ids.contains_key(name)) {
                self.ids = ids
                    .into_iter()
                    .filter(|(name, _)| OUT_NAMES.iter().any(|(_, out)| out == name))
                    .collect();
                // New 7.1 sinks can come up with surround channels at 0%.
                for channel in CHANNELS {
                    let _ = run_ok(&[
                        "pactl",
                        "set-sink-volume",
                        &sink_name(channel),
                        "100%",
                    ]);
                }
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err("PipeWire mixer nodes did not appear; see pipewire output above".into())
    }

    #[cfg(target_os = "linux")]
    fn terminate_child(&self, child: &mut Child) {
        {
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            for _ in 0..30 {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) => thread::sleep(Duration::from_millis(100)),
                    Err(_) => break,
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(target_os = "linux")]
    fn restore_mic(&self) {
        if get_default_source().as_deref() != Some("coldsteel_mic") {
            return;
        }
        let restored = list_sources().and_then(|sources| {
            run_ok(&mic_restore_command(&sources, self.mic_source.as_deref()))
        });
        if let Err(e) = restored {
            self.log(format!("could not restore default microphone: {e}"));
        }
    }

    #[cfg(target_os = "linux")]
    fn stop_graph(&mut self) {
        self.graph_key = None;
        let Some(mut child) = self.child.take() else { return };
        if let Some(sink) = self.restore_sink(get_default_sink().as_deref()) {
            if let Err(e) = set_default_sink(sink) {
                self.log(format!("could not restore default sink: {e}"));
            }
        }
        self.restore_mic();
        self.terminate_child(&mut child);
    }

    #[cfg(target_os = "linux")]
    fn refresh_ids(&mut self) {
        let refs: Vec<String> = CHANNELS.iter().map(|c| out_name(c)).collect();
        let ref_slices: Vec<&str> = refs.iter().map(|s| s.as_str()).collect();
        match node_ids(&ref_slices) {
            Ok(ids) => self.ids = ids,
            Err(e) => self.log(format!("could not refresh mixer node ids: {e}")),
        }
    }

    #[cfg(target_os = "linux")]
    fn apply_channels(&mut self, channels: &[&str]) {
        if self.child.is_none() {
            return;
        }
        for channel in channels {
            let Some(percent) = effective_volume(&self.state, channel) else {
                continue;
            };
            for attempt in 0..2 {
                let mut node = self.ids.get(&out_name(channel)).copied();
                if node.is_none() {
                    self.refresh_ids();
                    node = self.ids.get(&out_name(channel)).copied();
                }
                let Some(node) = node else {
                    self.log(format!(
                        "mixer node for {channel} is missing; is the graph running?"
                    ));
                    break;
                };
                match set_node_volume(node, percent) {
                    Ok(()) => break,
                    Err(e) => {
                        if attempt == 0 {
                            self.refresh_ids();
                        } else {
                            self.log(format!("could not set {channel} volume: {e}"));
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn scan_streams(&mut self) {
        if self.child.is_none() || self.last_stream_scan.elapsed() < STREAM_SCAN {
            return;
        }
        self.last_stream_scan = Instant::now();
        let spatial = CHANNELS.iter().any(|channel| {
            self.state
                .sonar
                .get(channel)
                .map(|fx| wants_surround(channel, fx))
                .unwrap_or(false)
        }) && find_hrtf_path().is_some();
        let routes = !self.state.app_routes.is_empty();
        if !spatial && !routes {
            self.upmixed_streams.clear();
            self.seen_streams.clear();
            return;
        }
        let Ok(sinks) = sink_index_map() else {
            return;
        };
        let Ok(inputs) = pactl_json("sink-inputs") else {
            return;
        };
        if spatial {
            if let Some(array) = inputs.as_array() {
                let mut live = Vec::new();
                for input in array {
                    let Some(sink_index) = input["sink"].as_u64() else {
                        continue;
                    };
                    let Some(sink) = sinks.get(&(sink_index as u32)) else {
                        continue;
                    };
                    let Some(channel) = channel_for_sink(sink) else {
                        continue;
                    };
                    let is_spatial = self
                        .state
                        .sonar
                        .get(channel)
                        .map(|fx| wants_surround(channel, fx))
                        .unwrap_or(false);
                    if !is_spatial {
                        continue;
                    }
                    let props = &input["properties"];
                    let node_name = props["node.name"].as_str().unwrap_or("");
                    if node_name.starts_with("coldsteel_") {
                        continue;
                    }
                    let Some(node_id) = props["object.id"]
                        .as_str()
                        .and_then(|value| value.parse::<u32>().ok())
                        .or_else(|| props["object.id"].as_u64().map(|value| value as u32))
                    else {
                        continue;
                    };
                    live.push(node_id);
                    if self.upmixed_streams.contains(&node_id) {
                        continue;
                    }
                    let id = node_id.to_string();
                    if run_ok(&[
                        "pw-cli",
                        "set-param",
                        &id,
                        "Props",
                        "{ params = [ \"channelmix.upmix\" true \"channelmix.upmix-method\" \"simple\" \"channelmix.lfe-cutoff\" 120 \"channelmix.fc-cutoff\" 12000 ] }",
                    ])
                    .is_ok()
                    {
                        self.upmixed_streams.push(node_id);
                    }
                }
                self.upmixed_streams.retain(|id| live.contains(id));
            }
        } else {
            self.upmixed_streams.clear();
        }
        if routes {
            route_streams(
                parse_playback_streams(&inputs, &sinks),
                &self.state.app_routes,
                &mut self.seen_streams,
                move_stream,
            );
        } else {
            self.seen_streams.clear();
        }
    }

    fn sync_dial(&mut self, available: bool) -> Result<(), String> {
        self.last_reporting_assert = Instant::now();
        if !available {
            self.dial_owned = false;
            self.pending = None;
            return Ok(());
        }
        let device = self.device.as_ref().expect("connected base station");
        let enabled = self.state.dial_mode == DialMode::Chatmix;
        device.set_chatmix_reporting(enabled)?;
        self.dial_owned = true;
        device.set_sonar_icon(enabled)
    }

    fn release_dial(&mut self, available: bool) {
        // GG can start between our last periodic check and shutdown.
        if let Some(device) = self.device.take() {
            if self.dial_owned && available {
                let _ = device.set_chatmix_reporting(false);
                let _ = device.set_sonar_icon(false);
            }
        }
    }

    fn handle_device_event(&mut self, event: Event) {
        if !self.dial_owned {
            return;
        }
        // The base-station dial button switches the hardware between
        // ChatMix and volume locally. Handle whichever dial event
        // arrives (07 45 = ChatMix, 07 25 = attenuation) regardless
        // of which mode the daemon requested.
        match event {
            Event::ChatMix { game, chat } => {
                self.pending = Some(PendingDial::Chatmix { game, chat });
            }
            Event::Volume { raw } => {
                self.pending = Some(PendingDial::Volume { raw });
            }
            _ => {}
        }
    }

    fn publish_device_cache(&self, readings: Option<&DeviceReadings>, error: Option<&str>) {
        let cache = match readings {
            Some(readings) => DeviceCache {
                pid: std::process::id(),
                updated_ms: now_ms(),
                connected: true,
                status: Some(readings.status),
                audio: readings.audio,
                ux: readings.ux,
                error: None,
            },
            None => DeviceCache {
                pid: std::process::id(),
                updated_ms: now_ms(),
                connected: false,
                status: None,
                audio: None,
                ux: None,
                error: error.map(str::to_string),
            },
        };
        if let Err(e) = write_device_cache(&self.cache_path, &cache) {
            self.log(format!("could not write device cache: {e}"));
        }
    }

    fn device_lost(&mut self, message: &str, now: Instant) {
        self.log(format!("base station disconnected: {message}"));
        self.publish_device_cache(None, Some(message));
        self.device = None;
        self.dial_owned = false;
        self.pending = None;
        self.next_device_open = now + DEVICE_RETRY;
    }

    fn poll_device(&mut self) {
        let now = Instant::now();
        if self.device.is_none() {
            if now < self.next_device_open {
                return;
            }
            match ArctisNovaPro::open() {
                Ok(device) => {
                    self.device = Some(device);
                    if let Err(e) = self.sync_dial(dial_available()) {
                        self.device_lost(&e, now);
                        return;
                    }
                    self.last_device_error.clear();
                    self.last_device_query = now
                        .checked_sub(DEVICE_CACHE_INTERVAL)
                        .unwrap_or(now);
                    self.log(match self.state.dial_mode {
                        _ if !self.dial_owned => "base station connected; leaving the dial to SteelSeries GG",
                        DialMode::Chatmix => "base station connected; ChatMix dial and button toggle active",
                        DialMode::Volume => "base station connected; dial controls output volume",
                    });
                }
                Err(e) => {
                    self.next_device_open = now + DEVICE_RETRY;
                    self.publish_device_cache(None, Some(&e));
                    self.log_device_error(e);
                    return;
                }
            }
        }
        let result = self
            .device
            .as_ref()
            .expect("device just opened")
            .drain(0, 256);
        match result {
            Ok(frames) => {
                for (_frame, event) in frames {
                    if let Some(event) = event {
                        self.handle_device_event(event);
                    }
                }
            }
            Err(e) => {
                self.device_lost(&e, now);
                return;
            }
        }
        if self.last_device_query.elapsed() >= DEVICE_CACHE_INTERVAL {
            self.last_device_query = Instant::now();
            let mut events = Vec::new();
            let cache_path = self.cache_path.clone();
            let mut cache_error: Option<String> = None;
            let result = self
                .device
                .as_ref()
                .expect("device just opened")
                .query_with_events(DEVICE_CACHE_TIMEOUT_MS, &mut events, |readings| {
                    let cache = DeviceCache {
                        pid: std::process::id(),
                        updated_ms: now_ms(),
                        connected: true,
                        status: Some(readings.status),
                        audio: readings.audio,
                        ux: readings.ux,
                        error: None,
                    };
                    // Publish while hid.lock is held so a concurrent GUI write
                    // can only invalidate a newer snapshot, never the reverse.
                    if let Err(e) = write_device_cache(&cache_path, &cache) {
                        cache_error = Some(e);
                    }
                });
            for event in events {
                self.handle_device_event(event);
            }
            if let Some(e) = cache_error {
                self.log(format!("could not write device cache: {e}"));
            }
            match result {
                Ok(Some(_)) => {}
                Ok(None) => {
                    // One missed status reply is not a disconnect; keep the
                    // handle and retry on the next interval.
                }
                Err(e) => {
                    self.device_lost(&e, now);
                    return;
                }
            }
        }
        if self.last_reporting_assert.elapsed() >= REPORTING_REASSERT {
            if let Err(e) = self.sync_dial(dial_available()) {
                self.device_lost(&e, now);
            }
        }
    }

    fn flush_dial(&mut self, set_volume: impl FnOnce(&str, u8) -> Result<(), String>) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let now = Instant::now();
        if now.duration_since(self.last_dial) < DIAL_MIN_INTERVAL {
            self.pending = Some(pending);
            return;
        }
        self.last_dial = now;
        match pending {
            PendingDial::Chatmix { game, chat } => {
                let path = self.state_path.clone();
                match update_mixer_state(&path, |state| {
                    state.channels.game = game as i32;
                    state.channels.chat = chat as i32;
                }) {
                    Ok(state) => {
                        // Only apply the dial levels here; leave last_content
                        // untouched so the next poll_state_file still sees and
                        // applies concurrent target/sonar/dial_mode/other edits.
                        self.state.channels.game = state.channels.game;
                        self.state.channels.chat = state.channels.chat;
                        self.apply_channels(&["game", "chat"]);
                    }
                    Err(e) => self.log(format!("could not save dial state: {e}")),
                }
            }
            PendingDial::Volume { raw } => {
                let percent = volume_percent_from_attenuation(raw);
                if let Some(target) = &self.target {
                    if let Err(e) = set_volume(target, percent) {
                        self.log(format!("could not set output volume: {e}"));
                    }
                }
            }
        }
    }

    fn poll_profiles(&mut self) {
        if !self.profiles.due() {
            return;
        }
        let device = self.device.take();
        let logs = self.profiles.tick(&self.state_path, device.as_ref());
        self.device = device;
        for line in logs {
            self.log(line);
        }
    }

    fn setup_scan_if_due(&mut self) {
        if self.last_setup_scan.elapsed() < SETUP_SCAN {
            return;
        }
        self.last_setup_scan = Instant::now();
        match self.sync_graph() {
            Ok(true) => self.apply_channels(&CHANNELS),
            Ok(false) => {}
            Err(e) => self.log(format!("could not refresh mixer graph: {e}")),
        }
    }

    fn poll_state_file(&mut self) {
        let meta = match fs::metadata(&self.state_path) {
            Ok(meta) => meta
                .modified()
                .ok()
                .map(|modified| (meta.len(), modified)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.state_meta = None;
                self.setup_scan_if_due();
                return;
            }
            Err(e) => {
                self.log(format!("could not read mixer state: {e}"));
                return;
            }
        };
        if meta.is_some() && meta == self.state_meta {
            self.setup_scan_if_due();
            return;
        }
        let bytes = match fs::read(&self.state_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.state_meta = None;
                self.setup_scan_if_due();
                return;
            }
            Err(e) => {
                self.log(format!("could not read mixer state: {e}"));
                return;
            }
        };
        self.state_meta = meta;
        if self.last_content.as_deref() == Some(bytes.as_slice()) {
            self.setup_scan_if_due();
            return;
        }
        self.last_content = Some(bytes.clone());
        let new_state = match serde_json::from_slice::<MixerState>(&bytes) {
            Ok(mut state) => {
                state.normalize();
                state
            }
            Err(e) => {
                self.log(format!("ignoring invalid mixer state: {e}"));
                return;
            }
        };
        let old_state = std::mem::replace(&mut self.state, new_state);
        let old_mode = old_state.dial_mode;
        if self.state.dial_mode != old_mode {
            if self.device.is_some() {
                if let Err(e) = self.sync_dial(dial_available()) {
                    self.log(format!("could not change dial reporting: {e}"));
                }
            }
            self.pending = None;
            self.log(format!(
                "dial mode: {}",
                dial_mode_name(self.state.dial_mode)
            ));
        }
        if !graph_fields_differ(&old_state, &self.state) && self.graph_key.is_some() {
            if old_state.channels != self.state.channels || old_state.muted_channels != self.state.muted_channels {
                self.apply_channels(&CHANNELS);
            }
            return;
        }
        match self.sync_graph() {
            Ok(_) => self.apply_channels(&CHANNELS),
            Err(e) => self.log(format!("could not refresh mixer graph: {e}")),
        }
    }

    #[cfg(target_os = "linux")]
    fn check_child(&mut self) -> Result<(), String> {
        if let Some(child) = self.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "PipeWire graph exited with code {:?}; stopping daemon",
                    status.code()
                ));
            }
        }
        Ok(())
    }

    /// Run in the foreground until Ctrl+C or a termination signal.
    pub fn run(self) -> Result<(), String> {
        self.run_until(crate::stop::on_terminate())
    }

    pub fn run_until(self, stop: &AtomicBool) -> Result<(), String> {
        let mut lock_file = open_daemon_lock()?;
        if lock_file.try_lock().is_err() {
            return Err("another ColdSteel mixer daemon is already running".into());
        }
        self.run_locked(stop, &mut lock_file)
    }

    fn run_locked(mut self, stop: &AtomicBool, lock_file: &mut fs::File) -> Result<(), String> {
        use std::io::Write;

        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let _ = lock_file.set_len(0);
        let _ = writeln!(lock_file, "{}", std::process::id());

        let result = self.run_loop(stop);

        if stop.load(Ordering::Relaxed) {
            self.log("stopping");
        }
        for line in self.profiles.finish(&self.state_path) {
            self.log(line);
        }
        self.release_dial(dial_available());
        self.stop_graph();
        result
    }

    fn run_loop(&mut self, stop: &AtomicBool) -> Result<(), String> {
        // Never publish an "offline" cache before the graph is even up;
        // drop any stale snapshot from a previous daemon instead.
        remove_device_cache(&self.cache_path);
        #[cfg(target_os = "linux")]
        self.sync_graph()?;
        #[cfg(not(target_os = "linux"))]
        if let Err(e) = self.sync_graph() {
            self.log(e);
        }
        self.apply_channels(&CHANNELS);
        self.log(format!(
            "mixer running: {}; channels {}; dial {}; profile watch on",
            self.target.as_deref().unwrap_or("?"),
            CHANNELS
                .iter()
                .map(|c| format!("{c}={}%", self.state.channels.get(c).unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(", "),
            dial_mode_name(self.state.dial_mode)
        ));
        while !stop.load(Ordering::Relaxed) {
            self.poll_device();
            self.poll_profiles();
            self.poll_state_file();
            self.flush_dial(set_sink_volume);
            self.scan_streams();
            #[cfg(target_os = "linux")]
            self.check_child()?;
            thread::sleep(TICK);
        }
        Ok(())
    }
}

/// Without virtual sinks the "graph" is a set of per-app volumes.
#[cfg(not(target_os = "linux"))]
impl MixerDaemon {
    /// A missing device or engine is not fatal: the dial, setups and output
    /// volume still work, and `setup_scan_if_due` retries when devices change.
    fn sync_graph(&mut self) -> Result<bool, String> {
        let sinks = selectable_sinks()?;
        let state = with_available_targets(&self.state, &sinks);
        let target = self.desired_target(&state, &sinks)?;
        if self.graph_key.as_ref() == Some(&target) {
            return Ok(false);
        }
        // Windows controls apps on every output, and stopping would briefly
        // return them to their own volume and unmute them.
        if cfg!(not(windows)) || self.engine.is_none() {
            self.stop_graph();
            match crate::native::AppMixer::start(&target) {
                Ok(engine) => self.engine = Some(engine),
                Err(e) => self.log(format!("per-app volume is unavailable: {e}")),
            }
        }
        self.graph_key = Some(target.clone());
        self.use_output(target);
        Ok(true)
    }

    fn stop_graph(&mut self) {
        self.graph_key = None;
        self.engine = None;
    }

    fn apply_channels(&mut self, _channels: &[&str]) {
        let Some(engine) = self.engine.as_mut() else { return };
        #[cfg(windows)]
        let result = engine.apply(&self.state);
        #[cfg(target_os = "macos")]
        let result = engine.apply(&app_faders(&self.state));
        if let Err(e) = result {
            self.log(format!("could not set app volumes: {e}"));
        }
    }

    /// Reapply so apps that just started playing pick up their channel.
    fn scan_streams(&mut self) {
        if self.last_stream_scan.elapsed() >= STREAM_SCAN {
            self.last_stream_scan = Instant::now();
            self.apply_channels(&CHANNELS);
        }
    }
}

#[cfg(any(not(windows), test))]
fn effective_volume(state: &MixerState, channel: &str) -> Option<u8> {
    let level = state.channels.get(channel)?;
    Some(if state.muted_channels.contains(channel) { 0 } else { level.clamp(0, 100) as u8 })
}

/// Effective gain for each Core Audio tap.
#[cfg(any(target_os = "macos", test))]
fn app_faders(state: &MixerState) -> HashMap<String, u8> {
    state
        .app_routes
        .iter()
        .filter_map(|(app, channel)| {
            let percent = effective_volume(state, channel)?;
            Some((app.clone(), percent))
        })
        .collect()
}

impl Drop for MixerDaemon {
    fn drop(&mut self) {
        if let Some(cache) = read_device_cache(&self.cache_path) {
            if cache.pid == std::process::id() {
                remove_device_cache(&self.cache_path);
            }
        }
        if self.target.is_some() {
            let _ = fs::remove_file(output_in_use_path(&self.cache_path));
        }
    }
}

#[cfg(any(not(target_os = "linux"), test))]
fn wait_for_daemon_lock(
    file: fs::File,
    stop: &AtomicBool,
    mut wait: impl FnMut(),
) -> Result<Option<fs::File>, String> {
    while !stop.load(Ordering::Relaxed) {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => wait(),
            Err(e) => return Err(format!("could not lock mixer: {e}")),
        }
    }
    Ok(None)
}

/// Host the mixer until dropped, taking over when another daemon exits.
#[cfg(not(target_os = "linux"))]
pub struct HostedMixer {
    stop: &'static AtomicBool,
    thread: Option<thread::JoinHandle<()>>,
}

#[cfg(not(target_os = "linux"))]
impl HostedMixer {
    pub fn spawn() -> Self {
        static STOP: AtomicBool = AtomicBool::new(false);
        let stop = &STOP;
        stop.store(false, Ordering::Relaxed);
        // Restore app volumes at logoff, shutdown or an installer's request.
        #[cfg(windows)]
        crate::native::on_console_close(stop);
        let thread = thread::spawn(move || {
            if let Err(e) = Self::run(stop) {
                eprintln!("coldsteel: {e}");
            }
        });
        Self { stop, thread: Some(thread) }
    }

    fn run(stop: &AtomicBool) -> Result<(), String> {
        let lock = wait_for_daemon_lock(open_daemon_lock()?, stop, || {
            thread::park_timeout(Duration::from_secs(1));
        })?;
        if let Some(mut lock) = lock {
            // Load the latest state only after the previous daemon has finished restoring it.
            MixerDaemon::new(None, None, None).run_locked(stop, &mut lock)?;
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
impl Drop for HostedMixer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

pub fn run_mixer(
    state_path: Option<PathBuf>,
    conf_path: Option<PathBuf>,
    target: Option<String>,
) -> Result<(), String> {
    MixerDaemon::new(state_path, conf_path, target).run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::TempDir;

    #[test]
    fn routed_apps_follow_their_channel_fader() {
        let mut state = MixerState::default();
        state.channels.chat = 40;
        state.app_routes.insert("Discord.exe".into(), "chat".into());
        state.app_routes.insert("bad".into(), "nope".into());
        let faders = app_faders(&state);
        assert_eq!(faders.len(), 1);
        assert_eq!(faders["Discord.exe"], 40);
        state.muted_channels.insert("chat".into());
        assert_eq!(app_faders(&state)["Discord.exe"], 0);
        state.channels.chat = 5;
        assert_eq!(app_faders(&state)["Discord.exe"], 0);
        state.muted_channels.clear();
        assert_eq!(app_faders(&state)["Discord.exe"], 5);
    }

    use crate::config::{save_mixer_state, Channels, MixerState};
    use crate::sonar::preset_fx;
    use serde_json::json;

    fn temp_dir(name: &str) -> TempDir {
        TempDir::new(name)
    }

    #[test]
    fn balance_roundtrip_and_clamp() {
        let cases = [
            (-100, (100, 0)),
            (-60, (100, 40)),
            (-25, (100, 75)),
            (0, (100, 100)),
            (40, (60, 100)),
            (100, (0, 100)),
        ];
        for (balance, levels) in cases {
            assert_eq!(levels_for_balance(balance), levels);
            assert_eq!(balance_from_levels(levels.0, levels.1), balance);
        }
        assert_eq!(levels_for_balance(500), (0, 100));
        assert_eq!(levels_for_balance(-500), (100, 0));
        assert_eq!(balance_from_levels(150, 0), -100);
    }

    #[test]
    fn attenuation_maps_to_output_percent() {
        assert_eq!(volume_percent_from_attenuation(0), 100);
        assert_eq!(volume_percent_from_attenuation(28), 50);
        assert_eq!(volume_percent_from_attenuation(56), 0);
        assert_eq!(volume_percent_from_attenuation(200), 0);
        assert_eq!(attenuation_from_volume_percent(100), 0);
        assert_eq!(attenuation_from_volume_percent(50), 28);
        assert_eq!(attenuation_from_volume_percent(0), 56);
        assert_eq!(attenuation_from_volume_percent(200), 0);
    }

    #[test]
    fn config_contains_four_channel_graphs() {
        let target = "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo";
        let text = render_pipewire_config(target).unwrap();
        for channel in CHANNELS {
            assert!(text.contains(&format!("node.name = \"coldsteel_{channel}\"")));
            assert!(text.contains(&format!("node.name = \"coldsteel_{channel}_out\"")));
        }
        assert_eq!(text.matches("libpipewire-module-filter-chain").count(), 4);
        assert!(!text.contains("coldsteel_mic"));
        // Without it WirePlumber destroys a channel as soon as its output is unplugged.
        assert_eq!(text.matches("node.linger = true").count(), 4);
        assert!(text.contains(&format!("target.object = \"{target}\"")));
        assert_eq!(text.matches("context.modules = [").count(), 1);
        assert!(render_pipewire_config("bad\" sink").is_err());
        assert!(render_pipewire_config("bad\nsink").is_err());
        assert!(render_pipewire_config("").is_err());
        assert!(render_pipewire_config("coldsteel_chat").is_err());

        let mut state = MixerState::default();
        state.channel_targets.game = Some("alsa_output.pci-speakers".into());
        state.channel_targets.chat = Some(target.into());
        state.sonar.game = preset_fx("game", "FPS Footsteps").unwrap();
        let spec = GraphSpec::from_state(&state, target).unwrap();
        let routed = render_graph(&spec).unwrap();
        assert!(routed.contains("target.object = \"alsa_output.pci-speakers\""));
        assert!(routed.contains(&format!("target.object = \"{target}\"")));
        assert!(routed.contains("bq_peaking"));

        let mut spatial = GraphSpec::uniform(target).unwrap();
        spatial.fx[0].spatial = true;
        spatial.sofa_path = Some("/usr/share/libmysofa/default.sofa".into());
        spatial.mic_source = Some(
            "alsa_input.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.mono-fallback".into(),
        );
        let spatial_text = render_graph(&spatial).unwrap();
        assert_eq!(spatial_text.matches("node.linger = true").count(), 5);
        assert!(spatial_text.contains("type = sofa name = sofa_FL"));
        assert!(spatial_text.contains("audio.channels = 8"));
        assert!(spatial_text.contains("filename = \"/usr/share/libmysofa/default.sofa\""));
        assert!(spatial_text.contains("output = \"inFL:Out\" input = \"sofa_FL:In\""));
        assert!(spatial_text.contains("output = \"inSL:Out\" input = \"sofa_SL:In\""));
        assert!(!spatial_text.contains("name = upFC"));
        assert!(!spatial_text.contains("name = dRL"));
        assert!(!spatial_text.contains("label = delay name = dL"));
        assert!(spatial_text.contains("node.name = \"coldsteel_mic\""));
        let mut missing = GraphSpec::uniform(target).unwrap();
        missing.fx[0].spatial = true;
        let fallback = render_graph(&missing).unwrap();
        assert!(!fallback.contains("type = sofa"));
        assert!(fallback.contains("audio.channels = 2"));
        assert_eq!(
            spatial_text.matches("libpipewire-module-filter-chain").count(),
            5
        );
    }

    #[test]
    fn arctis_sink_detection() {
        assert!(is_arctis_sink(
            "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo"
        ));
        assert!(!is_arctis_sink("alsa_output.pci-0000_00_1f.3.analog-stereo"));
        assert!(!is_arctis_sink("coldsteel_game"));
        // Other Arctis models: Nova 7 / 7P / 7X, Nova Elite/Omni, Arctis 5/7.
        for sink in [
            "alsa_output.usb-SteelSeries_Arctis_Nova_7-00.analog-stereo",
            "alsa_output.usb-SteelSeries_Arctis_Nova_7P-00.analog-stereo",
            "alsa_output.usb-SteelSeries_Arctis_Nova_7X-00.analog-stereo",
            "alsa_output.usb-SteelSeries_Arctis_Nova_Elite-00.analog-stereo",
            "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Omni-00.analog-stereo",
            "alsa_output.usb-SteelSeries_Arctis_5-00.analog-stereo",
            "alsa_output.usb-SteelSeries_Arctis_7-00.analog-stereo",
            "alsa_output.usb-SteelSeries_Arctis_Nova_3-00.analog-stereo",
        ] {
            assert!(is_arctis_sink(sink), "expected Arctis sink: {sink}");
        }
        assert!(!is_arctis_sink(
            "alsa_output.usb-Generic_USB_Speakers-00.analog-stereo"
        ));
        assert!(!is_arctis_sink(
            "alsa_output.pci-0000_00_1f.3.analog-stereo.monitor"
        ));
        assert!(!is_arctis_sink(
            "alsa_output.usb-SteelSeries_Arctis_7-00.analog-stereo.monitor"
        ));
        assert!(is_coldsteel_sink("coldsteel_game"));
        let speakers = "alsa_output.pci-0000_00_1f.3.analog-stereo".to_string();
        let arctis = "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo".to_string();
        assert_eq!(
            pick_output_sink(&[speakers.clone(), arctis.clone()], Some(&speakers)).as_deref(),
            Some(arctis.as_str())
        );
        assert_eq!(
            pick_output_sink(&[speakers.clone()], Some("coldsteel_game")).as_deref(),
            Some(speakers.as_str())
        );
        assert_eq!(pick_output_sink(&[], None), None);
        assert!(is_arctis_source(
            "alsa_input.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.mono-fallback"
        ));
        assert!(!is_arctis_source(
            "alsa_input.pci-0000_00_1f.3.analog-stereo"
        ));
        assert!(!is_arctis_source(
            "alsa_input.usb-Generic_USB_Mic-00.analog-stereo"
        ));
        for source in [
            "alsa_input.usb-SteelSeries_Arctis_Nova_7-00.mono-fallback",
            "alsa_input.usb-SteelSeries_Arctis_Nova_7P-00.mono-fallback",
            "alsa_input.usb-SteelSeries_Arctis_Nova_7X-00.mono-fallback",
            "alsa_input.usb-SteelSeries_Arctis_Nova_Elite-00.mono-fallback",
            "alsa_input.usb-SteelSeries_Arctis_Nova_Pro_Omni-00.mono-fallback",
            "alsa_input.usb-SteelSeries_Arctis_5-00.mono-fallback",
            "alsa_input.usb-SteelSeries_Arctis_7-00.mono-fallback",
        ] {
            assert!(is_arctis_source(source), "expected Arctis source: {source}");
        }
        assert!(is_monitor_source(
            "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo.monitor"
        ));
        let internal = "alsa_input.pci-0000_00_1f.3.analog-stereo".to_string();
        let usb = "alsa_input.usb-OtherMic-00.analog-stereo".to_string();
        let arctis =
            "alsa_input.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.mono-fallback".to_string();
        // A selected microphone wins even when an Arctis is attached.
        assert_eq!(
            pick_input_source(&[usb.clone(), arctis.clone()], Some(&usb)),
            Some(usb.clone())
        );
        // No Arctis mic: a real default source is preferred over the first source.
        assert_eq!(
            pick_input_source(&[internal.clone(), usb.clone()], Some(&usb)),
            Some(usb.clone())
        );
        // Monitor and ColdSteel defaults are ignored.
        let monitor = "alsa_output.speakers.monitor".to_string();
        assert_eq!(
            pick_input_source(&[usb.clone(), monitor.clone()], Some(&monitor)),
            Some(usb.clone())
        );
        assert_eq!(
            pick_input_source(&[usb.clone(), "coldsteel_mic".into()], Some("coldsteel_mic")),
            Some(usb.clone())
        );
        // No usable default: first source; empty list: none.
        assert_eq!(
            pick_input_source(&[internal, usb], Some("alsa_input.gone")),
            Some("alsa_input.pci-0000_00_1f.3.analog-stereo".into())
        );
        assert_eq!(pick_input_source(&[], Some("alsa_input.pc")), None);
        assert_eq!(pick_input_source(&[], None), None);
    }

    #[test]
    fn sticky_auto_target_and_mic_do_not_drift_when_coldsteel_is_default() {
        let speakers = "alsa_output.pci-0000_00_1f.3.analog-stereo".to_string();
        let hdmi = "alsa_output.pci-0000_00_02.0.hdmi-stereo".to_string();
        let arctis = "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo"
            .to_string();
        let two_sinks = [speakers.clone(), hdmi.clone()];
        assert_eq!(
            pick_sticky_output_sink(None, Some(&speakers), &two_sinks, Some("coldsteel_game")),
            Some(speakers.clone())
        );
        assert_eq!(
            pick_sticky_output_sink(
                Some(&arctis),
                Some(&speakers),
                &[speakers.clone(), arctis.clone()],
                Some("coldsteel_game"),
            ),
            Some(arctis.clone())
        );
        assert_eq!(
            pick_sticky_output_sink(None, Some("alsa_output.gone"), &two_sinks, None),
            Some(speakers.clone())
        );

        let internal = "alsa_input.pci-0000_00_1f.3.analog-stereo".to_string();
        let usb = "alsa_input.usb-OtherMic-00.analog-stereo".to_string();
        let arctis_mic =
            "alsa_input.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.mono-fallback".to_string();
        assert_eq!(
            pick_sticky_input_source(
                None,
                Some(&usb),
                &[usb.clone(), internal.clone()],
                Some("coldsteel_mic"),
            ),
            Some(usb.clone())
        );
        assert_eq!(
            pick_sticky_input_source(
                Some(&arctis_mic),
                Some(&usb),
                &[usb.clone(), arctis_mic.clone()],
                Some("coldsteel_mic"),
            ),
            Some(usb.clone())
        );
        let sources = [arctis_mic.clone(), usb.clone(), internal.clone()];
        for previous in [&arctis_mic, &internal] {
            assert_eq!(
                pick_sticky_input_source(Some(&arctis_mic), Some(previous), &sources, Some(&usb)),
                Some(usb.clone())
            );
        }
        let remaining = ["coldsteel_mic".into(), "output.monitor".into(), arctis_mic.clone()];
        assert_eq!(
            pick_sticky_input_source(Some(&arctis_mic), Some(&usb), &remaining, Some("coldsteel_mic")),
            Some(arctis_mic)
        );
        assert_eq!(
            pick_sticky_input_source(None, Some(&usb), &remaining[..2], Some("coldsteel_mic")),
            None
        );
    }

    #[test]
    fn unplugged_fixed_outputs_fall_back_until_they_return() {
        let mut saved = MixerState { target: Some("headset".into()), ..MixerState::default() };
        saved.channel_targets.chat = Some("hdmi".into());
        saved.channel_targets.media = Some("speakers".into());
        let targets = |sinks: &[&str]| {
            let sinks: Vec<String> = sinks.iter().map(|s| s.to_string()).collect();
            let state = with_available_targets(&saved, &sinks);
            GraphSpec::from_state(&state, "auto").unwrap().targets
        };
        assert_eq!(targets(&["speakers"]), ["auto", "auto", "speakers", "auto"]);
        assert_eq!(targets(&["speakers", "headset"]), ["headset", "headset", "speakers", "headset"]);
        assert_eq!(
            targets(&["speakers", "headset", "hdmi"]),
            ["headset", "hdmi", "speakers", "headset"]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn microphone_restoration_after_unplug_never_uses_a_monitor_or_virtual_source() {
        let sources = ["speakers.monitor".into(), "coldsteel_mic".into(), "usb".into()];
        assert_eq!(mic_restore_command(&sources, Some("gone")), ["pactl", "set-default-source", "usb"]);
        assert_eq!(mic_restore_command(&sources[..2], Some("gone")), ["wpctl", "clear-default", "1"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_game_can_take_the_default_and_rebuild_preserves_the_original() {
        let dir = temp_dir("default-sink");
        let mut daemon = MixerDaemon::new(Some(dir.join("mixer.json")), None, None);
        daemon.cache_path = dir.join("device-cache.json");
        daemon.state.channel_targets.game = Some("speakers".into());
        let spec = GraphSpec::from_state(&daemon.state, "headset").unwrap();
        assert_eq!(daemon.graph_default(Some("headset"), &spec), None);
        assert_eq!(daemon.graph_default(None, &spec), None);
        assert_eq!(daemon.graph_default(Some("speakers"), &spec).as_deref(), Some("coldsteel_game"));

        daemon.target = Some("headset".into());
        let next = GraphSpec::uniform("hdmi").unwrap();
        assert_eq!(daemon.graph_default(Some("coldsteel_game"), &next).as_deref(), Some("coldsteel_game"));
        assert_eq!(daemon.restore_sink(Some("coldsteel_game")), Some("speakers"));
        assert_eq!(daemon.restore_sink(Some("headset")), None);
        assert_eq!(daemon.graph_default(Some("hdmi"), &next), None);
        assert_eq!(daemon.restore_sink(Some("coldsteel_game")), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dial_tracks_a_master_change_with_all_channels_overridden() {
        let dir = temp_dir("dial-master");
        let mut daemon = MixerDaemon::new(Some(dir.join("mixer.json")), None, None);
        daemon.cache_path = dir.join("device-cache.json");
        let graph = GraphSpec::uniform("speakers").unwrap();
        daemon.graph_key = Some(render_graph(&graph).unwrap());
        daemon.target = Some("old-master".into());
        assert!(!daemon.install_graph("headset".into(), graph).unwrap());
        daemon.pending = Some(PendingDial::Volume { raw: 28 });
        let mut write = None;
        daemon.flush_dial(|sink, percent| {
            write = Some((sink.to_string(), percent));
            Ok(())
        });
        assert_eq!(write, Some(("headset".into(), 50)));
    }

    #[test]
    fn pactl_percent_and_stream_routing() {
        assert_eq!(
            parse_pactl_percent("Volume: mono: 65536 / 100% / 0.00 dB"),
            Some(100)
        );
        assert_eq!(
            parse_pactl_percent(
                "Volume: front-left: 47841 /  73% / -8.20 dB,   front-right: 47841 /  73% / -8.20 dB"
            ),
            Some(73)
        );
        let sinks = HashMap::from([
            (299, "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo".into()),
            (12614, "coldsteel_game".into()),
            (12618, "coldsteel_media".into()),
        ]);
        let inputs = json!([
            {
                "index": 1,
                "sink": 299,
                "properties": { "node.name": "coldsteel_game_out" }
            },
            {
                "index": 2,
                "sink": 12618,
                "properties": {
                    "application.name": "Firefox",
                    "application.process.binary": "firefox"
                }
            },
            {
                "index": 3,
                "sink": 12614,
                "properties": { "media.name": "loopback-12614" }
            },
            {
                "index": 4,
                "sink": 12618,
                "properties": { "application.name": "Spotify", "media.name": "song" }
            },
            {
                "index": 5,
                "sink": 12618,
                "properties": { "media.name": "raw stream" }
            }
        ]);
        let streams = parse_playback_streams(&inputs, &sinks);
        assert_eq!(streams.len(), 3);
        assert_eq!(streams[0].name, "Firefox");
        assert_eq!(streams[0].app_key.as_deref(), Some("firefox"));
        assert_eq!(streams[0].channel.as_deref(), Some("media"));
        assert_eq!(streams[1].name, "Spotify");
        assert_eq!(streams[1].app_key.as_deref(), Some("Spotify"));
        // Missing app properties keep a display fallback but no persistable key.
        assert_eq!(streams[2].name, "raw stream");
        assert_eq!(streams[2].app_key, None);
        assert_eq!(channel_for_sink("coldsteel_chat"), Some("chat"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn graph_rebuild_reconnects_assigned_streams_but_keeps_manual_moves() {
        let routes = BTreeMap::from([("music".to_owned(), "media".to_owned())]);
        let mut seen = SeenRoutes::new();
        let inputs = json!([
            {"index": 1, "sink": 10, "properties": {"application.name": "music"}},
            {"index": 2, "sink": 10, "properties": {"application.name": "music"}}
        ]);
        let sinks = HashMap::from([(10, "coldsteel_media".into())]);
        let mut streams = parse_playback_streams(&inputs, &sinks);
        route_streams(streams.clone(), &routes, &mut seen, |_, _| panic!("already routed"));
        streams[1].sink = "speakers".into();
        retain_manual_routes(&mut seen, &streams);
        streams[0].sink = "speakers".into();
        let mut moves = Vec::new();
        route_streams(streams, &routes, &mut seen, |index, _| {
            moves.push(index);
            Ok(())
        });
        assert_eq!(moves, [1]);
    }

    #[test]
    fn saved_route_changes_only_move_affected_apps_and_retry_failures() {
        let mut routes = BTreeMap::from([
            ("firefox".to_string(), "game".to_string()),
            ("Spotify".to_string(), "media".to_string()),
        ]);
        let streams = vec![
            StreamInfo {
                index: 2,
                sink: "alsa_output.speakers".into(),
                channel: None,
                name: "Firefox".into(),
                app_key: Some("firefox".into()),
            },
            StreamInfo {
                index: 5,
                sink: "coldsteel_game".into(),
                channel: Some("game".into()),
                name: "Firefox".into(),
                app_key: Some("firefox".into()),
            },
            StreamInfo {
                index: 6,
                sink: "coldsteel_chat".into(),
                channel: Some("chat".into()),
                name: "Spotify".into(),
                app_key: Some("Spotify".into()),
            },
            StreamInfo {
                index: 7,
                sink: "alsa_output.speakers".into(),
                channel: None,
                name: "App".into(),
                app_key: None,
            },
        ];
        let mut seen = HashMap::new();
        let mut scan = |streams, routes: &BTreeMap<_, _>, fail| {
            let mut moves = Vec::new();
            route_streams(streams, routes, &mut seen, |index, sink| {
                moves.push((index, sink.to_string()));
                if fail { Err("busy".into()) } else { Ok(()) }
            });
            moves
        };
        assert_eq!(
            scan(streams.clone(), &routes, false),
            [(2, "coldsteel_game".to_string()), (6, "coldsteel_media".to_string())]
        );
        // Spotify's manual move back to Chat is unrelated to Firefox's new rule.
        routes.insert("firefox".into(), "chat".into());
        let changed = [(2, "coldsteel_chat".to_string()), (5, "coldsteel_chat".to_string())];
        assert_eq!(scan(streams.clone(), &routes, true), changed);
        assert_eq!(scan(streams.clone(), &routes, false), changed);
        assert!(scan(streams.clone(), &routes, false).is_empty());
        routes.remove("firefox");
        assert!(scan(streams.clone(), &routes, false).is_empty());
        routes.insert("firefox".into(), "chat".into());
        assert_eq!(scan(streams, &routes, false), changed);
    }

    #[test]
    fn set_app_route_and_mic_suppression_edit_state() {
        let dir = temp_dir("stateedits");
        let path = dir.join("mixer.json");
        let state = set_app_route(&path, " firefox ", "media").unwrap();
        assert_eq!(
            state.app_routes.get("firefox").map(String::as_str),
            Some("media")
        );
        assert!(set_app_route(&path, "firefox", "bogus").is_err());
        assert!(set_app_route(&path, "   ", "game").is_err());
        let cleared = set_app_route(&path, "firefox", "").unwrap();
        assert!(cleared.app_routes.is_empty());

        let enabled = set_mic_noise_suppression(&path, true).unwrap();
        assert!(enabled.mic_noise_suppression);
        assert!(load_mixer_state(&path).mic_noise_suppression);
        let disabled = set_mic_noise_suppression(&path, false).unwrap();
        assert!(!disabled.mic_noise_suppression);
    }

    #[test]
    fn set_channel_preset_uses_user_presets_and_preserves_spatial() {
        let dir = temp_dir("userpreset");
        let state_path = dir.join("mixer.json");
        let mut state = MixerState::default();
        state.sonar.game.spatial = true;
        state.sonar.game.spatial_distance = 2.5;
        state.sonar.game.spatial_immersion = 0.8;
        let azimuth = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
        state.sonar.game.spatial_azimuth = azimuth;
        save_mixer_state(&state_path, &state).unwrap();

        let mut fx = ChannelFx::flat();
        fx.bass = 4.0;
        fx.voice = -2.0;
        let lib_path = state_path.with_file_name("presets.json");
        assert_eq!(lib_path, dir.join("presets.json"));
        crate::presets::save_preset(&lib_path, "game", "My Footsteps", &fx, false).unwrap();

        let updated = set_channel_preset(&state_path, "game", "My Footsteps").unwrap();
        assert_eq!(updated.sonar.game.preset, "My Footsteps");
        assert_eq!(updated.sonar.game.bass, 4.0);
        assert_eq!(updated.sonar.game.voice, -2.0);
        assert!(updated.sonar.game.spatial);
        assert_eq!(updated.sonar.game.spatial_distance, 2.5);
        assert_eq!(updated.sonar.game.spatial_immersion, 0.8);
        assert_eq!(updated.sonar.game.spatial_azimuth, azimuth);

        let flat = set_channel_preset(&state_path, "game", "Flat").unwrap();
        assert_eq!(flat.sonar.game.preset, "Flat");
        assert!(flat.sonar.game.spatial);
        let builtin = set_channel_preset(&state_path, "game", "FPS Footsteps").unwrap();
        assert_eq!(builtin.sonar.game.preset, "FPS Footsteps");
        assert!(builtin.sonar.game.spatial);

        let err = set_channel_preset(&state_path, "game", "Nope").unwrap_err();
        assert!(err.contains("unknown game preset"), "{err}");

        crate::presets::delete_preset(&lib_path, "game", "My Footsteps").unwrap();
        assert!(set_channel_preset(&state_path, "game", "My Footsteps").is_err());
        assert!(crate::presets::delete_preset(&lib_path, "game", "My Footsteps").is_err());
        assert!(crate::presets::delete_preset(&lib_path, "game", "Flat").is_err());
    }

    #[test]
    fn mic_suppression_graph_renders_only_when_available() {
        let fx = ChannelFx::flat();
        let plain = render_mic_graph(&fx, false, true);
        assert!(!plain.contains("librnnoise_ladspa"));
        assert!(plain.contains("output = \"in:Out\" input = \"f0:In\""));
        assert_eq!(render_mic_graph(&fx, true, false), plain);
        assert_eq!(render_mic_graph(&fx, false, false), plain);

        let processed = render_mic_graph(&fx, true, true);
        assert!(processed.contains(
            "{ type = ladspa name = ns plugin = \"librnnoise_ladspa\" label = noise_suppressor_mono control = { \"VAD Threshold (%)\" = 50.0 } }"
        ));
        assert!(processed.contains("output = \"in:Out\" input = \"ns:Input\""));
        assert!(processed.contains("output = \"ns:Output\" input = \"f0:In\""));
        assert!(!processed.contains("output = \"in:Out\" input = \"f0:In\""));

        let mut spec = GraphSpec::uniform(
            "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo",
        )
        .unwrap();
        spec.mic_source =
            Some("alsa_input.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.mono-fallback".into());
        spec.mic_suppression = true;
        let rendered = render_graph(&spec).unwrap();
        assert_eq!(
            rendered.contains("librnnoise_ladspa"),
            rnnoise_ladspa_available()
        );
        assert_eq!(
            rendered.contains("audio.rate = 48000"),
            rnnoise_ladspa_available()
        );
        assert_eq!(mic_rate_props(true, true), " audio.rate = 48000");
        assert_eq!(mic_rate_props(true, false), "");
        assert_eq!(mic_rate_props(false, true), "");
    }

    #[test]
    fn rnnoise_ladspa_search_uses_ladspa_directories() {
        let dir = temp_dir("ladspa");
        let path = dir.join(RNNOISE_LADSPA_FILE);
        let path = path.to_string_lossy().into_owned();
        assert!(!rnnoise_ladspa_paths_available(&[path.as_str()]));
        fs::write(&path, b"").unwrap();
        assert!(rnnoise_ladspa_paths_available(&[path.as_str()]));
    }

    #[test]
    fn fingerprint_tracks_mic_macros_and_render_precision() {
        let target = "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo";
        let mut base = GraphSpec::uniform(target).unwrap();
        base.mic_source = Some("alsa_input.test.mono".into());
        let base_key = render_graph(&base).unwrap();

        let mut with_bass = base.clone();
        with_bass.mic_fx.bass = 2.0;
        assert_ne!(render_graph(&with_bass).unwrap(), base_key);

        let mut with_freq = base.clone();
        with_freq.mic_fx.filters[0].freq += 0.01;
        assert_ne!(render_graph(&with_freq).unwrap(), base_key);

        let mut with_q = base.clone();
        with_q.mic_fx.filters[0].q += 0.001;
        assert_ne!(render_graph(&with_q).unwrap(), base_key);

        let mut with_gain = base.clone();
        with_gain.fx[0].filters[0].gain += 0.01;
        assert_ne!(render_graph(&with_gain).unwrap(), base_key);
    }

    #[test]
    fn graph_spec_clamps_fx_and_lists_filter_graph_libraries() {
        let target = "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo";
        let mut state = MixerState::default();
        state.sonar.game.bass = 99.0;
        state.sonar.game.filters[0].freq = f32::NAN;
        state.sonar.mic.voice = f32::INFINITY;
        let spec = GraphSpec::from_state(&state, target).unwrap();
        assert_eq!(spec.fx[0].bass, 12.0);
        assert_eq!(spec.fx[0].filters[0].freq, 1000.0);
        assert_eq!(spec.mic_fx.voice, 0.0);
        let config = render_graph(&spec).unwrap();
        for lib in [
            "filter.graph = filter-graph/libspa-filter-graph",
            "filter.graph.plugin.builtin = filter-graph/libspa-filter-graph-plugin-builtin",
            "filter.graph.plugin.ladspa = filter-graph/libspa-filter-graph-plugin-ladspa",
            "filter.graph.plugin.sofa = filter-graph/libspa-filter-graph-plugin-sofa",
        ] {
            assert!(config.contains(lib), "missing spa-lib mapping: {lib}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn daemon_desired_target_prefers_override_then_state() {
        let dir = temp_dir("target");
        let mut daemon = MixerDaemon::new(
            Some(dir.join("mixer.json")),
            Some(dir.join("pipewire.conf")),
            None,
        );
        let mut state = MixerState::default();
        node_ids(&[]).unwrap();
        let sinks = ["state-sink".to_string(), "cli-sink".to_string()];
        state.target = Some("state-sink".into());
        assert_eq!(daemon.desired_target(&state, &sinks).unwrap(), "state-sink");
        daemon.target_override = Some("cli-sink".into());
        assert_eq!(daemon.desired_target(&state, &sinks).unwrap(), "cli-sink");
        // A lingering channel would wait for it in silence.
        assert!(daemon.desired_target(&state, &sinks[..1]).is_err());
        daemon.target_override = Some("coldsteel_chat".into());
        assert!(daemon.desired_target(&state, &sinks).is_err());
        assert_eq!(parse_dial_mode("volume").unwrap(), DialMode::Volume);
        assert!(parse_dial_mode("bogus").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn output_in_use_is_published_until_the_daemon_stops() {
        let dir = temp_dir("output-in-use");
        let mut daemon = MixerDaemon::new(Some(dir.join("mixer.json")), None, None);
        daemon.cache_path = dir.join("device-cache.json");
        let path = output_in_use_path(&daemon.cache_path);
        daemon.use_output("speakers".into());
        assert_eq!(output_in_use(&path).as_deref(), Some("speakers"));
        daemon.use_output("headset".into());
        assert_eq!(output_in_use(&path).as_deref(), Some("headset"));
        drop(daemon);
        assert_eq!(output_in_use(&path), None);
        // Left behind by a daemon that was killed.
        fs::write(&path, format!("{}\nspeakers", i32::MAX)).unwrap();
        assert_eq!(output_in_use(&path), None);
    }

    #[test]
    fn hosted_lock_wait_is_cancellable_and_takes_over_only_after_release() {
        let dir = temp_dir("hosted-lock");
        let path = dir.join("mixer.lock");
        let open = || open_lock_file(&path).unwrap();
        let owner = open();
        owner.try_lock().unwrap();
        let stop = AtomicBool::new(false);
        let cancelled = wait_for_daemon_lock(open(), &stop, || stop.store(true, Ordering::Relaxed));
        assert!(cancelled.unwrap().is_none());
        stop.store(false, Ordering::Relaxed);
        let mut owner = Some(owner);
        let acquired = wait_for_daemon_lock(open(), &stop, || drop(owner.take().unwrap()))
            .unwrap()
            .unwrap();
        assert!(owner.is_none());
        assert!(matches!(open().try_lock(), Err(fs::TryLockError::WouldBlock)));
        drop(acquired);
        open().try_lock().unwrap();
    }

    #[test]
    fn gg_handoff_leaves_the_dial_and_icon_alone() {
        use crate::device::tests::{test_device, MockTransport};

        let mock = MockTransport::new();
        let writes = mock.shared_writes();
        let (dir, device) = test_device(mock);
        let mut daemon = MixerDaemon::new(Some(dir.join("mixer.json")), None, None);
        daemon.device = Some(device);
        daemon.state.dial_mode = DialMode::Chatmix;

        // Starting beside GG, including a mode change, must not change the hardware.
        daemon.sync_dial(false).unwrap();
        daemon.state.dial_mode = DialMode::Volume;
        daemon.sync_dial(false).unwrap();
        daemon.handle_device_event(Event::Volume { raw: 10 });
        assert!(daemon.pending.is_none());
        assert!(writes.lock().unwrap().is_empty());

        // GG exits; ColdSteel can take over. A later GG start cancels queued input.
        daemon.state.dial_mode = DialMode::Chatmix;
        daemon.sync_dial(true).unwrap();
        daemon.handle_device_event(Event::ChatMix { game: 48, chat: 100 });
        assert!(daemon.pending.is_some());
        daemon.sync_dial(false).unwrap();
        assert!(daemon.pending.is_none());
        daemon.handle_device_event(Event::ChatMix { game: 30, chat: 100 });
        assert!(daemon.pending.is_none());
        daemon.release_dial(true);
        let frames = writes.lock().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0][..3], [0x06, 0x49, 1]);
        assert_eq!(frames[1][..3], [0x06, 0x8d, 1]);
    }

    #[test]
    fn exit_rechecks_gg_before_clearing_owned_dial_modes() {
        use crate::device::tests::{test_device, MockTransport};

        for available_at_exit in [false, true] {
            let mock = MockTransport::new();
            let writes = mock.shared_writes();
            let (dir, device) = test_device(mock);
            let mut daemon = MixerDaemon::new(Some(dir.join("mixer.json")), None, None);
            daemon.device = Some(device);
            daemon.sync_dial(true).unwrap();
            writes.lock().unwrap().clear();
            daemon.release_dial(available_at_exit);
            let frames = writes.lock().unwrap();
            if available_at_exit {
                assert_eq!(frames.len(), 2);
                assert_eq!(frames[0][..3], [0x06, 0x49, 0]);
                assert_eq!(frames[1][..3], [0x06, 0x8d, 0]);
            } else {
                assert!(frames.is_empty());
            }
        }
    }

    #[test]
    fn flush_dial_preserves_concurrent_edits() {
        let dir = temp_dir("dial");
        let state_path = dir.join("mixer.json");
        let conf_path = dir.join("pipewire.conf");
        save_mixer_state(&state_path, &MixerState::default()).unwrap();
        let mut daemon = MixerDaemon::new(Some(state_path.clone()), Some(conf_path), None);
        update_mixer_state(&state_path, |state| {
            state.target = Some("speakers".into());
            state.channels.media = 25;
        })
        .unwrap();
        daemon.pending = Some(PendingDial::Chatmix { game: 100, chat: 35 });
        daemon.last_dial = Instant::now() - Duration::from_secs(1);
        daemon.flush_dial(set_sink_volume);
        let state = load_mixer_state(&state_path);
        assert_eq!(state.target.as_deref(), Some("speakers"));
        assert_eq!(state.channels.media, 25);
        assert_eq!((state.channels.game, state.channels.chat), (100, 35));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn flush_dial_does_not_mask_concurrent_edits() {
        let dir = temp_dir("dialmask");
        let state_path = dir.join("mixer.json");
        let conf_path = dir.join("pipewire.conf");
        save_mixer_state(
            &state_path,
            &MixerState {
                target: Some("test-sink".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let mut daemon = MixerDaemon::new(Some(state_path.clone()), Some(conf_path), None);
        daemon.graph_key = Some("running".into());
        // External edit that would be hidden if flush_dial advanced last_content.
        update_mixer_state(&state_path, |state| {
            state.channels.media = 25;
            state.dial_mode = DialMode::Volume;
        })
        .unwrap();
        daemon.pending = Some(PendingDial::Chatmix { game: 100, chat: 35 });
        daemon.last_dial = Instant::now() - Duration::from_secs(1);
        daemon.flush_dial(set_sink_volume);
        let written = load_mixer_state(&state_path);
        assert_eq!(written.channels.media, 25);
        assert_eq!(written.dial_mode, DialMode::Volume);
        assert_eq!((written.channels.game, written.channels.chat), (100, 35));
        assert_ne!(
            daemon.last_content.as_deref(),
            Some(fs::read(&state_path).unwrap().as_slice())
        );
        daemon.poll_state_file();
        assert_eq!(daemon.state.channels.media, 25);
        assert_eq!(daemon.state.dial_mode, DialMode::Volume);
    }

    #[test]
    fn graph_fields_differ_only_for_graph_inputs() {
        let base = MixerState::default();
        let mut channels = base.clone();
        channels.channels.game = 10;
        channels.dial_mode = DialMode::Volume;
        assert!(!graph_fields_differ(&base, &channels));
        let mut target = base.clone();
        target.target = Some("speakers".into());
        assert!(graph_fields_differ(&base, &target));
        let mut route = base.clone();
        route.app_routes.insert("firefox".into(), "media".into());
        assert!(graph_fields_differ(&base, &route));
        let mut suppress = base.clone();
        suppress.mic_noise_suppression = true;
        assert!(graph_fields_differ(&base, &suppress));
        let mut sonar = base.clone();
        sonar.sonar.game.spatial = true;
        assert!(graph_fields_differ(&base, &sonar));
        let mut channel_targets = base.clone();
        channel_targets.channel_targets.game = Some("speakers".into());
        assert!(graph_fields_differ(&base, &channel_targets));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn poll_state_file_skips_unchanged_file_and_reads_changes() {
        let dir = temp_dir("pollmeta");
        let state_path = dir.join("mixer.json");
        let conf_path = dir.join("pipewire.conf");
        save_mixer_state(
            &state_path,
            &MixerState {
                target: Some("test-sink".into()),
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
        let mut daemon = MixerDaemon::new(Some(state_path.clone()), Some(conf_path), None);
        daemon.graph_key = Some("running".into());
        daemon.state.channels.game = 55;
        daemon.poll_state_file();
        assert_eq!(daemon.state.channels.game, 55, "unchanged file must not be re-read");
        update_mixer_state(&state_path, |state| {
            state.channels.game = 7;
        })
        .unwrap();
        daemon.poll_state_file();
        assert_eq!(daemon.state.channels.game, 7);
    }

    #[test]
    fn check_state_json_shape_is_serializable() {
        let value = json!({"state": MixerState::default(), "channels": Channels::default()});
        assert!(value["state"]["dial_mode"] == "chatmix");
    }

    #[test]
    fn device_cache_round_trips_atomically_and_respects_freshness() {
        use crate::protocol::{Battery, SpareBattery};

        let dir = temp_dir("devicecache");
        let path = dir.join("device-cache.json");
        let cache = DeviceCache {
            pid: 42,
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
                auto_off: 1,
                bluetooth_default: true,
                bluetooth_call: 0,
                wireless_mode: 1,
                transparent_level: 3,
                mic_muted: false,
            }),
            audio: Some(AudioSettings {
                gain_high: false,
                eq_preset: 1,
                eq_bands: [0.0; 10],
                mic_volume: 4,
                sidetone: 3,
                volume_attenuation: 20,
            }),
            ux: Some(UxSettings {
                dim_timer: 1,
                oled_brightness: 6,
                homescreen: 1,
            }),
            error: None,
        };
        write_device_cache(&path, &cache).unwrap();
        assert_eq!(read_device_cache(&path), Some(cache.clone()));
        let tmp_leftovers: Vec<_> = fs::read_dir(&*dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(tmp_leftovers.is_empty());
        assert!(cache.is_fresh(10_000));
        assert!(cache.is_fresh(10_000 + DEVICE_CACHE_MAX_AGE_MS));
        assert!(!cache.is_fresh(10_000 + DEVICE_CACHE_MAX_AGE_MS + 1));
        assert!(cache.is_fresh(12_000));
        // Far-future timestamps are rejected rather than trusted forever.
        assert!(!cache.is_fresh(5_000));

        let offline = DeviceCache {
            pid: 42,
            updated_ms: 20_000,
            connected: false,
            status: None,
            audio: None,
            ux: None,
            error: Some("base station disconnected".into()),
        };
        write_device_cache(&path, &offline).unwrap();
        assert_eq!(read_device_cache(&path), Some(offline));

        fs::write(&path, b"{not json").unwrap();
        assert!(read_device_cache(&path).is_none());
        remove_device_cache(&path);
        assert!(read_device_cache(&path).is_none());
    }
}
