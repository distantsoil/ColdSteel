//! Live VU levels from per-app peaks.

use std::collections::BTreeMap;

use crate::config::CHANNELS;

pub struct Meters;

impl Meters {
    pub fn spawn() -> Self {
        Self
    }

    /// Raw 0..1 peak levels (game, chat, media, aux, mic): the loudest app
    /// routed to each channel.
    pub fn levels(&self, routes: &BTreeMap<String, String>) -> [f32; 5] {
        let mut levels = [0.0f32; 5];
        for (app, peak) in crate::native::app_peaks() {
            let channel = routes.get(&app);
            if let Some(i) = CHANNELS.iter().position(|c| Some(*c) == channel.map(String::as_str)) {
                levels[i] = levels[i].max(peak);
            }
        }
        levels[4] = crate::native::mic_peak();
        levels
    }
}
