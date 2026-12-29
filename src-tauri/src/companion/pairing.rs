//! Lets a phone in once: the QR code's secret or six typed digits are traded for the phone's own token.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

pub(super) const OFFER_LASTS: Duration = Duration::from_secs(120);
const CODE_TRIES: u8 = 5;
/// Typed codes from all phones together, so a new code every five tries does not mean endless guesses.
const GUESS_BURST: f64 = 10.0;
const GUESSES_PER_SECOND: f64 = 1.0 / 6.0;
/// Someone who can pair can also fill the list: it stops here.
pub(super) const MAX_DEVICES: usize = 16;
const NAME_CHARS: usize = 40;

/// A paired phone. The token itself is never kept, only its hash.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Device {
    pub id: String,
    pub name: String,
    pub token_sha256: String,
    pub paired_at: i64,
    pub seen_at: i64,
}

/// What the phone sends to pair: the QR code's secret, or the digits typed by hand.
#[derive(Deserialize)]
pub(super) struct Proof {
    pub secret: Option<String>,
    pub code: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// No code is on show, or it ran out.
    Expired,
    Wrong,
    /// Wrong for the fifth time: Aster now shows other digits.
    Replaced,
    TooMany,
}

struct Offer {
    secret: [u8; 16],
    code: String,
    tries_left: u8,
    ends: Instant,
}

/// Tokens that come back at a steady rate, up to a burst.
pub(super) struct Bucket { left: f64, at: Instant }

impl Bucket {
    pub fn full(burst: f64, now: Instant) -> Self { Self { left: burst, at: now } }

    pub fn take(&mut self, burst: f64, per_second: f64, now: Instant) -> bool {
        self.left = (self.left + now.saturating_duration_since(self.at).as_secs_f64() * per_second).min(burst);
        self.at = now;
        if self.left < 1.0 { return false; }
        self.left -= 1.0;
        true
    }

    pub fn idle_for(&self, now: Instant) -> Duration { now.saturating_duration_since(self.at) }
}

pub(super) struct Pairing { offer: Option<Offer>, guesses: Bucket }

/// What the QR code and the dialog show.
pub(super) struct Shown { pub secret: String, pub code: String }

impl Pairing {
    pub fn new(now: Instant) -> Self { Self { offer: None, guesses: Bucket::full(GUESS_BURST, now) } }

    /// A new offer; the one before stops working.
    pub fn offer(&mut self, now: Instant) -> Result<Shown, String> {
        let offer = Offer { secret: random()?, code: digits()?, tries_left: CODE_TRIES, ends: now + OFFER_LASTS };
        let shown = Shown { secret: URL_SAFE_NO_PAD.encode(offer.secret), code: offer.code.clone() };
        self.offer = Some(offer);
        Ok(shown)
    }

    pub fn withdraw(&mut self) { self.offer = None; }

    /// The digits on show now, after a refusal replaced them.
    pub fn code(&self) -> Option<&str> { self.offer.as_ref().map(|offer| offer.code.as_str()) }

    /// Accepts one proof and ends the offer with it, so neither the secret nor the digits work twice.
    pub fn redeem(&mut self, proof: &Proof, now: Instant) -> Result<(), Refusal> {
        if self.offer.as_ref().is_some_and(|offer| now >= offer.ends) { self.offer = None; }
        let Some(offer) = self.offer.as_mut() else { return Err(Refusal::Expired) };
        if let Some(secret) = &proof.secret {
            let given = URL_SAFE_NO_PAD.decode(secret).unwrap_or_default();
            if !bool::from(given.as_slice().ct_eq(&offer.secret)) { return Err(Refusal::Wrong); }
        } else {
            let given = proof.code.as_deref().unwrap_or_default();
            if !self.guesses.take(GUESS_BURST, GUESSES_PER_SECOND, now) { return Err(Refusal::TooMany); }
            if !bool::from(given.as_bytes().ct_eq(offer.code.as_bytes())) {
                offer.tries_left -= 1;
                if offer.tries_left > 0 { return Err(Refusal::Wrong); }
                let Ok(code) = digits() else {
                    self.offer = None;
                    return Err(Refusal::Expired);
                };
                offer.code = code;
                offer.tries_left = CODE_TRIES;
                return Err(Refusal::Replaced);
            }
        }
        self.offer = None;
        Ok(())
    }
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    getrandom::getrandom(&mut bytes).map_err(|_| "Windows could not make a pairing code. Try again.")?;
    Ok(bytes)
}

fn digits() -> Result<String, String> {
    // Values past the last whole million would make some codes likelier.
    const FAIR: u32 = u32::MAX - u32::MAX % 1_000_000;
    loop {
        let value = u32::from_le_bytes(random()?);
        if value < FAIR { return Ok(format!("{:06}", value % 1_000_000)); }
    }
}

fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A new device and the token only the phone gets to keep.
pub(super) fn new_device(name: &str, now: i64) -> Result<(Device, String), String> {
    let token = URL_SAFE_NO_PAD.encode(random::<32>()?);
    let name: String = name.chars().filter(|c| !c.is_control()).take(NAME_CHARS).collect();
    let id: String = random::<8>()?.iter().map(|byte| format!("{byte:02x}")).collect();
    let device = Device { id, name: name.trim().to_owned(), token_sha256: hash(&token), paired_at: now, seen_at: now };
    Ok((device, token))
}

/// The device a token belongs to. Every device is compared, so the time taken says nothing about the match.
pub(super) fn owner<'a>(devices: &'a [Device], token: &str) -> Option<&'a Device> {
    let given = hash(token);
    let mut found = None;
    for device in devices {
        if bool::from(device.token_sha256.as_bytes().ct_eq(given.as_bytes())) { found = Some(device); }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(value: &str) -> Proof { Proof { secret: Some(value.into()), code: None } }
    fn code(value: &str) -> Proof { Proof { secret: None, code: Some(value.into()) } }
    fn wrong(shown: &str) -> Proof { code(if shown == "000000" { "000001" } else { "000000" }) }

    #[test]
    fn the_secret_works_once_and_takes_the_digits_with_it() {
        let now = Instant::now();
        let mut pairing = Pairing::new(now);
        let shown = pairing.offer(now).unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(&shown.secret).unwrap().len(), 16);
        assert_eq!(pairing.redeem(&secret(&shown.secret), now), Ok(()));
        assert_eq!(pairing.redeem(&secret(&shown.secret), now), Err(Refusal::Expired));
        assert_eq!(pairing.redeem(&code(&shown.code), now), Err(Refusal::Expired));
    }

    #[test]
    fn the_digits_work_once_and_take_the_secret_with_them() {
        let now = Instant::now();
        let mut pairing = Pairing::new(now);
        let shown = pairing.offer(now).unwrap();
        assert_eq!(pairing.redeem(&code(&shown.code), now), Ok(()));
        assert_eq!(pairing.redeem(&secret(&shown.secret), now), Err(Refusal::Expired));
    }

    #[test]
    fn an_offer_ends_after_two_minutes() {
        let now = Instant::now();
        let mut pairing = Pairing::new(now);
        let shown = pairing.offer(now).unwrap();
        assert_eq!(pairing.redeem(&secret(&shown.secret), now + OFFER_LASTS), Err(Refusal::Expired));
        let shown = pairing.offer(now).unwrap();
        assert_eq!(pairing.redeem(&code(&shown.code), now + OFFER_LASTS), Err(Refusal::Expired));
        let shown = pairing.offer(now).unwrap();
        assert_eq!(pairing.redeem(&code(&shown.code), now + OFFER_LASTS - Duration::from_secs(1)), Ok(()));
    }

    #[test]
    fn the_fifth_wrong_code_changes_the_digits_without_more_time() {
        let now = Instant::now();
        let mut pairing = Pairing::new(now);
        let shown = pairing.offer(now).unwrap();
        for _ in 0..4 { assert_eq!(pairing.redeem(&wrong(&shown.code), now), Err(Refusal::Wrong)); }
        // One in a million times the new digits are the old ones; the count starts again either way.
        assert_eq!(pairing.redeem(&wrong(&shown.code), now), Err(Refusal::Replaced));
        let fresh = pairing.code().unwrap().to_owned();
        assert_eq!(pairing.redeem(&code(&fresh), now + OFFER_LASTS), Err(Refusal::Expired));
    }

    #[test]
    fn new_digits_do_not_give_endless_guesses() {
        let now = Instant::now();
        let mut pairing = Pairing::new(now);
        pairing.offer(now).unwrap();
        for _ in 0..10 {
            let shown = pairing.code().unwrap().to_owned();
            assert_ne!(pairing.redeem(&wrong(&shown), now), Err(Refusal::TooMany));
        }
        let shown = pairing.code().unwrap().to_owned();
        assert_eq!(pairing.redeem(&code(&shown), now), Err(Refusal::TooMany));
        // A new offer does not reset the count.
        let shown = pairing.offer(now).unwrap();
        assert_eq!(pairing.redeem(&code(&shown.code), now), Err(Refusal::TooMany));
        assert_eq!(pairing.redeem(&secret(&shown.secret), now), Ok(()));
    }

    #[test]
    fn an_empty_or_missing_proof_is_wrong() {
        let now = Instant::now();
        let mut pairing = Pairing::new(now);
        pairing.offer(now).unwrap();
        assert_eq!(pairing.redeem(&secret(""), now), Err(Refusal::Wrong));
        assert_eq!(pairing.redeem(&secret("not base64!"), now), Err(Refusal::Wrong));
        assert_eq!(pairing.redeem(&Proof { secret: None, code: None }, now), Err(Refusal::Wrong));
        pairing.withdraw();
        assert_eq!(pairing.redeem(&secret(""), now), Err(Refusal::Expired));
    }

    #[test]
    fn only_the_hash_of_a_token_is_kept() {
        let (device, token) = new_device("  Phone\n ", 7).unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(&token).unwrap().len(), 32);
        assert_eq!(device.name, "Phone");
        assert_eq!(device.token_sha256.len(), 64);
        assert!(!serde_json::to_string(&device).unwrap().contains(&token));
    }

    #[test]
    fn a_token_finds_its_own_device_only() {
        let (one, first) = new_device("One", 0).unwrap();
        let (two, second) = new_device("Two", 0).unwrap();
        let devices = [one, two];
        assert_eq!(owner(&devices, &first).unwrap().name, "One");
        assert_eq!(owner(&devices, &second).unwrap().name, "Two");
        assert!(owner(&devices, "").is_none());
        assert!(owner(&devices, &devices[0].token_sha256).is_none());
        assert!(owner(&devices[1..], &first).is_none());
    }
}
