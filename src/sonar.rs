//! Sonar-style per-channel sound profiles and parametric EQ.
//!
//! SteelSeries Sonar keeps a separate preset list for Game, Chat, Media, Aux
//! and Mic because those streams are used for different jobs: footsteps,
//! voice comms, movies, music, and the user's own microphone. Each preset is
//! a 10-band parametric EQ plus, on the playback channels, Bass / Voice /
//! Treble macros.

use serde::{Deserialize, Serialize};

pub const SONAR_CHANNELS: [&str; 5] = ["game", "chat", "media", "aux", "mic"];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilterType {
    Peaking,
    LowShelf,
    HighShelf,
    LowPass,
    HighPass,
    Notch,
}

impl FilterType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Peaking => "Peaking EQ",
            Self::LowShelf => "Low Shelf",
            Self::HighShelf => "High Shelf",
            Self::LowPass => "Low Pass",
            Self::HighPass => "High Pass",
            Self::Notch => "Notch",
        }
    }

    pub fn pipewire_label(self) -> &'static str {
        match self {
            Self::Peaking => "bq_peaking",
            Self::LowShelf => "bq_lowshelf",
            Self::HighShelf => "bq_highshelf",
            Self::LowPass => "bq_lowpass",
            Self::HighPass => "bq_highpass",
            Self::Notch => "bq_notch",
        }
    }
}

impl Default for FilterType {
    fn default() -> Self {
        Self::Peaking
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqFilter {
    pub enabled: bool,
    pub kind: FilterType,
    pub freq: f32,
    pub q: f32,
    pub gain: f32,
}

impl Default for EqFilter {
    fn default() -> Self {
        Self {
            enabled: false,
            kind: FilterType::Peaking,
            freq: 1000.0,
            q: 0.7071,
            gain: 0.0,
        }
    }
}

impl EqFilter {
    pub fn clamp(&mut self) {
        if !self.freq.is_finite() {
            self.freq = 1000.0;
        }
        if !self.q.is_finite() {
            self.q = 0.7071;
        }
        if !self.gain.is_finite() {
            self.gain = 0.0;
        }
        self.freq = self.freq.clamp(20.0, 20_000.0);
        self.q = self.q.clamp(0.5, 10.0);
        self.gain = self.gain.clamp(-12.0, 12.0);
    }
}

fn finite_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(-12.0, 12.0)
    } else {
        0.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelFx {
    pub preset: String,
    pub bass: f32,
    pub voice: f32,
    pub treble: f32,
    pub spatial: bool,
    /// Virtual speaker distance for HRTF spatial audio. PipeWire Radius, default 1.0.
    pub spatial_distance: f32,
    /// 0.0 performance (tighter front) .. 1.0 immersion (stronger surround).
    pub spatial_immersion: f32,
    /// Virtual speaker azimuths: FL, FR, FC, RL, RR, SL, SR. 0° ahead, 90° left.
    pub spatial_azimuth: [f32; 7],
    pub filters: [EqFilter; 10],
}

pub const SPATIAL_SPEAKERS: [&str; 7] = ["FL", "FR", "FC", "RL", "RR", "SL", "SR"];

pub fn default_spatial_azimuth() -> [f32; 7] {
    [30.0, 330.0, 0.0, 150.0, 210.0, 90.0, 270.0]
}

impl Default for ChannelFx {
    fn default() -> Self {
        Self::flat()
    }
}

impl ChannelFx {
    pub fn flat() -> Self {
        let freqs = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
        let mut filters = [EqFilter::default(); 10];
        for (i, freq) in freqs.iter().enumerate() {
            filters[i] = EqFilter {
                enabled: true,
                kind: if i == 0 {
                    FilterType::LowShelf
                } else if i == 9 {
                    FilterType::HighShelf
                } else {
                    FilterType::Peaking
                },
                freq: *freq,
                q: 0.7071,
                gain: 0.0,
            };
        }
        Self {
            preset: "Flat".into(),
            bass: 0.0,
            voice: 0.0,
            treble: 0.0,
            spatial: false,
            spatial_distance: 1.0,
            spatial_immersion: 0.5,
            spatial_azimuth: default_spatial_azimuth(),
            filters,
        }
    }

    pub fn clamp(&mut self) {
        self.bass = finite_gain(self.bass);
        self.voice = finite_gain(self.voice);
        self.treble = finite_gain(self.treble);
        if !self.spatial_distance.is_finite() || self.spatial_distance <= 0.0 {
            self.spatial_distance = 1.0;
        }
        self.spatial_distance = self.spatial_distance.clamp(0.2, 8.0);
        if !self.spatial_immersion.is_finite() {
            self.spatial_immersion = 0.5;
        }
        self.spatial_immersion = self.spatial_immersion.clamp(0.0, 1.0);
        let defaults = default_spatial_azimuth();
        for (i, azimuth) in self.spatial_azimuth.iter_mut().enumerate() {
            if !azimuth.is_finite() {
                *azimuth = defaults[i];
            }
            *azimuth = azimuth.rem_euclid(360.0);
        }
        if self.preset.trim().is_empty() {
            self.preset = "Custom".into();
        }
        for filter in &mut self.filters {
            filter.clamp();
        }
    }

    /// Playback macros become extra shelf/peak filters after the 10-band EQ.
    pub fn graph_filters(&self) -> Vec<EqFilter> {
        let mut out: Vec<EqFilter> = self
            .filters
            .iter()
            .copied()
            .filter(|f| f.enabled)
            .collect();
        for filter in &mut out {
            filter.clamp();
        }
        let bass = finite_gain(self.bass);
        let voice = finite_gain(self.voice);
        let treble = finite_gain(self.treble);
        if bass.abs() >= 0.05 {
            out.push(EqFilter {
                enabled: true,
                kind: FilterType::LowShelf,
                freq: 100.0,
                q: 0.7071,
                gain: bass,
            });
        }
        if voice.abs() >= 0.05 {
            out.push(EqFilter {
                enabled: true,
                kind: FilterType::Peaking,
                freq: 1500.0,
                q: 1.0,
                gain: voice,
            });
        }
        if treble.abs() >= 0.05 {
            out.push(EqFilter {
                enabled: true,
                kind: FilterType::HighShelf,
                freq: 8000.0,
                q: 0.7071,
                gain: treble,
            });
        }
        if out.is_empty() {
            out.push(EqFilter {
                enabled: true,
                kind: FilterType::Peaking,
                freq: 1000.0,
                q: 0.7071,
                gain: 0.0,
            });
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SonarFx {
    pub game: ChannelFx,
    pub chat: ChannelFx,
    pub media: ChannelFx,
    pub aux: ChannelFx,
    pub mic: ChannelFx,
}

impl Default for SonarFx {
    fn default() -> Self {
        Self {
            game: ChannelFx::flat(),
            chat: ChannelFx::flat(),
            media: ChannelFx::flat(),
            aux: ChannelFx::flat(),
            mic: ChannelFx::flat(),
        }
    }
}

impl SonarFx {
    pub fn get(&self, channel: &str) -> Option<&ChannelFx> {
        match channel {
            "game" => Some(&self.game),
            "chat" => Some(&self.chat),
            "media" => Some(&self.media),
            "aux" => Some(&self.aux),
            "mic" => Some(&self.mic),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, channel: &str) -> Option<&mut ChannelFx> {
        match channel {
            "game" => Some(&mut self.game),
            "chat" => Some(&mut self.chat),
            "media" => Some(&mut self.media),
            "aux" => Some(&mut self.aux),
            "mic" => Some(&mut self.mic),
            _ => None,
        }
    }

    pub fn clamp(&mut self) {
        self.game.clamp();
        self.chat.clamp();
        self.media.clamp();
        self.aux.clamp();
        self.mic.clamp();
    }
}

#[derive(Clone, Copy)]
struct StaticFx {
    preset: &'static str,
    bass: f32,
    voice: f32,
    treble: f32,
    filters: [EqFilter; 10],
}

impl StaticFx {
    fn to_fx(self) -> ChannelFx {
        ChannelFx {
            preset: self.preset.to_string(),
            bass: self.bass,
            voice: self.voice,
            treble: self.treble,
            spatial: false,
            spatial_distance: 1.0,
            spatial_immersion: 0.5,
            spatial_azimuth: default_spatial_azimuth(),
            filters: self.filters,
        }
    }
}

include!("sonar_presets.rs");

pub fn preset_names(channel: &str) -> Vec<&'static str> {
    let mut names = vec!["Flat", "Custom"];
    for (vad, preset) in catalog() {
        if *vad == channel && preset.preset != "Flat" && !names.contains(&preset.preset) {
            names.push(preset.preset);
        }
    }
    names
}

pub fn preset_fx(channel: &str, name: &str) -> Option<ChannelFx> {
    if name == "Flat" {
        return Some(ChannelFx::flat());
    }
    catalog()
        .iter()
        .find(|(vad, preset)| *vad == channel && preset.preset == name)
        .map(|(_, preset)| preset.to_fx())
}

pub fn channel_purpose(channel: &str) -> &'static str {
    match channel {
        "game" => "Game presets are tuned per title: footsteps, gunfire, and positional cues.",
        "chat" => "Chat presets shape incoming voices from Discord, Teams, and in-game comms.",
        "media" => "Media presets are for movies, streams, and video: dialog vs immersion.",
        "aux" => "Aux presets are for music and everything else that is not Game, Chat, or Media.",
        "mic" => "Mic presets shape your outgoing voice: nasal cut, broadcast, walkie-talkie.",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_presets_include_title_and_footstep_modes() {
        let names = preset_names("game");
        assert!(names.contains(&"Cyberpunk 2077"));
        assert!(names.contains(&"FPS Footsteps"));
        assert!(names.contains(&"COD Warzone"));
        let cyber = preset_fx("game", "Cyberpunk 2077").unwrap();
        assert_eq!(cyber.bass, 3.8);
        assert!(cyber.filters.iter().any(|f| f.enabled && f.gain > 0.0));
    }

    #[test]
    fn channel_catalogs_are_distinct() {
        assert!(preset_names("chat").contains(&"Walkie Talkie"));
        assert!(preset_names("media").contains(&"Movie: Immersion"));
        assert!(preset_names("aux").contains(&"Music: Deep Bass"));
        assert!(preset_names("mic").contains(&"Less Nasal"));
        assert!(!preset_names("chat").contains(&"Cyberpunk 2077"));
    }

    #[test]
    fn clamp_sanitizes_non_finite_filters_and_macros() {
        let mut fx = ChannelFx::flat();
        fx.bass = f32::NAN;
        fx.voice = f32::INFINITY;
        fx.treble = f32::NEG_INFINITY;
        fx.filters[0].freq = f32::NAN;
        fx.filters[0].q = f32::INFINITY;
        fx.filters[0].gain = f32::NAN;
        fx.filters[1].freq = 1.0;
        fx.filters[1].q = 100.0;
        fx.filters[1].gain = 99.0;
        fx.clamp();
        assert_eq!(fx.bass, 0.0);
        assert_eq!(fx.voice, 0.0);
        assert_eq!(fx.treble, 0.0);
        assert_eq!(fx.filters[0].freq, 1000.0);
        assert_eq!(fx.filters[0].q, 0.7071);
        assert_eq!(fx.filters[0].gain, 0.0);
        assert_eq!(fx.filters[1].freq, 20.0);
        assert_eq!(fx.filters[1].q, 10.0);
        assert_eq!(fx.filters[1].gain, 12.0);
    }

    #[test]
    fn graph_filters_skips_disabled_and_clamps_values() {
        let mut fx = ChannelFx::flat();
        for filter in &mut fx.filters {
            filter.enabled = false;
        }
        fx.bass = f32::INFINITY;
        fx.voice = 3.0;
        let out = fx.graph_filters();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, FilterType::Peaking);
        assert_eq!(out[0].freq, 1500.0);
        assert_eq!(out[0].gain, 3.0);

        let mut flat = ChannelFx::flat();
        for filter in &mut flat.filters {
            filter.enabled = false;
        }
        let passthrough = flat.graph_filters();
        assert_eq!(passthrough.len(), 1);
        assert_eq!(passthrough[0].gain, 0.0);
        assert_eq!(passthrough[0].freq, 1000.0);

        let mut raw = ChannelFx::flat();
        raw.filters[0].freq = f32::NAN;
        raw.filters[0].q = 100.0;
        raw.filters[0].gain = f32::NAN;
        let clamped = raw.graph_filters();
        assert_eq!(clamped[0].freq, 1000.0);
        assert_eq!(clamped[0].q, 10.0);
        assert_eq!(clamped[0].gain, 0.0);
    }
}
