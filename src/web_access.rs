//! Devices allowed to use the web panel over the network.
//!
//! A device is paired once with a short code shown in the app. It then holds a
//! random token in a cookie until it is removed here; only a hash is saved.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fsutil::{back_up_corrupt, now_ms, read_for_update, write_atomic};

const CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// Wrong guesses before a code stops working, so it cannot be brute-forced.
const MAX_TRIES: u8 = 5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub paired_ms: u64,
    pub seen_ms: u64,
    token_hash: String,
}

struct Code {
    digits: String,
    expires: Instant,
    tries: u8,
}

struct Inner {
    devices: Vec<Device>,
    code: Option<Code>,
}

pub struct Access {
    path: PathBuf,
    inner: Mutex<Inner>,
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut raw = vec![0u8; bytes];
    getrandom::fill(&mut raw).map_err(|e| format!("random numbers unavailable: {e}"))?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

fn hash(token: &str) -> String {
    Sha256::digest(token).iter().map(|b| format!("{b:02x}")).collect()
}

fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
    match name.trim() {
        "" => "Unnamed device".into(),
        name => name.into(),
    }
}

impl Access {
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let bytes = read_for_update(&path)?.unwrap_or_default();
        let devices = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            back_up_corrupt(&path, &bytes);
            Vec::new()
        });
        Ok(Self {
            path,
            inner: Mutex::new(Inner {
                devices,
                code: None,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, devices: &[Device]) -> Result<(), String> {
        let body = serde_json::to_vec_pretty(devices).map_err(|e| e.to_string())?;
        write_atomic(&self.path, &body)
    }

    pub fn devices(&self) -> Vec<Device> {
        self.lock().devices.clone()
    }

    /// Show a new code. It pairs one device and replaces any earlier code.
    pub fn start_pairing(&self) -> Result<(), String> {
        let mut raw = [0u8; 8];
        getrandom::fill(&mut raw).map_err(|e| format!("random numbers unavailable: {e}"))?;
        self.lock().code = Some(Code {
            digits: format!("{:06}", u64::from_le_bytes(raw) % 1_000_000),
            expires: Instant::now() + CODE_LIFETIME,
            tries: 0,
        });
        Ok(())
    }

    pub fn cancel_pairing(&self) {
        self.lock().code = None;
    }

    /// The current code and how long it still works.
    pub fn pairing(&self) -> Option<(String, Duration)> {
        let inner = self.lock();
        let code = inner.code.as_ref()?;
        // `pair` refuses a code at the instant it expires, so do not show it then.
        let left = code.expires.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        Some((code.digits.clone(), left))
    }

    /// Exchange a code for a device token.
    pub fn pair(&self, digits: &str, name: &str) -> Result<String, String> {
        let digits: String = digits.chars().filter(|c| !c.is_whitespace()).collect();
        let mut inner = self.lock();
        let code = match inner.code.as_mut() {
            Some(code) if code.expires > Instant::now() => code,
            _ => return Err("no pairing code is active; choose Pair a device in the app".into()),
        };
        if code.digits != digits {
            code.tries += 1;
            if code.tries >= MAX_TRIES {
                inner.code = None;
                return Err("too many wrong codes; get a new one in the app".into());
            }
            return Err("wrong code".into());
        }
        let token = random_hex(32)?;
        let now = now_ms();
        let mut devices = inner.devices.clone();
        devices.push(Device {
            id: random_hex(8)?,
            name: clean_name(name),
            paired_ms: now,
            seen_ms: now,
            token_hash: hash(&token),
        });
        self.save(&devices)?;
        inner.devices = devices;
        inner.code = None;
        Ok(token)
    }

    pub fn allows(&self, token: &str) -> bool {
        let hash = hash(token);
        self.lock().devices.iter().any(|d| d.token_hash == hash)
    }

    /// Record that a paired device opened the panel.
    pub fn mark_seen(&self, token: &str) {
        let hash = hash(token);
        let mut inner = self.lock();
        if let Some(device) = inner.devices.iter_mut().find(|d| d.token_hash == hash) {
            device.seen_ms = now_ms();
            let _ = self.save(&inner.devices);
        }
    }

    /// Stop trusting one device, or all of them. This applies at once even if
    /// saving fails.
    pub fn remove(&self, id: Option<&str>) -> Result<(), String> {
        let mut inner = self.lock();
        inner.devices.retain(|d| id.is_some_and(|id| d.id != id));
        self.save(&inner.devices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::TempDir;

    fn paired(access: &Access, name: &str) -> String {
        access.start_pairing().unwrap();
        let code = access.pairing().unwrap().0;
        access.pair(&code, name).unwrap()
    }

    #[test]
    fn paired_devices_stay_until_removed() {
        let dir = TempDir::new("access");
        let path = dir.join("web-devices.json");
        let access = Access::open(path.clone()).unwrap();
        let phone = paired(&access, "  My\nPhone ");
        let tablet = paired(&access, "");
        assert_ne!(phone, tablet);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains(&phone), "the token itself must not be saved");

        let access = Access::open(path.clone()).unwrap();
        assert!(access.allows(&phone) && access.allows(&tablet));
        assert!(!access.allows("") && !access.allows("guess"));
        let devices = access.devices();
        assert_eq!(devices[0].name, "MyPhone");
        assert_eq!(devices[1].name, "Unnamed device");

        access.remove(Some(&devices[0].id)).unwrap();
        assert!(!access.allows(&phone) && access.allows(&tablet));
        access.remove(None).unwrap();
        assert!(Access::open(path).unwrap().devices().is_empty());
    }

    #[test]
    fn codes_are_single_use_expire_and_limit_guesses() {
        let dir = TempDir::new("access-code");
        let access = Access::open(dir.join("web-devices.json")).unwrap();
        assert!(access.pair("000000", "x").is_err(), "no code was requested");

        access.start_pairing().unwrap();
        let code = access.pairing().unwrap().0;
        assert_eq!(code.len(), 6);
        access.pair(&format!("{} {}", &code[..3], &code[3..]), "x").unwrap();
        assert!(access.pair(&code, "x").is_err(), "code was already used");

        access.start_pairing().unwrap();
        let code = access.pairing().unwrap().0;
        for _ in 0..MAX_TRIES {
            assert!(access.pair("wrong", "x").is_err());
        }
        assert!(access.pair(&code, "x").is_err(), "too many guesses");

        access.start_pairing().unwrap();
        let code = access.pairing().unwrap().0;
        access.lock().code.as_mut().unwrap().expires = Instant::now();
        assert!(access.pairing().is_none());
        assert!(access.pair(&code, "x").is_err(), "code expired");
        assert_eq!(access.devices().len(), 1);
    }
}
