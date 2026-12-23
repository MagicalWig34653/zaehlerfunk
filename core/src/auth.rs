//! Password, sessions and protection against guessing.
use std::{net::IpAddr, sync::Arc};

use base64::{Engine, prelude::BASE64_STANDARD};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::{
    storage::{Storage, StorageError},
    to_hex,
};

const HASH_ROUNDS: u32 = 5000;
const SALT: usize = 32;
const RECORD: usize = SALT + 64;
const MAX_SESSIONS: usize = 4;
const SESSION_MS: u64 = 12 * 3600 * 1000;
const MAX_ADDRESSES: usize = 16;
const MAX_FAILED: u8 = 5;
const LOCK_MS: u64 = 30 * 1000;

pub type Random = Box<dyn Fn(&mut [u8]) + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Wrong,
    /// Too many wrong passwords from this address.
    Locked,
}

enum Password {
    /// A new device: the first visitor chooses the password.
    Unset,
    /// Salt and hash as text.
    Set(String),
    /// Storage fault: must not look like a new device.
    Unreadable,
}

struct Session {
    token: String,
    used_ms: u64,
}

struct Attempts {
    address: IpAddr,
    failed: u8,
    last_ms: u64,
    locked_until_ms: u64,
}

pub struct Auth {
    storage: Arc<dyn Storage>,
    random: Random,
    password: Password,
    sessions: Vec<Session>,
    attempts: Vec<Attempts>,
}

/// Compares without revealing by its duration where the difference is.
fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn hash(password: &str, salt: &str) -> String {
    let mut out = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt.as_bytes(), HASH_ROUNDS, &mut out);
    to_hex(&out)
}

impl Auth {
    pub fn load(storage: Arc<dyn Storage>, random: Random) -> Self {
        let password = match storage.load("password").map(|r| r.map(String::from_utf8)) {
            // Settings without a password: the entry got lost, so a visitor must not choose a new one.
            Ok(None) if storage.names().is_ok_and(|names| names.is_empty()) => Password::Unset,
            Ok(Some(Ok(record))) if record.len() == RECORD && record.is_ascii() => Password::Set(record),
            _ => Password::Unreadable,
        };
        Self { storage, random, password, sessions: Vec::new(), attempts: Vec::new() }
    }

    pub fn is_new(&self) -> bool {
        matches!(self.password, Password::Unset)
    }

    pub fn is_unreadable(&self) -> bool {
        matches!(self.password, Password::Unreadable)
    }

    fn random_text(&self) -> String {
        let mut bytes = [0; 16];
        (self.random)(&mut bytes);
        to_hex(&bytes)
    }

    /// Ends all sessions.
    pub fn set_password(&mut self, password: &str) -> Result<(), StorageError> {
        let salt = self.random_text();
        let record = hash(password, &salt);
        let record = salt + &record;
        self.storage.save("password", record.as_bytes())?;
        self.password = Password::Set(record);
        self.sessions.clear();
        Ok(())
    }

    /// Five wrong passwords lock the sending address only, so nobody can lock out everyone else.
    pub fn check_password(&mut self, address: IpAddr, password: &str, now_ms: u64) -> Result<(), Refusal> {
        let Password::Set(record) = &self.password else { return Err(Refusal::Wrong) };
        let known = self.attempts.iter().position(|a| a.address == address);
        if known.is_some_and(|i| self.attempts[i].locked_until_ms > now_ms) {
            return Err(Refusal::Locked);
        }
        let (salt, expected) = record.split_at(SALT);
        if same(&hash(password, salt), expected) {
            known.map(|i| self.attempts.swap_remove(i));
            return Ok(());
        }
        let i = known.unwrap_or_else(|| {
            if self.attempts.len() >= MAX_ADDRESSES
                && let Some((oldest, _)) = self.attempts.iter().enumerate().min_by_key(|(_, a)| (a.locked_until_ms > now_ms, a.last_ms))
            {
                self.attempts.swap_remove(oldest);
            }
            self.attempts.push(Attempts { address, failed: 0, last_ms: now_ms, locked_until_ms: 0 });
            self.attempts.len() - 1
        });
        let a = &mut self.attempts[i];
        a.last_ms = now_ms;
        a.failed += 1;
        if a.failed < MAX_FAILED {
            return Err(Refusal::Wrong);
        }
        (a.failed, a.locked_until_ms) = (0, now_ms + LOCK_MS);
        Err(Refusal::Locked)
    }

    /// Starts a session and returns its token.
    pub fn new_session(&mut self, now_ms: u64) -> String {
        if self.sessions.len() >= MAX_SESSIONS {
            self.sessions.remove(0);
        }
        let token = self.random_text();
        self.sessions.push(Session { token: token.clone(), used_ms: now_ms });
        token
    }

    pub fn end_session(&mut self, token: &str) {
        self.sessions.retain(|s| !same(&s.token, token));
    }

    /// By session, or by user "admin" and the password for scripts.
    pub fn is_allowed(&mut self, session: Option<&str>, authorization: Option<&str>, address: IpAddr, now_ms: u64) -> bool {
        if !matches!(self.password, Password::Set(_)) {
            return false;
        }
        self.sessions.retain(|s| now_ms.saturating_sub(s.used_ms) <= SESSION_MS);
        if let Some(s) = session.and_then(|token| self.sessions.iter_mut().find(|s| same(&s.token, token))) {
            s.used_ms = now_ms;
            return true;
        }
        let pair = authorization
            .and_then(|a| a.strip_prefix("Basic "))
            .filter(|a| a.len() <= 300)
            .and_then(|a| BASE64_STANDARD.decode(a.trim()).ok())
            .and_then(|b| String::from_utf8(b).ok());
        pair.as_deref()
            .and_then(|p| p.strip_prefix("admin:"))
            .is_some_and(|password| self.check_password(address, password, now_ms).is_ok())
    }
}
