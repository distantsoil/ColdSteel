//! High-level control of the Arctis Nova Pro Wireless base station.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::fsutil::{lock_file, read_for_update, write_atomic};
use crate::oled;
use crate::protocol::{
    command_frame, eq_payload, parse_audio_settings, parse_event, parse_status, parse_ux_settings,
    AudioSettings, Event, UxSettings, CMD_AUDIO_STATUS, CMD_AUTO_OFF, CMD_BLUETOOTH_CALL,
    CMD_BLUETOOTH_DEFAULT, CMD_BRIGHTNESS, CMD_CHATMIX_REPORTING, CMD_EQ_BANDS, CMD_EQ_PRESET,
    CMD_GAIN, CMD_MIC_GAIN, CMD_NOISE_CONTROL, CMD_OLED_BRIGHTNESS, CMD_OLED_DIM,
    CMD_OLED_HOMESCREEN, CMD_OLED_RETURN_TO_UI, CMD_SAVE, CMD_SIDETONE, CMD_SONAR_ICON, CMD_STATUS,
    CMD_UX_STATUS, CMD_VOLUME, CMD_WIRELESS_MODE, DeviceStatus,
};
use crate::transport::{open_device, Transport};

pub(crate) type OledGeneration = [u8; 16];

// A queued render can snapshot this without waiting for a slow HID transaction.
// The compare and all changes happen under hid.lock, never on the snapshot alone.
pub(crate) fn oled_generation(dir: &Path) -> Result<OledGeneration, String> {
    match read_for_update(&dir.join("oled.owner"))? {
        None => Ok([0; 16]),
        Some(bytes) => bytes.try_into().map_err(|_| "invalid OLED owner".into()),
    }
}

pub struct ArctisNovaPro {
    transport: Box<dyn Transport>,
    lock_path: PathBuf,
    pub(crate) game_owner: Cell<Option<OledGeneration>>,
}

#[derive(Debug, Clone)]
pub struct DeviceReadings {
    pub status: DeviceStatus,
    pub audio: Option<AudioSettings>,
    pub ux: Option<UxSettings>,
}

impl ArctisNovaPro {
    pub fn open() -> Result<Self, String> {
        Ok(Self {
            transport: open_device()?,
            lock_path: crate::config::config_dir().join("hid.lock"),
            game_owner: Cell::new(None),
        })
    }

    #[cfg(test)]
    fn with_transport(transport: Box<dyn Transport>, lock_path: PathBuf) -> Self {
        Self {
            transport,
            lock_path,
            game_owner: Cell::new(None),
        }
    }

    fn transaction<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let _lock = lock_file(&self.lock_path)?;
        f()
    }

    /// Drop the daemon-published snapshot so the next App read hits the device.
    fn invalidate_cache(&self) {
        if let Some(parent) = self.lock_path.parent() {
            let _ = fs::remove_file(parent.join("device-cache.json"));
        }
    }

    pub fn description(&self) -> String {
        self.transport.description()
    }

    pub fn path(&self) -> String {
        self.transport.path()
    }

    fn send_raw(&self, cmd: u8, payload: &[u8]) -> Result<(), String> {
        let frame = command_frame(cmd, payload)?;
        self.transport.write(&frame)
    }

    pub fn send(&self, cmd: u8, payload: &[u8]) -> Result<(), String> {
        // Transient device modes (ChatMix reporting, base icon, OLED restore)
        // are not part of the cached status/audio/UX snapshot; keep the cache.
        self.transaction(|| {
            if cmd == CMD_OLED_RETURN_TO_UI {
                self.change_display(None, || self.send_raw(cmd, payload))?;
                Ok(())
            } else {
                self.send_raw(cmd, payload)
            }
        })
    }

    fn send_setting(&self, cmd: u8, payload: &[u8]) -> Result<(), String> {
        self.transaction(|| {
            self.send_raw(cmd, payload)?;
            // Invalidate even if the optional NVRAM save write fails; the
            // device already changed and cached settings are now stale.
            self.invalidate_cache();
            self.send_raw(CMD_SAVE, &[])?;
            Ok(())
        })
    }

    pub fn read_frame(&self, timeout_ms: u32) -> Result<Option<Vec<u8>>, String> {
        self.transport.read(timeout_ms)
    }

    fn wait_for_collecting(
        &self,
        accept: impl Fn(&[u8]) -> bool,
        timeout_ms: u32,
        events: &mut Vec<Event>,
    ) -> Result<Option<Vec<u8>>, String> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let remaining = (deadline - now).as_millis().min(u32::MAX as u128) as u32;
            if let Some(frame) = self.transport.read(remaining.max(1))? {
                if let Some(event) = parse_event(&frame) {
                    events.push(event);
                }
                if accept(&frame) {
                    return Ok(Some(frame));
                }
            }
        }
    }

    fn request_collecting<T>(
        &self,
        cmd: u8,
        parse: impl Fn(&[u8]) -> Option<T>,
        timeout_ms: u32,
        events: &mut Vec<Event>,
    ) -> Result<Option<T>, String> {
        self.send_raw(cmd, &[])?;
        let frame = self.wait_for_collecting(|f| parse(f).is_some(), timeout_ms, events)?;
        Ok(frame.and_then(|f| parse(&f)))
    }

    /// One request and its reply under the HID lock.
    fn request<T>(
        &self,
        cmd: u8,
        parse: impl Fn(&[u8]) -> Option<T>,
        timeout_ms: u32,
        what: &str,
    ) -> Result<T, String> {
        self.transaction(|| {
            self.read_frames(0, 64)?;
            self.request_collecting(cmd, parse, timeout_ms, &mut Vec::new())?
                .ok_or_else(|| format!("no {what} reply from the base station"))
        })
    }

    pub fn status(&self, timeout_ms: u32) -> Result<DeviceStatus, String> {
        self.request(CMD_STATUS, parse_status, timeout_ms, "status")
    }

    pub fn audio_settings(&self, timeout_ms: u32) -> Result<AudioSettings, String> {
        self.request(CMD_AUDIO_STATUS, parse_audio_settings, timeout_ms, "audio settings")
    }

    pub fn ux_settings(&self, timeout_ms: u32) -> Result<UxSettings, String> {
        self.request(CMD_UX_STATUS, parse_ux_settings, timeout_ms, "display settings")
    }

    /// Query status, audio, and display settings under one HID lock, appending
    /// unsolicited event frames to `events` instead of discarding them.
    /// `on_readings` runs while the lock is still held (daemon publishes cache here).
    /// Returns Ok(None) when the base station simply timed out replying to status
    /// (keeps the handle alive); Err means the transport itself failed.
    pub fn query_with_events(
        &self,
        timeout_ms: u32,
        events: &mut Vec<Event>,
        on_readings: impl FnOnce(&DeviceReadings),
    ) -> Result<Option<DeviceReadings>, String> {
        self.transaction(|| {
            for (_, event) in self.read_frames(0, 64)? {
                if let Some(event) = event {
                    events.push(event);
                }
            }
            let Some(status) =
                self.request_collecting(CMD_STATUS, parse_status, timeout_ms, events)?
            else {
                return Ok(None);
            };
            let audio = self.request_collecting(
                CMD_AUDIO_STATUS,
                parse_audio_settings,
                timeout_ms,
                events,
            )?;
            let ux =
                self.request_collecting(CMD_UX_STATUS, parse_ux_settings, timeout_ms, events)?;
            let readings = DeviceReadings { status, audio, ux };
            on_readings(&readings);
            Ok(Some(readings))
        })
    }

    fn read_frames(
        &self,
        timeout_ms: u32,
        max_frames: usize,
    ) -> Result<Vec<(Vec<u8>, Option<Event>)>, String> {
        let mut frames = Vec::new();
        for index in 0..max_frames {
            let frame = self
                .transport
                .read(if index == 0 { timeout_ms } else { 0 })?;
            let Some(frame) = frame else {
                break;
            };
            let event = parse_event(&frame);
            frames.push((frame, event));
        }
        Ok(frames)
    }

    pub fn drain(
        &self,
        timeout_ms: u32,
        max_frames: usize,
    ) -> Result<Vec<(Vec<u8>, Option<Event>)>, String> {
        // Unsolicited events live in this handle's own input queue; draining
        // them must not queue behind a long OLED feature-report transaction.
        self.read_frames(timeout_ms, max_frames)
    }

    pub fn set_noise_control(&self, mode: &str) -> Result<(), String> {
        let value: u8 = match mode {
            "off" => 0,
            "transparency" => 1,
            "anc" | "on" => 2,
            _ => return Err("noise control must be off, transparency, or anc".into()),
        };
        self.send_setting(CMD_NOISE_CONTROL, &[value])
    }

    pub fn set_brightness(&self, level: u8) -> Result<(), String> {
        if !(1..=10).contains(&level) {
            return Err("brightness must be 1..10".into());
        }
        self.send_setting(CMD_BRIGHTNESS, &[level])
    }

    pub fn set_auto_off(&self, index: u8) -> Result<(), String> {
        if index > 6 {
            return Err("auto-off index must be 0..6".into());
        }
        self.send_setting(CMD_AUTO_OFF, &[index])
    }

    pub fn set_mic_gain(&self, level: u8) -> Result<(), String> {
        if !(1..=10).contains(&level) {
            return Err("mic gain must be 1..10".into());
        }
        self.send_setting(CMD_MIC_GAIN, &[level])
    }

    pub fn set_gain_high(&self, high: bool) -> Result<(), String> {
        self.send_setting(CMD_GAIN, &[if high { 2 } else { 1 }])
    }

    pub fn set_bluetooth_default(&self, enabled: bool) -> Result<(), String> {
        self.send_setting(CMD_BLUETOOTH_DEFAULT, &[u8::from(enabled)])
    }

    pub fn set_bluetooth_call(&self, mode: u8) -> Result<(), String> {
        if mode > 2 {
            return Err("bluetooth call mode must be 0..2".into());
        }
        self.send_setting(CMD_BLUETOOTH_CALL, &[mode])
    }

    pub fn set_wireless_mode(&self, range: bool) -> Result<(), String> {
        self.send_setting(CMD_WIRELESS_MODE, &[u8::from(range)])
    }

    pub fn set_oled_dim(&self, index: u8) -> Result<(), String> {
        if index > 6 {
            return Err("OLED dim timer must be 0..6".into());
        }
        self.send_setting(CMD_OLED_DIM, &[index])
    }

    pub fn set_oled_homescreen(&self, simple: bool) -> Result<(), String> {
        self.send_setting(CMD_OLED_HOMESCREEN, &[u8::from(simple)])
    }

    pub fn set_sidetone(&self, level: u8) -> Result<(), String> {
        if level > 3 {
            return Err("sidetone must be 0..3".into());
        }
        self.send_setting(CMD_SIDETONE, &[level])
    }

    /// 0 = maximum volume, 56 = mute. Persistent setting.
    pub fn set_volume_attenuation(&self, attenuation: u8) -> Result<(), String> {
        if attenuation > 56 {
            return Err("volume attenuation must be 0..56".into());
        }
        self.send_setting(CMD_VOLUME, &[attenuation])
    }

    /// Transient device mode owned by the mixer dial configuration; not saved to NVRAM.
    pub fn set_chatmix_reporting(&self, enabled: bool) -> Result<(), String> {
        self.send(CMD_CHATMIX_REPORTING, &[u8::from(enabled)])
    }

    /// Transient base-station indicator state; not saved to NVRAM.
    pub fn set_sonar_icon(&self, enabled: bool) -> Result<(), String> {
        self.send(CMD_SONAR_ICON, &[u8::from(enabled)])
    }

    pub fn set_eq_preset(&self, preset: u8) -> Result<(), String> {
        if preset > 18 {
            return Err("EQ preset must be 0..18".into());
        }
        self.send_setting(CMD_EQ_PRESET, &[preset])
    }

    pub fn set_eq(&self, bands: &[f64]) -> Result<(), String> {
        let payload = eq_payload(bands)?;
        self.transaction(|| {
            self.send_raw(CMD_EQ_PRESET, &[4])?;
            self.send_raw(CMD_EQ_BANDS, &payload)?;
            self.send_raw(CMD_SAVE, &[])?;
            self.invalidate_cache();
            Ok(())
        })
    }

    /// Zero the stored custom EQ bands, then select Flat, in one locked transaction.
    pub fn flatten_eq(&self) -> Result<(), String> {
        let payload = eq_payload(&[0.0; 10])?;
        self.transaction(|| {
            self.send_raw(CMD_EQ_PRESET, &[4])?;
            self.send_raw(CMD_EQ_BANDS, &payload)?;
            self.send_raw(CMD_EQ_PRESET, &[0])?;
            self.send_raw(CMD_SAVE, &[])?;
            self.invalidate_cache();
            Ok(())
        })
    }

    pub(crate) fn oled_generation(&self) -> Result<OledGeneration, String> {
        oled_generation(self.lock_path.parent().expect("HID lock directory"))
    }

    // Reserve the generation before writing: a filesystem failure must not leave a
    // previous listener entitled to clear a newer display. Called under hid.lock.
    fn change_display(
        &self,
        queued: Option<OledGeneration>,
        first_write: impl FnOnce() -> Result<(), String>,
    ) -> Result<bool, String> {
        let previous = self.oled_generation()?;
        if queued.is_some_and(|snapshot| snapshot != previous)
            && self.game_owner.get() != Some(previous)
        {
            self.game_owner.set(None);
            return Ok(false);
        }
        let mut next = [0; 16];
        getrandom::fill(&mut next).map_err(|e| format!("OLED generation: {e}"))?;
        let path = self.lock_path.with_file_name("oled.owner");
        write_atomic(&path, &next)?;
        if let Err(err) = first_write() {
            write_atomic(&path, &previous).map_err(|e| format!("{err}; restore OLED owner: {e}"))?;
            return Err(err);
        }
        // Even a partial frame has replaced pixels and needs cleanup.
        self.game_owner.set(queued.map(|_| next));
        Ok(true)
    }

    fn draw(
        &self,
        bitmap: &oled::Bitmap,
        queued: Option<OledGeneration>,
        current: impl FnOnce() -> bool,
    ) -> Result<bool, String> {
        let reports = oled::screen_reports(bitmap)?;
        self.transaction(|| {
            if !current()
                || !self.change_display(queued, || self.transport.send_feature_report(&reports[0]))?
            {
                return Ok(false);
            }
            // The base station needs time to blit each 64px column.
            std::thread::sleep(Duration::from_millis(40));
            for report in &reports[1..] {
                self.transport.send_feature_report(report)?;
                std::thread::sleep(Duration::from_millis(40));
            }
            Ok(true)
        })
    }

    pub fn draw_bitmap(&self, bitmap: &oled::Bitmap) -> Result<(), String> {
        self.draw(bitmap, None, || true).map(|_| ())
    }

    pub(crate) fn draw_game(
        &self,
        text: &str,
        queued: OledGeneration,
        current: impl FnOnce() -> bool,
    ) -> Result<bool, String> {
        let mut bitmap = oled::Bitmap::new();
        bitmap.draw_text(0, 0, text, 1, true, true);
        self.draw(&bitmap, Some(queued), current)
    }

    pub(crate) fn release_game(&self) -> Result<(), String> {
        let Some(owner) = self.game_owner.get() else {
            return Ok(());
        };
        self.transaction(|| {
            if self.oled_generation()? == owner {
                self.send_raw(CMD_OLED_RETURN_TO_UI, &[])?;
            }
            self.game_owner.set(None);
            Ok(())
        })
    }

    pub fn display_text(
        &self,
        text: &str,
        x: i32,
        y: i32,
        scale: u32,
        invert: bool,
    ) -> Result<(), String> {
        if !(1..=4).contains(&scale) {
            return Err("OLED text scale must be 1..4".into());
        }
        let mut bitmap = oled::Bitmap::new();
        if invert {
            // Some firmware merges incoming frames with the visible one; push an
            // all-black frame first so no previous pixels survive inside the text.
            self.draw_bitmap(&bitmap)?;
            bitmap.fill_rect(0, 0, oled::WIDTH as i32, oled::HEIGHT as i32, true);
        }
        bitmap.draw_text(x, y, text, scale, !invert, true);
        self.draw_bitmap(&bitmap)
    }

    pub fn display_text_centered(
        &self,
        text: &str,
        scale: u32,
        invert: bool,
    ) -> Result<(), String> {
        let (w, h) = oled::Bitmap::text_size(text, scale);
        let x = ((oled::WIDTH as i32 - w) / 2).max(0);
        let y = ((oled::HEIGHT as i32 - h) / 2).max(0);
        self.display_text(text, x, y, scale, invert)
    }

    pub fn display_image(&self, path: &Path) -> Result<(), String> {
        let bitmap = oled::load_pbm(path)?;
        self.draw_bitmap(&bitmap)
    }

    /// Persistent setting.
    pub fn set_oled_brightness(&self, level: u8) -> Result<(), String> {
        if !(1..=10).contains(&level) {
            return Err("OLED brightness must be 1..10".into());
        }
        self.send_setting(CMD_OLED_BRIGHTNESS, &[level])
    }

    /// Transient: leaves custom OLED drawing and restores the base-station UI.
    pub fn return_to_ui(&self) -> Result<(), String> {
        self.send(CMD_OLED_RETURN_TO_UI, &[])
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fsutil::TempDir;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    pub(crate) struct MockTransport {
        queued: Mutex<VecDeque<Vec<u8>>>,
        writes: Arc<Mutex<Vec<Vec<u8>>>>,
        status_events: Mutex<Vec<Vec<u8>>>,
        pub(crate) feature_signal: Option<std::sync::mpsc::Sender<()>>,
        pub(crate) fail_feature: Option<Mutex<usize>>,
    }

    impl MockTransport {
        pub(crate) fn new() -> Self {
            Self {
                queued: Mutex::new(VecDeque::new()),
                writes: Arc::new(Mutex::new(Vec::new())),
                status_events: Mutex::new(Vec::new()),
                feature_signal: None,
                fail_feature: None,
            }
        }

        pub(crate) fn shared_writes(&self) -> Arc<Mutex<Vec<Vec<u8>>>> {
            Arc::clone(&self.writes)
        }
    }

    impl Transport for MockTransport {
        fn write(&self, data: &[u8]) -> Result<(), String> {
            self.writes.lock().unwrap().push(data.to_vec());
            if data.len() >= 2 && data[1] == CMD_STATUS {
                for event in self.status_events.lock().unwrap().drain(..) {
                    self.queued.lock().unwrap().push_back(event);
                }
                // Fresh reply: brightness (byte 11) = 7.
                let mut reply = vec![0u8; 16];
                reply[0] = 0x06;
                reply[1] = CMD_STATUS;
                reply[11] = 7;
                self.queued.lock().unwrap().push_back(reply);
            } else if data.len() >= 2 && data[1] == CMD_AUDIO_STATUS {
                let mut reply = vec![0u8; 19];
                reply[0] = 0x06;
                reply[1] = CMD_AUDIO_STATUS;
                reply[3] = 10;
                reply[4] = 2;
                reply[6] = 3;
                reply[17] = 5;
                reply[18] = 2;
                self.queued.lock().unwrap().push_back(reply);
            } else if data.len() >= 2 && data[1] == CMD_UX_STATUS {
                let mut reply = vec![0u8; 6];
                reply[0] = 0x06;
                reply[1] = CMD_UX_STATUS;
                reply[2] = 2;
                reply[3] = 8;
                reply[5] = 1;
                self.queued.lock().unwrap().push_back(reply);
            }
            Ok(())
        }

        fn read(&self, _timeout_ms: u32) -> Result<Option<Vec<u8>>, String> {
            Ok(self.queued.lock().unwrap().pop_front())
        }

        fn send_feature_report(&self, _data: &[u8]) -> Result<(), String> {
            if let Some(tx) = &self.feature_signal {
                let _ = tx.send(());
            }
            if let Some(countdown) = &self.fail_feature {
                let mut remaining = countdown.lock().unwrap();
                *remaining -= 1;
                if *remaining == 0 {
                    return Err("OLED report failed".into());
                }
            }
            Ok(())
        }

        fn description(&self) -> String {
            "mock".into()
        }

        fn path(&self) -> String {
            "mock".into()
        }
    }

    pub(crate) fn test_device(mock: MockTransport) -> (TempDir, ArctisNovaPro) {
        let dir = TempDir::new("test");
        let device = device_in(&dir, mock);
        (dir, device)
    }

    pub(crate) fn device_in(dir: &Path, mock: MockTransport) -> ArctisNovaPro {
        ArctisNovaPro::with_transport(Box::new(mock), dir.join("hid.lock"))
    }

    #[test]
    fn another_handle_can_replace_a_game_display_without_being_cleared() {
        use crate::gamesense::{apply_oled, OledAction};
        let mock = MockTransport::new();
        let writes = mock.shared_writes();
        let (dir, game) = test_device(mock);
        let other = MockTransport::new();
        let other_writes = other.shared_writes();
        let manual = ArctisNovaPro::with_transport(Box::new(other), dir.join("hid.lock"));
        let event = OledAction::RenderText("event".into());
        apply_oled(&game, event.clone()).unwrap();
        let queued = game.oled_generation().unwrap();
        manual.display_text_centered("manual", 1, false).unwrap();
        assert!(!game.draw_game("stale", queued, || true).unwrap());
        apply_oled(&game, OledAction::ReturnToUi).unwrap();
        assert!(writes.lock().unwrap().is_empty());

        apply_oled(&game, event.clone()).unwrap();
        apply_oled(&manual, event).unwrap();
        apply_oled(&game, OledAction::ReturnToUi).unwrap();
        assert!(writes.lock().unwrap().is_empty());
        apply_oled(&manual, OledAction::ReturnToUi).unwrap();
        apply_oled(&manual, OledAction::ReturnToUi).unwrap();
        let writes = other_writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0][1], CMD_OLED_RETURN_TO_UI);
    }

    #[test]
    fn stop_and_idle_leave_a_newer_manual_bitmap_in_place() {
        use crate::gamesense::{apply_oled, GameSenseEngine};
        let mock = MockTransport::new();
        let writes = mock.shared_writes();
        let (dir, game) = test_device(mock);
        let manual =
            ArctisNovaPro::with_transport(Box::new(MockTransport::new()), dir.join("hid.lock"));
        let body = r#"{"game":"g","event":"e"}"#;
        for stop in [true, false] {
            let mut engine = GameSenseEngine::new();
            engine.handle_request("POST", "/bind_game_event", body);
            let (_, _, draw) = engine.handle_request("POST", "/game_event", body);
            apply_oled(&game, draw.unwrap()).unwrap();
            manual.draw_bitmap(&oled::Bitmap::new()).unwrap();
            let release = if stop {
                engine.handle_request("POST", "/stop_game", body).2
            } else {
                engine.idle_action(Instant::now() + Duration::from_secs(31))
            };
            apply_oled(&game, release.unwrap()).unwrap();
            assert!(writes.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn only_a_render_that_reached_the_display_needs_cleanup() {
        use crate::gamesense::{apply_oled, OledAction};
        for (fail_at, restores) in [(1, 0), (2, 1)] {
            let mut mock = MockTransport::new();
            mock.fail_feature = Some(Mutex::new(fail_at));
            let writes = mock.shared_writes();
            let (_dir, device) = test_device(mock);
            assert!(apply_oled(&device, OledAction::RenderText("event".into())).is_err());
            apply_oled(&device, OledAction::ReturnToUi).unwrap();
            assert_eq!(writes.lock().unwrap().len(), restores);
        }
    }

    #[test]
    fn manual_restore_invalidates_game_cleanup() {
        use crate::gamesense::{apply_oled, OledAction};
        let mock = MockTransport::new();
        let writes = mock.shared_writes();
        let (_dir, device) = test_device(mock);
        apply_oled(&device, OledAction::RenderText("event".into())).unwrap();
        device.return_to_ui().unwrap();
        apply_oled(&device, OledAction::ReturnToUi).unwrap();
        assert_eq!(writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn device_write_invalidates_daemon_cache() {
        let dir = TempDir::new("cache");
        let cache = dir.join("device-cache.json");
        fs::write(&cache, b"{}").unwrap();
        let device =
            ArctisNovaPro::with_transport(Box::new(MockTransport::new()), dir.join("hid.lock"));
        device.set_brightness(5).unwrap();
        assert!(!cache.exists());
    }

    #[test]
    fn query_drains_stale_reply_before_matching_fresh_one() {
        let mock = MockTransport::new();
        // Stale status reply from an earlier transaction: brightness = 2.
        let mut stale = vec![0u8; 16];
        stale[0] = 0x06;
        stale[1] = CMD_STATUS;
        stale[11] = 2;
        mock.queued.lock().unwrap().push_back(stale);

        let (_dir, device) = test_device(mock);
        let status = device.status(50).unwrap();
        assert_eq!(status.brightness, 7);
    }

    #[test]
    fn query_with_events_returns_all_settings_and_preserves_dial_events() {
        let mock = MockTransport::new();
        mock.queued.lock().unwrap().push_back(vec![
            crate::protocol::EVENT_ID,
            crate::protocol::CMD_VOLUME,
            12,
        ]);
        mock.status_events.lock().unwrap().push(vec![
            crate::protocol::EVENT_ID,
            crate::protocol::CMD_CHATMIX,
            30,
            70,
        ]);
        let (_dir, device) = test_device(mock);
        let mut events = Vec::new();
        let mut published = false;
        let readings = device
            .query_with_events(50, &mut events, |_| published = true)
            .unwrap()
            .unwrap();
        assert!(published);
        assert_eq!(readings.status.brightness, 7);
        let audio = readings.audio.unwrap();
        assert!(audio.gain_high);
        assert_eq!(audio.eq_preset, 3);
        assert_eq!(audio.mic_volume, 5);
        assert_eq!(audio.sidetone, 2);
        let ux = readings.ux.unwrap();
        assert_eq!(ux.dim_timer, 2);
        assert_eq!(ux.oled_brightness, 8);
        assert_eq!(ux.homescreen, 1);
        assert_eq!(
            events,
            vec![
                Event::Volume { raw: 12 },
                Event::ChatMix { game: 30, chat: 70 },
            ]
        );
    }

    #[test]
    fn flatten_eq_zeroes_custom_bands_then_selects_flat() {
        let mock = MockTransport::new();
        let writes = mock.shared_writes();
        let (_dir, device) = test_device(mock);
        device.flatten_eq().unwrap();
        let writes = writes.lock().unwrap();
        assert_eq!(writes.len(), 4);
        assert_eq!(writes[0][..3], [0x06, CMD_EQ_PRESET, 4]);
        assert_eq!(writes[1][..3], [0x06, CMD_EQ_BANDS, 0x14]);
        assert_eq!(writes[1][3], 0x14);
        assert_eq!(writes[2][..3], [0x06, CMD_EQ_PRESET, 0]);
        assert_eq!(writes[3][..2], [0x06, CMD_SAVE]);
    }

    #[cfg(unix)]
    #[test]
    fn hid_lock_serializes_transactions_across_threads() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        let dir = TempDir::new("lock-test");
        let path = dir.join("hid.lock");
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let path = path.clone();
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let _lock = lock_file(&path).unwrap();
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(current, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(50));
                    active.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }
}
