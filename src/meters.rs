// Live VU levels from PipeWire monitors. parec is already on the target
// (pipewire-pulse); each channel is one tiny 8 kHz mono stream.

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    const CHANNELS: [&str; 5] = ["game", "chat", "media", "aux", "mic"];

    pub struct Meters {
        levels: Arc<[AtomicU32; 5]>,
        stop: Arc<AtomicBool>,
        pids: Arc<Mutex<Vec<u32>>>,
    }

    impl Meters {
        pub fn spawn() -> Self {
            let levels = Arc::new([
                AtomicU32::new(0),
                AtomicU32::new(0),
                AtomicU32::new(0),
                AtomicU32::new(0),
                AtomicU32::new(0),
            ]);
            let stop = Arc::new(AtomicBool::new(false));
            let pids: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
            for i in 0..CHANNELS.len() {
                let device = if i == 4 {
                    "coldsteel_mic".to_string()
                } else {
                    format!("coldsteel_{}.monitor", CHANNELS[i])
                };
                let levels = Arc::clone(&levels);
                let stop = Arc::clone(&stop);
                let pids = Arc::clone(&pids);
                thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let mut child = {
                            let Ok(mut guard) = pids.lock() else {
                                thread::sleep(Duration::from_millis(500));
                                continue;
                            };
                            if stop.load(Ordering::Relaxed) {
                                break;
                            }
                            match Command::new("parec")
                                .args([
                                    "--device",
                                    &device,
                                    "--format",
                                    "s16le",
                                    "--rate",
                                    "8000",
                                    "--channels",
                                    "1",
                                    "--raw",
                                    "--latency-msec=20",
                                    "--client-name",
                                    &format!("coldsteel-meter-{}", CHANNELS[i]),
                                ])
                                .stdin(Stdio::null())
                                .stdout(Stdio::piped())
                                .stderr(Stdio::null())
                                .spawn()
                            {
                                Ok(child) => {
                                    guard.push(child.id());
                                    child
                                }
                                Err(_) => {
                                    drop(guard);
                                    thread::sleep(Duration::from_millis(1000));
                                    continue;
                                }
                            }
                        };
                        if let Some(mut out) = child.stdout.take() {
                            let mut buf = [0u8; 2048];
                            let mut carry: Option<u8> = None;
                            while !stop.load(Ordering::Relaxed) {
                                match out.read(&mut buf) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => {
                                        let mut peak = 0i32;
                                        let mut idx = 0usize;
                                        if let Some(first) = carry.take() {
                                            let s =
                                                i16::from_le_bytes([first, buf[0]]) as i32;
                                            peak = peak.max(s.abs());
                                            idx = 1;
                                        }
                                        let end = if (n - idx) % 2 == 1 {
                                            carry = Some(buf[n - 1]);
                                            n - 1
                                        } else {
                                            n
                                        };
                                        for pair in buf[idx..end].chunks_exact(2) {
                                            let s = i16::from_le_bytes([pair[0], pair[1]])
                                                as i32;
                                            peak = peak.max(s.abs());
                                        }
                                        let level = (peak as f32 / 32768.0).min(1.0);
                                        levels[i].store(level.to_bits(), Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                        let _ = child.kill();
                        let _ = child.wait();
                        if let Ok(mut guard) = pids.lock() {
                            guard.retain(|pid| *pid != child.id());
                        }
                        levels[i].store(0f32.to_bits(), Ordering::Relaxed);
                        if !stop.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(500));
                        }
                    }
                });
            }
            Self { levels, stop, pids }
        }

        /// Raw 0..1 peak levels in CHANNELS order (game, chat, media, aux, mic).
        pub fn levels(&self) -> [f32; 5] {
            std::array::from_fn(|i| f32::from_bits(self.levels[i].load(Ordering::Relaxed)))
        }
    }

    impl Drop for Meters {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Ok(guard) = self.pids.lock() {
                for pid in guard.iter() {
                    // SAFETY: pid was returned by a child spawned by this process.
                    unsafe {
                        libc::kill(*pid as i32, libc::SIGTERM);
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod stub {
    /// Live meters require the PipeWire monitor streams on Linux.
    pub struct Meters;

    impl Meters {
        pub fn spawn() -> Self {
            Self
        }

        /// Raw 0..1 peak levels in CHANNELS order (game, chat, media, aux, mic).
        pub fn levels(&self) -> [f32; 5] {
            [0.0; 5]
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::Meters;

#[cfg(not(target_os = "linux"))]
pub use stub::Meters;
