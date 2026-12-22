//! SteelSeries USB device catalog and best-effort device detection.

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const STEELSERIES_VID: u16 = 0x1038;

/// HID PIDs with a full known configuration protocol (Arctis Nova Pro Wireless family).
const HID_SUPPORTED_PIDS: [u16; 3] = [0x12e0, 0x12e5, 0x225d];

/// Known SteelSeries PIDs (catalog names; see `HID_SUPPORTED_PIDS` for HID support).
const KNOWN_MODELS: [(u16, &str); 17] = [
    (0x12e0, "Arctis Nova Pro Wireless"),
    (0x12e5, "Arctis Nova Pro Wireless"),
    (0x225d, "Arctis Nova Pro Wireless"),
    (0x2290, "Arctis Nova Pro Omni"),
    (0x2244, "Arctis Nova Elite"),
    (0x2270, "Arctis Nova Elite"),
    (0x227e, "Arctis Nova 7 Gen 2"),
    (0x2298, "Arctis Nova 7 Gen 2"),
    (0x229e, "Arctis Nova 7 Gen 2"),
    (0x22a1, "Arctis Nova 7"),
    (0x22a5, "Arctis Nova 7"),
    (0x22a7, "Arctis Nova 7"),
    (0x22a9, "Arctis Nova 7"),
    (0x22ab, "Arctis Nova 7"),
    (0x22ad, "Arctis Nova 7"),
    (0x12ec, "Arctis Nova 3"),
    (0x1260, "Arctis 7"),
];

const OTHER_KNOWN_MODELS: [(u16, &str); 3] = [
    (0x1250, "Arctis 5"),
    (0x12aa, "Arctis 5"),
    (0x1229, "Siberia 350"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceSupport {
    HidSupported,
    MixerOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteelSeriesDevice {
    pub name: String,
    pub pid: u16,
    pub support: DeviceSupport,
    pub hidraw: Option<String>,
    pub audio_sink: Option<String>,
}

impl SteelSeriesDevice {
    pub fn support_label(&self) -> &'static str {
        match self.support {
            DeviceSupport::HidSupported => {
                if cfg!(target_os = "linux") {
                    "Config and mixer supported"
                } else {
                    "HID controls supported (mixer is Linux-only)"
                }
            }
            DeviceSupport::MixerOnly => {
                if cfg!(target_os = "linux") {
                    "Mixer only — device controls not yet supported"
                } else {
                    "Not supported on this OS (mixer is Linux-only)"
                }
            }
        }
    }
}

pub fn known_model(pid: u16) -> Option<&'static str> {
    KNOWN_MODELS
        .iter()
        .chain(OTHER_KNOWN_MODELS.iter())
        .find(|(known, _)| *known == pid)
        .map(|(_, name)| *name)
}

pub fn detect() -> Vec<SteelSeriesDevice> {
    #[cfg(target_os = "linux")]
    {
        detect_linux()
    }
    #[cfg(windows)]
    {
        detect_windows()
    }
    #[cfg(target_os = "macos")]
    {
        detect_macos()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
fn detect_windows() -> Vec<SteelSeriesDevice> {
    match crate::transport::open_device() {
        Ok(transport) => vec![SteelSeriesDevice {
            name: transport.description(),
            pid: transport.product_id().unwrap_or(0),
            support: DeviceSupport::HidSupported,
            hidraw: Some(transport.path()),
            audio_sink: None,
        }],
        Err(_) => Vec::new(),
    }
}

#[cfg(target_os = "macos")]
fn detect_macos() -> Vec<SteelSeriesDevice> {
    // IOKit enumeration pumps a CFRunLoop; keep it off the egui/AppKit main run loop.
    let found = std::thread::spawn(crate::transport::macos_hid_devices)
        .join()
        .unwrap_or_default();
    devices_from_hid(found, &[])
}

#[cfg(target_os = "linux")]
fn detect_linux() -> Vec<SteelSeriesDevice> {
    let mut found: Vec<(String, u16)> = Vec::new();
    let dir = match std::fs::read_dir("/sys/class/hidraw") {
        Ok(dir) => dir,
        Err(_) => return Vec::new(),
    };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let uevent = entry.path().join("device/uevent");
        let text = match std::fs::read_to_string(uevent) {
            Ok(text) => text,
            Err(_) => continue,
        };
        let Some((vid, pid)) = text.lines().find_map(parse_hid_id) else {
            continue;
        };
        if vid == STEELSERIES_VID {
            found.push((format!("/dev/{name}"), pid));
        }
    }
    let mut sinks = pactl_sinks();
    sinks.sort();
    let arctis_sinks: Vec<String> = sinks
        .into_iter()
        .filter(|s| s.contains("SteelSeries") || s.contains("Arctis"))
        .collect();

    devices_from_hid(found, &arctis_sinks)
}

/// Merge HID interfaces sharing a PID into one device with combined hidraw paths.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
fn devices_from_hid(
    mut found: Vec<(String, u16)>,
    arctis_sinks: &[String],
) -> Vec<SteelSeriesDevice> {
    let mut by_pid: std::collections::BTreeMap<u16, Vec<String>> = std::collections::BTreeMap::new();
    for (hidraw, pid) in found.drain(..) {
        by_pid.entry(pid).or_default().push(hidraw);
    }
    by_pid
        .into_iter()
        .map(|(pid, mut paths)| {
            paths.sort();
            let name = known_model(pid).unwrap_or("SteelSeries device").to_string();
            let support = if HID_SUPPORTED_PIDS.contains(&pid) {
                DeviceSupport::HidSupported
            } else {
                DeviceSupport::MixerOnly
            };
            let audio_sink = match_sink(&name, arctis_sinks);
            SteelSeriesDevice {
                name,
                pid,
                support,
                hidraw: Some(paths.join(", ")),
                audio_sink,
            }
        })
        .collect()
}

/// `HID_ID=0003:00001038:0000225D` -> (0x1038, 0x225d); requires bus 0003 (USB HID).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_hid_id(line: &str) -> Option<(u16, u16)> {
    let value = line.trim().strip_prefix("HID_ID=")?;
    let mut parts = value.split(':');
    let bus = u32::from_str_radix(parts.next()?, 16).ok()?;
    let vid = u32::from_str_radix(parts.next()?, 16).ok()?;
    let pid = u32::from_str_radix(parts.next()?, 16).ok()?;
    if bus != 0x0003 || vid > u16::MAX as u32 || pid > u16::MAX as u32 {
        return None;
    }
    Some((vid as u16, pid as u16))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn match_sink(model: &str, sinks: &[String]) -> Option<String> {
    let tokens: Vec<String> = model
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect();
    // Most model tokens matched wins; ties and zero matches fall back to the first sink.
    let mut best: Option<(&String, usize)> = None;
    for sink in sinks {
        let lower = sink.to_ascii_lowercase();
        let score = tokens.iter().filter(|t| lower.contains(t.as_str())).count();
        if score > 0 && best.map_or(true, |(_, top)| score > top) {
            best = Some((sink, score));
        }
    }
    best.map(|(sink, _)| sink.clone())
        .or_else(|| sinks.first().cloned())
}

#[cfg(target_os = "linux")]
fn pactl_sinks() -> Vec<String> {
    let output = match std::process::Command::new("pactl")
        .args(["list", "short", "sinks"])
        .output()
    {
        Ok(output) => output,
        Err(_) => return Vec::new(),
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            cols.nth(1)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_model_catalog() {
        assert_eq!(known_model(0x12e0), Some("Arctis Nova Pro Wireless"));
        assert_eq!(known_model(0x225d), Some("Arctis Nova Pro Wireless"));
        assert_eq!(known_model(0x227e), Some("Arctis Nova 7 Gen 2"));
        assert_eq!(known_model(0x229e), Some("Arctis Nova 7 Gen 2"));
        assert_eq!(known_model(0x22ab), Some("Arctis Nova 7"));
        assert_eq!(known_model(0x2290), Some("Arctis Nova Pro Omni"));
        assert_eq!(known_model(0x2244), Some("Arctis Nova Elite"));
        assert_eq!(known_model(0x2270), Some("Arctis Nova Elite"));
        assert_eq!(known_model(0x12ec), Some("Arctis Nova 3"));
        assert_eq!(known_model(0x1260), Some("Arctis 7"));
        assert_eq!(known_model(0x1250), Some("Arctis 5"));
        assert_eq!(known_model(0x12aa), Some("Arctis 5"));
        assert_eq!(known_model(0x1229), Some("Siberia 350"));
        assert_eq!(known_model(0xffff), None);
    }

    #[test]
    fn support_labels() {
        let hid = SteelSeriesDevice {
            name: "Arctis Nova Pro Wireless".into(),
            pid: 0x225d,
            support: DeviceSupport::HidSupported,
            hidraw: Some("/dev/hidraw0".into()),
            audio_sink: None,
        };
        if cfg!(target_os = "linux") {
            assert_eq!(hid.support_label(), "Config and mixer supported");
            let mixer = SteelSeriesDevice {
                support: DeviceSupport::MixerOnly,
                ..hid
            };
            assert_eq!(
                mixer.support_label(),
                "Mixer only — device controls not yet supported"
            );
        } else {
            assert!(hid.support_label().contains("HID controls supported"));
            let mixer = SteelSeriesDevice {
                support: DeviceSupport::MixerOnly,
                ..hid
            };
            assert!(mixer.support_label().contains("Linux-only"));
        }
    }

    #[test]
    fn parse_hid_id_requires_usb_hid() {
        assert_eq!(
            parse_hid_id("HID_ID=0003:00001038:0000225D"),
            Some((0x1038, 0x225d))
        );
        assert_eq!(parse_hid_id("HID_ID=0005:00001038:000012E0"), None);
        assert_eq!(parse_hid_id("HID_NAME=foo"), None);
    }

    #[test]
    fn match_sink_prefers_model_tokens() {
        let sinks = vec![
            "alsa_output.usb-SteelSeries_Arctis_Nova_7-00.analog-stereo".to_string(),
            "alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo".to_string(),
        ];
        assert_eq!(
            match_sink("Arctis Nova Pro Omni", &sinks).as_deref(),
            Some("alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo")
        );
        let only = vec!["alsa_output.usb-SteelSeries_Arctis_7-00.analog-stereo".to_string()];
        assert_eq!(
            match_sink("SteelSeries device", &only).as_deref(),
            Some("alsa_output.usb-SteelSeries_Arctis_7-00.analog-stereo")
        );
        assert_eq!(match_sink("Arctis Nova 7", &[]), None);
    }

    #[test]
    fn merge_hid_interfaces_by_pid() {
        let sinks =
            vec!["alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo".to_string()];
        let devices = devices_from_hid(
            vec![
                ("/dev/hidraw5".into(), 0x225d),
                ("/dev/hidraw4".into(), 0x225d),
                ("/dev/hidraw0".into(), 0x2290),
            ],
            &sinks,
        );
        assert_eq!(devices.len(), 2);
        let nova = devices.iter().find(|d| d.pid == 0x225d).unwrap();
        assert_eq!(nova.hidraw.as_deref(), Some("/dev/hidraw4, /dev/hidraw5"));
        assert_eq!(nova.support, DeviceSupport::HidSupported);
        assert_eq!(
            nova.audio_sink.as_deref(),
            Some("alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo")
        );
        let omni = devices.iter().find(|d| d.pid == 0x2290).unwrap();
        assert_eq!(omni.hidraw.as_deref(), Some("/dev/hidraw0"));
        assert_eq!(omni.support, DeviceSupport::MixerOnly);
    }

    #[test]
    fn detect_does_not_panic() {
        let _ = detect();
    }
}
