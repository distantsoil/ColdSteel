//! GUI-agnostic clip playback backed by ffmpeg and optional ffplay audio.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const TARGET_WIDTH: u32 = 640;
const FPS: f64 = 30.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ClipMeta {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub time: f64,
}

pub fn probe(path: &Path) -> Result<ClipMeta, String> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=0",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "ffprobe not found; install ffmpeg to play clips".to_string()
            } else {
                format!("run ffprobe: {e}")
            }
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            format!("ffprobe failed for {}", path.display())
        } else {
            format!("ffprobe: {msg}")
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_probe_output(&text).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn parse_probe_output(text: &str) -> Result<ClipMeta, String> {
    let mut width = None;
    let mut height = None;
    let mut duration = None;
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "width" => width = Some(parse_dimension("width", value)?),
            "height" => height = Some(parse_dimension("height", value)?),
            "duration" => duration = Some(parse_duration(value)?),
            _ => {}
        }
    }
    let mut missing = Vec::new();
    if width.is_none() {
        missing.push("width");
    }
    if height.is_none() {
        missing.push("height");
    }
    if duration.is_none() {
        missing.push("duration");
    }
    if !missing.is_empty() {
        return Err(format!("ffprobe output missing {}", missing.join(", ")));
    }
    Ok(ClipMeta {
        duration: duration.unwrap(),
        width: width.unwrap(),
        height: height.unwrap(),
    })
}

fn parse_dimension(name: &str, value: &str) -> Result<u32, String> {
    match value.parse::<u32>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!("invalid {name}: {value}")),
    }
}

fn parse_duration(value: &str) -> Result<f64, String> {
    match value.parse::<f64>() {
        Ok(secs) if secs.is_finite() && secs >= 0.0 => Ok(secs),
        _ => Err(format!("invalid duration: {value}")),
    }
}

/// Even output size preserving aspect, capped at 640px wide (or native if narrower).
pub fn target_dimensions(width: u32, height: u32) -> (u32, u32) {
    let width = width.max(1);
    let height = height.max(1);
    let target_width = width.min(TARGET_WIDTH);
    let even_width = (target_width & !1).max(2);
    let scaled_height = height as f64 * even_width as f64 / width as f64;
    let even_height = ((scaled_height / 2.0).round() as u32 * 2).max(2);
    (even_width, even_height)
}

pub struct Player {
    path: PathBuf,
    meta: ClipMeta,
    position: f64,
    playing: bool,
    rx: Option<Receiver<Frame>>,
    ffmpeg: Option<Child>,
    ffplay: Option<Child>,
    worker: Option<JoinHandle<()>>,
}

impl Player {
    pub fn open(path: &Path) -> Result<Self, String> {
        let meta = probe(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            meta,
            position: 0.0,
            playing: false,
            rx: None,
            ffmpeg: None,
            ffplay: None,
            worker: None,
        })
    }

    pub fn meta(&self) -> &ClipMeta {
        &self.meta
    }

    pub fn play(&mut self, from_secs: f64, with_audio: bool) -> Result<(), String> {
        if !from_secs.is_finite() || from_secs < 0.0 {
            return Err(format!("invalid start time: {from_secs}"));
        }
        if from_secs >= self.meta.duration {
            return Err(format!(
                "start time {from_secs:.2}s is at or past clip end ({:.2}s)",
                self.meta.duration
            ));
        }
        self.shutdown();
        let from = from_secs;
        let (width, height) = target_dimensions(self.meta.width, self.meta.height);
        let mut cmd = Command::new("ffmpeg");
        cmd.arg("-v")
            .arg("error")
            .arg("-nostdin")
            .arg("-ss")
            .arg(format!("{from:.3}"))
            .arg("-i")
            .arg(&self.path)
            .arg("-an")
            .arg("-vf")
            .arg(format!("scale={width}:{height}"))
            .arg("-r")
            .arg("30")
            .arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg("rgba")
            .arg("pipe:1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "ffmpeg not found; install ffmpeg to play clips".to_string()
            } else {
                format!("spawn ffmpeg: {e}")
            }
        })?;
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("ffmpeg did not expose stdout".into());
        };
        self.ffmpeg = Some(child);
        if with_audio {
            self.ffplay = spawn_audio(&self.path, from);
        }
        let (tx, rx) = mpsc::sync_channel::<Frame>(2);
        let frame_bytes = width as usize * height as usize * 4;
        let worker = thread::spawn(move || {
            let mut buf = vec![0u8; frame_bytes];
            let start = Instant::now();
            let mut idx: u64 = 0;
            loop {
                if stdout.read_exact(&mut buf).is_err() {
                    break;
                }
                let frame = Frame {
                    width,
                    height,
                    rgba: buf.clone(),
                    time: from + idx as f64 / FPS,
                };
                if tx.send(frame).is_err() {
                    break;
                }
                idx += 1;
                let target = start + Duration::from_secs_f64(idx as f64 / FPS);
                let now = Instant::now();
                if target > now {
                    thread::sleep(target - now);
                }
            }
        });
        self.worker = Some(worker);
        self.rx = Some(rx);
        self.position = from;
        self.playing = true;
        Ok(())
    }

    pub fn pause(&mut self) {
        self.shutdown();
    }

    pub fn stop(&mut self) {
        self.shutdown();
        self.position = 0.0;
    }

    pub fn poll_frame(&mut self) -> Option<Frame> {
        let result = self.rx.as_ref()?.try_recv();
        match result {
            Ok(frame) => {
                self.position = frame.time;
                Some(frame)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let end = self.meta.duration;
                self.shutdown();
                self.position = end;
                None
            }
        }
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    fn shutdown(&mut self) {
        self.playing = false;
        self.rx = None;
        for mut child in [self.ffmpeg.take(), self.ffplay.take()]
            .into_iter()
            .flatten()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_audio(path: &Path, from: f64) -> Option<Child> {
    Command::new("ffplay")
        .arg("-nodisp")
        .arg("-autoexit")
        .arg("-loglevel")
        .arg("quiet")
        .arg("-ss")
        .arg(format!("{from:.3}"))
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_probe_output() {
        let meta = parse_probe_output("width=1920\nheight=1080\nduration=12.345000\n").unwrap();
        assert_eq!(
            meta,
            ClipMeta {
                duration: 12.345,
                width: 1920,
                height: 1080,
            }
        );
        let meta =
            parse_probe_output("codec_name=h264\r\nwidth=321\r\nheight=241\r\nduration=0\r\n")
                .unwrap();
        assert_eq!(meta.width, 321);
        assert_eq!(meta.height, 241);
        assert_eq!(meta.duration, 0.0);
    }

    #[test]
    fn probe_output_missing_fields_are_errors() {
        for (text, field) in [
            ("height=1080\nduration=1.0\n", "width"),
            ("width=1920\nduration=1.0\n", "height"),
            ("width=1920\nheight=1080\n", "duration"),
            ("", "width"),
        ] {
            let err = parse_probe_output(text).unwrap_err();
            assert!(err.contains(field), "{err}");
        }
    }

    #[test]
    fn probe_output_invalid_fields_are_errors() {
        for text in [
            "width=wide\nheight=1080\nduration=1.0\n",
            "width=0\nheight=1080\nduration=1.0\n",
            "width=1920\nheight=-1\nduration=1.0\n",
            "width=1920\nheight=1080\nduration=N/A\n",
            "width=1920\nheight=1080\nduration=nan\n",
            "width=1920\nheight=1080\nduration=-2\n",
            "width=1920\nheight=1080\nduration=inf\n",
        ] {
            assert!(parse_probe_output(text).is_err(), "{text}");
        }
    }

    #[test]
    fn target_dimensions_caps_and_keeps_even_aspect() {
        assert_eq!(target_dimensions(1920, 1080), (640, 360));
        assert_eq!(target_dimensions(1280, 720), (640, 360));
        assert_eq!(target_dimensions(640, 480), (640, 480));
        assert_eq!(target_dimensions(320, 240), (320, 240));
        assert_eq!(target_dimensions(321, 241), (320, 240));
        assert_eq!(target_dimensions(1080, 1920), (640, 1138));
        for (width, height) in [(1920, 1080), (853, 480), (321, 241), (100, 10000), (1, 1)] {
            let (w, h) = target_dimensions(width, height);
            assert!(w <= 640 && w >= 2 && w % 2 == 0);
            assert!(h >= 2 && h % 2 == 0);
        }
    }
}
