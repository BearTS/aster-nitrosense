//! What the companion remembers, in `companion.json`: whether it is on, its address and the paired phones.

use super::pairing::{self, Device};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Mutex;

pub(super) const FILE: &str = "companion.json";
const UNREADABLE: &str = "The phone companion's settings could not be read. Nothing was changed.";
const UNSAVED: &str = "The phone companion's settings could not be saved.";
/// A phone in use writes the file at most once in this many milliseconds.
const SEEN_STEP: i64 = 5 * 60_000;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Saved {
    pub on: bool,
    pub address: Option<Ipv4Addr>,
    pub devices: Vec<Device>,
}

pub(super) struct Settings { file: PathBuf, kept: Mutex<Option<Saved>> }

impl Settings {
    pub fn new(file: PathBuf) -> Self { Self { file, kept: Mutex::new(None) } }

    fn load(&self) -> Result<Saved, String> {
        match std::fs::read(&self.file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| UNREADABLE.into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
            Err(_) => Err(UNREADABLE.into()),
        }
    }

    /// Reads or changes the settings. Nothing changes in memory unless it is on disk first.
    fn with<T>(&self, work: impl FnOnce(&mut Saved) -> (T, bool)) -> Result<T, String> {
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.is_none() { *kept = Some(self.load()?); }
        let mut next = kept.clone().unwrap_or_default();
        let (answer, changed) = work(&mut next);
        if changed {
            let bytes = serde_json::to_vec_pretty(&next).map_err(|_| UNSAVED)?;
            crate::store::write_whole(&self.file, &bytes).map_err(|_| UNSAVED)?;
            *kept = Some(next);
        }
        Ok(answer)
    }

    pub fn get(&self) -> Result<Saved, String> { self.with(|saved| (saved.clone(), false)) }

    pub fn switch(&self, on: bool, address: Option<Ipv4Addr>) -> Result<(), String> {
        self.with(|saved| {
            saved.on = on;
            if address.is_some() { saved.address = address; }
            ((), true)
        })
    }

    pub fn full(&self) -> Result<bool, String> { self.with(|saved| (saved.devices.len() >= pairing::MAX_DEVICES, false)) }

    /// False when the list filled up meanwhile.
    pub fn add(&self, device: Device) -> Result<bool, String> {
        self.with(|saved| {
            if saved.devices.len() >= pairing::MAX_DEVICES { return (false, false); }
            saved.devices.push(device);
            (true, true)
        })
    }

    pub fn revoke(&self, id: &str) -> Result<(), String> {
        self.with(|saved| {
            let before = saved.devices.len();
            saved.devices.retain(|device| device.id != id);
            ((), saved.devices.len() != before)
        })
    }

    pub fn paired(&self, id: &str) -> bool {
        self.with(|saved| (saved.devices.iter().any(|device| device.id == id), false)).unwrap_or(false)
    }

    /// The id of the phone a token belongs to, noting that it was here.
    pub fn owner(&self, token: &str, now: i64) -> Option<String> {
        let (id, seen_at) = self.with(|saved| (pairing::owner(&saved.devices, token).map(|device| (device.id.clone(), device.seen_at)), false)).ok()??;
        if now - seen_at >= SEEN_STEP {
            // A date that could not be written is no reason to turn the phone away.
            let _ = self.with(|saved| {
                for device in saved.devices.iter_mut().filter(|device| device.id == id) { device.seen_at = now; }
                ((), true)
            });
        }
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(name: &str) -> Settings {
        let dir = std::env::temp_dir().join(format!("aster-companion-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(dir.join(FILE));
        Settings::new(dir.join(FILE))
    }

    #[test]
    fn a_phone_stays_paired_after_a_restart_until_it_is_removed() {
        let first = settings("restart");
        let (device, token) = pairing::new_device("Phone", 0).unwrap();
        let id = device.id.clone();
        assert!(first.add(device).unwrap());
        let again = Settings::new(first.file.clone());
        assert_eq!(again.owner(&token, 1).as_deref(), Some(id.as_str()));
        again.revoke(&id).unwrap();
        assert!(again.owner(&token, 1).is_none());
        assert!(!again.paired(&id));
        assert!(Settings::new(first.file.clone()).owner(&token, 1).is_none());
        assert!(!std::fs::read_to_string(&first.file).unwrap().contains(&token));
    }

    #[test]
    fn an_unreadable_file_is_an_error_and_is_left_alone() {
        let settings = settings("damaged");
        std::fs::write(&settings.file, b"{ not json").unwrap();
        let (device, _) = pairing::new_device("Phone", 0).unwrap();
        assert!(settings.get().is_err());
        assert!(settings.add(device).is_err());
        assert!(settings.switch(true, None).is_err());
        assert_eq!(std::fs::read(&settings.file).unwrap(), b"{ not json");
    }

    #[test]
    fn the_list_of_phones_has_an_end() {
        let settings = settings("full");
        for _ in 0..pairing::MAX_DEVICES { assert!(settings.add(pairing::new_device("Phone", 0).unwrap().0).unwrap()); }
        assert!(settings.full().unwrap());
        assert!(!settings.add(pairing::new_device("Phone", 0).unwrap().0).unwrap());
    }

    #[test]
    fn being_seen_is_written_now_and_then() {
        let settings = settings("seen");
        let (device, token) = pairing::new_device("Phone", 0).unwrap();
        settings.add(device).unwrap();
        settings.owner(&token, SEEN_STEP - 1);
        assert_eq!(settings.get().unwrap().devices[0].seen_at, 0);
        settings.owner(&token, SEEN_STEP);
        assert_eq!(settings.get().unwrap().devices[0].seen_at, SEEN_STEP);
    }
}
