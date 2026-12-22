//! SteelSeries Arctis Nova Pro Wireless wire protocol.
//!
//! Frames are 64-byte HID reports on USB interface 4 (usage page 0xffc0):
//! `[0x06][command][payload...]`. Commands use report id 0x06; unsolicited
//! events use report id 0x07.

use serde::{Deserialize, Serialize};

pub const VENDOR_ID: u16 = 0x1038;
pub const PRODUCT_IDS: [u16; 3] = [0x12E0, 0x12E5, 0x225D];

pub const REPORT_ID: u8 = 0x06;
pub const EVENT_ID: u8 = 0x07;
pub const FRAME_LEN: usize = 64;
pub const STEPS: u8 = 8;

pub const CMD_SAVE: u8 = 0x09;
pub const CMD_AUDIO_STATUS: u8 = 0x20;
pub const CMD_VOLUME: u8 = 0x25;
pub const CMD_GAIN: u8 = 0x27;
pub const CMD_EQ_PRESET: u8 = 0x2E;
pub const CMD_EQ_BANDS: u8 = 0x33;
pub const CMD_MIC_GAIN: u8 = 0x37;
pub const CMD_SIDETONE: u8 = 0x39;
pub const CMD_CHATMIX: u8 = 0x45;
pub const CMD_CHATMIX_REPORTING: u8 = 0x49;
pub const CMD_UX_STATUS: u8 = 0x80;
pub const CMD_OLED_DIM: u8 = 0x83;
pub const CMD_OLED_BRIGHTNESS: u8 = 0x85;
pub const CMD_OLED_HOMESCREEN: u8 = 0x89;
pub const CMD_SONAR_ICON: u8 = 0x8D;
pub const CMD_OLED_DRAW: u8 = 0x93;
pub const CMD_OLED_RETURN_TO_UI: u8 = 0x95;
pub const CMD_STATUS: u8 = 0xB0;
pub const CMD_BLUETOOTH_DEFAULT: u8 = 0xB2;
pub const CMD_BLUETOOTH_CALL: u8 = 0xB3;
pub const CMD_BATTERY: u8 = 0xB7;
pub const CMD_NOISE_CONTROL: u8 = 0xBD;
pub const CMD_BRIGHTNESS: u8 = 0xBF;
pub const CMD_AUTO_OFF: u8 = 0xC1;
pub const CMD_WIRELESS_MODE: u8 = 0xC3;

pub const NOISE_MODES: [&str; 3] = ["off", "transparency", "anc"];
pub const AUTO_OFF_LABELS: [&str; 7] = [
    "never", "1 min", "5 min", "10 min", "15 min", "30 min", "60 min",
];
pub const DIM_LABELS: [&str; 7] = [
    "Off", "1 Minute", "5 Minutes", "10 Minutes", "15 Minutes", "30 Minutes", "60 Minutes",
];
pub const SIDETONE_LABELS: [&str; 4] = ["OFF", "LOW", "MEDIUM", "HIGH"];
pub const EQ_PRESET_LABELS: [&str; 5] = ["Flat", "Bass Boost", "Focus", "Smiley", "Custom"];
pub const BT_CALL_LABELS: [&str; 3] = [
    "Do nothing during calls",
    "Lower my game volume by 12 dB during calls",
    "Mute my game volume during calls",
];

pub fn command_frame(cmd: u8, payload: &[u8]) -> Result<[u8; FRAME_LEN], String> {
    if payload.len() > FRAME_LEN - 2 {
        return Err(format!(
            "payload too long: {} > {}",
            payload.len(),
            FRAME_LEN - 2
        ));
    }
    let mut frame = [0u8; FRAME_LEN];
    frame[0] = REPORT_ID;
    frame[1] = cmd;
    frame[2..2 + payload.len()].copy_from_slice(payload);
    Ok(frame)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Battery {
    pub raw: u8,
    pub percent: u8,
    pub online: bool,
    pub charging: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpareBattery {
    pub raw: u8,
    pub percent: u8,
    pub charging: bool,
    pub present: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub headset: Battery,
    pub spare: SpareBattery,
    pub noise_control: u8,
    pub brightness: u8,
    pub auto_off: u8,
    pub bluetooth_default: bool,
    pub bluetooth_call: u8,
    pub wireless_mode: u8,
    pub transparent_level: u8,
    pub mic_muted: bool,
}

impl DeviceStatus {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "headset": self.headset,
            "spare": self.spare,
            "noise_control": NOISE_MODES[self.noise_control as usize],
            "noise_control_value": self.noise_control,
            "brightness": self.brightness,
            "auto_off": AUTO_OFF_LABELS[self.auto_off as usize],
            "auto_off_value": self.auto_off,
            "bluetooth_default": self.bluetooth_default,
            "bluetooth_call": self.bluetooth_call,
            "wireless_mode": if self.wireless_mode == 1 { "range" } else { "speed" },
            "wireless_mode_value": self.wireless_mode,
            "transparent_level": self.transparent_level,
            "mic_muted": self.mic_muted,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AudioSettings {
    pub gain_high: bool,
    pub eq_preset: u8,
    pub eq_bands: [f64; 10],
    pub mic_volume: u8,
    pub sidetone: u8,
    pub volume_attenuation: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UxSettings {
    pub dim_timer: u8,
    pub oled_brightness: u8,
    pub homescreen: u8,
}

pub fn raw_to_percent(raw: u8) -> u8 {
    (raw.min(STEPS) as u16 * 100 / STEPS as u16) as u8
}

pub fn parse_status(frame: &[u8]) -> Option<DeviceStatus> {
    if frame.len() < 16 || frame[0] != REPORT_ID || frame[1] != CMD_STATUS {
        return None;
    }
    let state = frame[15];
    let headset_raw = frame[6].min(STEPS);
    let spare_raw = frame[7].min(STEPS);
    Some(DeviceStatus {
        headset: Battery {
            raw: headset_raw,
            percent: raw_to_percent(headset_raw),
            online: state == 0x08 || state == 0x02,
            charging: state == 0x02,
        },
        spare: SpareBattery {
            raw: spare_raw,
            percent: raw_to_percent(spare_raw),
            charging: spare_raw > 0 && spare_raw < STEPS,
            present: spare_raw > 0,
        },
        noise_control: frame[10].min(2),
        brightness: frame[11].min(10),
        auto_off: frame[12].min(6),
        bluetooth_default: frame[2] != 0,
        bluetooth_call: frame[3].min(2),
        wireless_mode: frame[13].min(1),
        transparent_level: frame[8].min(10),
        mic_muted: frame[9] != 0,
    })
}

fn band_db(raw: u8) -> f64 {
    ((raw.min(40) as f64) / 2.0) - 10.0
}

pub fn parse_audio_settings(frame: &[u8]) -> Option<AudioSettings> {
    if frame.len() < 19 || frame[0] != REPORT_ID || frame[1] != CMD_AUDIO_STATUS {
        return None;
    }
    let mut eq_bands = [0.0; 10];
    for (i, band) in eq_bands.iter_mut().enumerate() {
        *band = band_db(frame[7 + i]);
    }
    Some(AudioSettings {
        gain_high: frame[4] == 2,
        eq_preset: frame[6].min(18),
        eq_bands,
        mic_volume: frame[17].clamp(1, 10),
        sidetone: frame[18].min(3),
        volume_attenuation: frame[3].min(56),
    })
}

pub fn parse_ux_settings(frame: &[u8]) -> Option<UxSettings> {
    if frame.len() < 6 || frame[0] != REPORT_ID || frame[1] != CMD_UX_STATUS {
        return None;
    }
    Some(UxSettings {
        dim_timer: frame[2].min(6),
        oled_brightness: frame[3].clamp(1, 10),
        homescreen: frame[5].min(1),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    ChatMix { game: u8, chat: u8 },
    Volume { raw: u8 },
    Battery {
        headset: u8,
        spare: u8,
        charging: bool,
        online: bool,
    },
    Connection { wireless: bool, bluetooth: bool },
    Changed { command: u8 },
}

pub fn parse_event(frame: &[u8]) -> Option<Event> {
    if frame.len() < 2 || frame[0] != EVENT_ID {
        return None;
    }
    let cmd = frame[1];
    match cmd {
        CMD_CHATMIX if frame.len() >= 4 => Some(Event::ChatMix {
            game: frame[2].min(100),
            chat: frame[3].min(100),
        }),
        CMD_VOLUME if frame.len() >= 3 => Some(Event::Volume { raw: frame[2] }),
        CMD_BATTERY if frame.len() >= 5 => {
            let power = frame[4];
            Some(Event::Battery {
                headset: frame[2].min(STEPS),
                spare: frame[3].min(STEPS),
                charging: power == 0x02,
                online: power == 0x02 || power == 0x08,
            })
        }
        0xB5 if frame.len() >= 5 => Some(Event::Connection {
            wireless: frame[4] == 8,
            bluetooth: frame[3] == 1,
        }),
        _ => Some(Event::Changed { command: cmd }),
    }
}

/// Encode ten EQ bands in dB (-10.0..+10.0) as 0x14 + 2*dB bytes.
pub fn eq_payload(bands: &[f64]) -> Result<[u8; 10], String> {
    if bands.len() != 10 {
        return Err("exactly 10 EQ bands are required".into());
    }
    let mut out = [0u8; 10];
    for (i, db) in bands.iter().enumerate() {
        let clamped = db.clamp(-10.0, 10.0);
        out[i] = (20.0 + 2.0 * clamped).round() as u8;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..cleaned.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&cleaned[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn command_frame_is_padded_64_bytes() {
        let frame = command_frame(CMD_SAVE, &[]).unwrap();
        assert_eq!(frame.len(), 64);
        assert_eq!(&frame[..2], &[0x06, CMD_SAVE]);
        assert!(frame[2..].iter().all(|&b| b == 0));
        assert!(command_frame(0x01, &[0u8; 63]).is_err());
    }

    #[test]
    fn parses_offline_status_with_full_spare() {
        let frame = hex("06b0 0000 0100 0008 0800 0206 0501 0401 0000000000000000");
        let s = parse_status(&frame).unwrap();
        assert!(!s.headset.online);
        assert_eq!(s.headset.percent, 0);
        assert_eq!(s.spare.percent, 100);
        assert!(s.spare.present);
        assert!(!s.spare.charging);
        assert_eq!(s.noise_control, 2);
        assert_eq!(s.brightness, 6);
        assert_eq!(s.auto_off, 5);
        assert!(!s.bluetooth_default);
        assert_eq!(s.bluetooth_call, 0);
        assert_eq!(s.wireless_mode, 1);
    }

    #[test]
    fn parses_online_charging_and_zero_brightness() {
        let mut frame = hex("06b0 0000 0404 0608 0800 020a 0501 0808 0000000000000000");
        let s = parse_status(&frame).unwrap();
        assert!(s.headset.online);
        assert!(!s.headset.charging);
        assert_eq!(s.headset.percent, 75);
        assert_eq!(s.spare.percent, 100);
        frame[7] = 3;
        frame[15] = 0x02;
        let s = parse_status(&frame).unwrap();
        assert!(s.headset.charging && s.headset.online);
        assert!(s.spare.charging);
        assert_eq!(s.spare.percent, 37);
        frame[11] = 0;
        assert_eq!(parse_status(&frame).unwrap().brightness, 0);
        assert!(parse_status(&[0x07, 0xB0]).is_none());
        assert!(parse_status(&[0x06, 0xB0, 0, 0]).is_none());
    }

    #[test]
    fn parses_events() {
        assert_eq!(
            parse_event(&[0x07, CMD_CHATMIX, 100, 40]),
            Some(Event::ChatMix { game: 100, chat: 40 })
        );
        assert_eq!(
            parse_event(&[0x07, CMD_CHATMIX, 150, 40]),
            Some(Event::ChatMix { game: 100, chat: 40 })
        );
        assert_eq!(
            parse_event(&[0x07, CMD_VOLUME, 10]),
            Some(Event::Volume { raw: 10 })
        );
        assert_eq!(
            parse_event(&[0x07, CMD_BATTERY, 6, 3, 0x02]),
            Some(Event::Battery {
                headset: 6,
                spare: 3,
                charging: true,
                online: true
            })
        );
        assert_eq!(
            parse_event(&[0x07, CMD_BATTERY, 0, 7, 0x01]),
            Some(Event::Battery {
                headset: 0,
                spare: 7,
                charging: false,
                online: false
            })
        );
        assert_eq!(
            parse_event(&[0x07, 0xB5, 0, 1, 8]),
            Some(Event::Connection {
                wireless: true,
                bluetooth: true
            })
        );
        assert_eq!(
            parse_event(&[0x07, 0xBD, 1]),
            Some(Event::Changed { command: 0xBD })
        );
        assert!(parse_event(&[0x06, CMD_STATUS, 0, 0]).is_none());
        assert!(parse_event(&[]).is_none());
    }

    #[test]
    fn parses_audio_and_ux_settings() {
        let mut audio = vec![0u8; 32];
        audio[0] = 0x06;
        audio[1] = CMD_AUDIO_STATUS;
        audio[3] = 10;
        audio[4] = 2;
        audio[6] = 4;
        audio[7] = 20;
        audio[8] = 24;
        audio[17] = 7;
        audio[18] = 2;
        let parsed = parse_audio_settings(&audio).unwrap();
        assert!(parsed.gain_high);
        assert_eq!(parsed.eq_preset, 4);
        assert_eq!(parsed.eq_bands[0], 0.0);
        assert_eq!(parsed.eq_bands[1], 2.0);
        assert_eq!(parsed.mic_volume, 7);
        assert_eq!(parsed.sidetone, 2);
        assert_eq!(parsed.volume_attenuation, 10);

        let mut ux = vec![0u8; 16];
        ux[0] = 0x06;
        ux[1] = CMD_UX_STATUS;
        ux[2] = 2;
        ux[3] = 8;
        ux[5] = 0;
        let parsed = parse_ux_settings(&ux).unwrap();
        assert_eq!(parsed.dim_timer, 2);
        assert_eq!(parsed.oled_brightness, 8);
        assert_eq!(parsed.homescreen, 0);
        assert!(parse_audio_settings(&[0x06, 0x20]).is_none());
        assert!(parse_ux_settings(&[0x06, 0x80]).is_none());
    }

    #[test]
    fn eq_payload_clamps_and_scales() {
        let payload = eq_payload(&[-10.0, -2.5, 0.0, 0.5, 10.0, 1.0, 2.0, 3.0, 4.0, -12.0]).unwrap();
        assert_eq!(
            payload,
            [0x00, 0x0F, 0x14, 0x15, 0x28, 0x16, 0x18, 0x1A, 0x1C, 0x00]
        );
        assert!(eq_payload(&[0.0; 9]).is_err());
    }

    #[test]
    fn percent_clamps() {
        assert_eq!(raw_to_percent(0), 0);
        assert_eq!(raw_to_percent(4), 50);
        assert_eq!(raw_to_percent(8), 100);
        assert_eq!(raw_to_percent(99), 100);
    }
}
