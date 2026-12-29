//! PipeWire/PulseAudio device control and `/proc` process discovery.

use std::collections::HashMap;
use std::fs;
use std::process::Command;

use serde_json::Value;

use super::Endpoint;
use crate::mixer::{
    is_coldsteel_sink, is_monitor_source, parse_pactl_percent, parse_playback_streams, StreamInfo,
};

pub(crate) fn run_command(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new(args[0])
        .args(&args[1..])
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("required command not found: {}", args[0])
            } else {
                format!("{}: {e}", args[0])
            }
        })
}

pub(crate) fn run_ok(args: &[&str]) -> Result<String, String> {
    let out = run_command(args)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        Err(format!(
            "{} failed ({}){suffix}",
            args.join(" "),
            out.status.code().unwrap_or(-1)
        ))
    }
}

pub fn list_sinks() -> Result<Vec<String>, String> {
    let out = run_ok(&["pactl", "list", "short", "sinks"])?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            cols.nth(1).filter(|s| !s.is_empty()).map(|s| s.to_string())
        })
        .collect())
}

pub fn get_default_sink() -> Option<String> {
    let out = run_command(&["pactl", "get-default-sink"]).ok()?;
    if !out.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

pub fn set_default_sink(name: &str) -> Result<(), String> {
    run_ok(&["pactl", "set-default-sink", name]).map(|_| ())
}

impl Endpoint {
    pub(crate) fn levels(self, name: &str) -> (Option<u8>, Option<bool>) {
        let (volume, command) = match self {
            Self::Output => (get_sink_volume(name), "get-sink-mute"),
            Self::Mic => (get_source_volume(name), "get-source-mute"),
        };
        let muted = Command::new("pactl")
            .env("LC_ALL", "C")
            .args([command, name])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| match out.stdout.trim_ascii() {
                b"Mute: yes" => Some(true),
                b"Mute: no" => Some(false),
                _ => None,
            });
        (volume, muted)
    }

    pub(crate) fn set_mute(self, name: &str, muted: bool) -> Result<(), String> {
        let command = match self {
            Self::Output => "set-sink-mute",
            Self::Mic => "set-source-mute",
        };
        run_ok(&["pactl", command, name, if muted { "1" } else { "0" }]).map(|_| ())
    }
}

/// Set the selected hardware sink volume (used when the dial is in volume mode).
pub fn set_sink_volume(sink: &str, percent: u8) -> Result<(), String> {
    let value = format!("{}%", percent.min(100));
    run_ok(&["pactl", "set-sink-volume", sink, &value]).map(|_| ())
}

pub fn get_sink_volume(sink: &str) -> Option<u8> {
    let out = run_command(&["pactl", "get-sink-volume", sink]).ok()?;
    if !out.status.success() {
        return None;
    }
    parse_pactl_percent(&String::from_utf8_lossy(&out.stdout))
}

pub fn set_source_volume(source: &str, percent: u8) -> Result<(), String> {
    let value = format!("{}%", percent.min(100));
    run_ok(&["pactl", "set-source-volume", source, &value]).map(|_| ())
}

pub fn get_source_volume(source: &str) -> Option<u8> {
    let out = run_command(&["pactl", "get-source-volume", source]).ok()?;
    if !out.status.success() {
        return None;
    }
    parse_pactl_percent(&String::from_utf8_lossy(&out.stdout))
}

pub fn list_sources() -> Result<Vec<String>, String> {
    let out = run_ok(&["pactl", "list", "short", "sources"])?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            cols.nth(1).filter(|s| !s.is_empty()).map(|s| s.to_string())
        })
        .filter(|name| !is_monitor_source(name) && !name.starts_with("coldsteel_"))
        .collect())
}

pub fn get_default_source() -> Option<String> {
    let out = run_command(&["pactl", "get-default-source"]).ok()?;
    if !out.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

pub fn set_default_source(name: &str) -> Result<(), String> {
    run_ok(&["pactl", "set-default-source", name]).map(|_| ())
}

pub(crate) fn pactl_json(kind: &str) -> Result<Value, String> {
    let out = run_ok(&["pactl", "-f", "json", "list", kind])?;
    serde_json::from_str(&out).map_err(|_| format!("pactl list {kind} returned invalid JSON"))
}

pub fn sink_index_map() -> Result<HashMap<u32, String>, String> {
    let value = pactl_json("sinks")?;
    let mut map = HashMap::new();
    if let Some(array) = value.as_array() {
        for sink in array {
            if let (Some(index), Some(name)) = (sink["index"].as_u64(), sink["name"].as_str()) {
                map.insert(index as u32, name.to_string());
            }
        }
    }
    Ok(map)
}

pub fn list_playback_streams() -> Result<Vec<StreamInfo>, String> {
    let sinks = sink_index_map()?;
    let inputs = pactl_json("sink-inputs")?;
    Ok(parse_playback_streams(&inputs, &sinks))
}

pub fn move_stream(index: u32, sink: &str) -> Result<(), String> {
    if !is_coldsteel_sink(sink) {
        return Err("apps can only be moved onto a ColdSteel channel".into());
    }
    run_ok(&[
        "pactl",
        "move-sink-input",
        &index.to_string(),
        sink,
    ])
    .map(|_| ())
}

/// Lowercase process/exe names for GUI applications currently running
/// (processes with DISPLAY or WAYLAND_DISPLAY), omitting ColdSteel/shell noise.
pub fn running_app_names() -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let entries = fs::read_dir("/proc").map_err(|e| format!("read /proc: {e}"))?;
    for entry in entries.flatten() {
        let Some(pid_str) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !pid_str.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let env = fs::read(entry.path().join("environ")).unwrap_or_default();
        let has_display = env.split(|b| *b == 0).any(|kv| {
            kv.starts_with(b"WAYLAND_DISPLAY=") || kv.starts_with(b"DISPLAY=")
        });
        if !has_display {
            continue;
        }
        let mut found = Vec::new();
        if let Ok(comm) = fs::read_to_string(entry.path().join("comm")) {
            let comm = comm.trim().to_ascii_lowercase();
            if !comm.is_empty() {
                found.push(comm);
            }
        }
        if let Ok(exe) = fs::read_link(entry.path().join("exe")) {
            if let Some(base) = exe.file_name().and_then(|n| n.to_str()) {
                found.push(base.to_ascii_lowercase());
            }
        }
        for name in found {
            if name.starts_with("coldsteel")
                || name.starts_with("parec")
                || name.starts_with("pw-")
                || name.starts_with("kwin")
                || name.starts_with("xdg-desktop")
                || name.starts_with("kded")
                || name.starts_with("plasmashell")
                || name == "pipewire"
                || name == "pulseaudio"
                || name == "spectacle"
            {
                continue;
            }
            names.push(name);
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// Lowercase process names currently visible: `/proc/<pid>/comm` and exe basename.
pub fn running_process_names() -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let entries = fs::read_dir("/proc").map_err(|e| format!("read /proc: {e}"))?;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(pid_str) = file_name.to_str() else {
            continue;
        };
        if !pid_str.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = fs::read_to_string(entry.path().join("comm")) {
            let comm = comm.trim().to_ascii_lowercase();
            if !comm.is_empty() {
                names.push(comm);
            }
        }
        if let Ok(exe) = fs::read_link(entry.path().join("exe")) {
            if let Some(base) = exe.file_name().and_then(|n| n.to_str()) {
                names.push(base.to_ascii_lowercase());
            }
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}
