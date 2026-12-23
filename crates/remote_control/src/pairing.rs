use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use base64::Engine as _;
use rand::{Rng as _, RngCore as _, SeedableRng as _, rngs::StdRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);
const CODE_ATTEMPTS: u32 = 5;
const TOKEN_BYTES: usize = 32;
const MAX_DEVICE_NAME_CHARS: usize = 40;

#[derive(Debug, PartialEq, Eq)]
pub enum PairingError {
    NoActiveCode,
    Expired,
    WrongCode,
    TooManyAttempts,
    Storage(String),
}

impl PairingError {
    pub fn message(&self) -> &str {
        match self {
            Self::NoActiveCode => {
                "Nessun codice attivo: in Zed esegui «remote control: pair device»."
            }
            Self::Expired => "Il codice è scaduto: generane uno nuovo in Zed.",
            Self::WrongCode => "Codice errato.",
            Self::TooManyAttempts => "Troppi tentativi: generane uno nuovo in Zed.",
            Self::Storage(_) => "Zed non è riuscito a salvare il dispositivo.",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Device {
    name: String,
    token_sha256: String,
    paired_at_unix_seconds: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct DeviceFile {
    devices: Vec<Device>,
}

struct ActiveCode {
    code: String,
    expires_at: Instant,
    attempts_left: u32,
}

/// Pairing codes and paired devices. Only the SHA-256 of each device token is stored, so the
/// file on disk cannot be used to sign in.
pub struct Pairing {
    path: PathBuf,
    devices: Mutex<Vec<Device>>,
    active_code: Mutex<Option<ActiveCode>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pairing {
    pub fn devices_path(directory: &Path) -> PathBuf {
        directory.join("dispositivi.json")
    }

    pub fn load(directory: &Path) -> Result<Self> {
        let path = Self::devices_path(directory);
        let devices = match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice::<DeviceFile>(&bytes)
                    .with_context(|| format!("invalid device list at {}", path.display()))?
                    .devices
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to read device list {}", path.display()));
            }
        };
        Ok(Self {
            path,
            devices: Mutex::new(devices),
            active_code: Mutex::new(None),
        })
    }

    pub fn device_count(&self) -> usize {
        lock(&self.devices).len()
    }

    /// Starts a new pairing window, replacing any previous code.
    pub fn start_pairing(&self) -> String {
        let code = format!("{:06}", StdRng::from_os_rng().random_range(0..1_000_000u32));
        *lock(&self.active_code) = Some(ActiveCode {
            code: code.clone(),
            expires_at: Instant::now() + CODE_LIFETIME,
            attempts_left: CODE_ATTEMPTS,
        });
        code
    }

    /// Exchanges a pairing code for a new device token. The code works once.
    pub fn redeem(&self, code: &str, device_name: &str) -> Result<String, PairingError> {
        {
            let mut active_code = lock(&self.active_code);
            let Some(active) = active_code.as_mut() else {
                return Err(PairingError::NoActiveCode);
            };
            if Instant::now() >= active.expires_at {
                *active_code = None;
                return Err(PairingError::Expired);
            }
            if !constant_time_eq(active.code.as_bytes(), code.trim().as_bytes()) {
                active.attempts_left = active.attempts_left.saturating_sub(1);
                if active.attempts_left == 0 {
                    *active_code = None;
                    return Err(PairingError::TooManyAttempts);
                }
                return Err(PairingError::WrongCode);
            }
            *active_code = None;
        }

        let mut token_bytes = [0u8; TOKEN_BYTES];
        StdRng::from_os_rng().fill_bytes(&mut token_bytes);
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token_bytes);
        let name: String = device_name
            .trim()
            .chars()
            .filter(|character| !character.is_control())
            .take(MAX_DEVICE_NAME_CHARS)
            .collect();
        let device = Device {
            name: if name.is_empty() {
                "iPhone".to_string()
            } else {
                name
            },
            token_sha256: token_hash(&token),
            paired_at_unix_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs()),
        };

        let mut devices = lock(&self.devices);
        devices.push(device);
        if let Err(error) = save_devices(&self.path, &devices) {
            devices.pop();
            log::error!("remote control: {error:#}");
            return Err(PairingError::Storage(format!("{error:#}")));
        }
        Ok(token)
    }

    pub fn is_authorized(&self, token: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        let hash = token_hash(token);
        lock(&self.devices).iter().fold(false, |found, device| {
            found | constant_time_eq(device.token_sha256.as_bytes(), hash.as_bytes())
        })
    }

    pub fn unpair_all(&self) -> Result<()> {
        let mut devices = lock(&self.devices);
        save_devices(&self.path, &[])?;
        devices.clear();
        *lock(&self.active_code) = None;
        Ok(())
    }
}

fn save_devices(path: &Path, devices: &[Device]) -> Result<()> {
    let file = DeviceFile {
        devices: devices.to_vec(),
    };
    crate::write_atomically(path, &serde_json::to_vec_pretty(&file)?)
}

pub(crate) fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "remote_control_pairing_{name}_{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&directory).ok();
        directory
    }

    #[test]
    fn code_pairs_once_and_token_survives_reload() -> Result<()> {
        let directory = temporary_directory("once");
        let pairing = Pairing::load(&directory)?;
        let code = pairing.start_pairing();
        assert_eq!(code.len(), 6);
        let token = pairing
            .redeem(&code, "iPhone di prova")
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert!(pairing.is_authorized(&token));
        assert!(!pairing.is_authorized("altro"));
        assert!(!pairing.is_authorized(""));
        assert_eq!(
            pairing.redeem(&code, "secondo"),
            Err(PairingError::NoActiveCode)
        );

        let reloaded = Pairing::load(&directory)?;
        assert!(reloaded.is_authorized(&token));
        let stored = std::fs::read_to_string(Pairing::devices_path(&directory))?;
        assert!(!stored.contains(&token));

        reloaded.unpair_all()?;
        assert!(!reloaded.is_authorized(&token));
        assert!(!Pairing::load(&directory)?.is_authorized(&token));
        std::fs::remove_dir_all(&directory).ok();
        Ok(())
    }

    #[test]
    fn wrong_codes_burn_the_code() -> Result<()> {
        let directory = temporary_directory("wrong");
        let pairing = Pairing::load(&directory)?;
        let code = pairing.start_pairing();
        let wrong = if code == "000000" { "111111" } else { "000000" };
        for _ in 0..CODE_ATTEMPTS - 1 {
            assert_eq!(pairing.redeem(wrong, "x"), Err(PairingError::WrongCode));
        }
        assert_eq!(
            pairing.redeem(wrong, "x"),
            Err(PairingError::TooManyAttempts)
        );
        assert_eq!(pairing.redeem(&code, "x"), Err(PairingError::NoActiveCode));
        std::fs::remove_dir_all(&directory).ok();
        Ok(())
    }
}
