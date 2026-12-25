//! Everything about the meter gateway that does not need the board, so it can be tested on any computer.
#![forbid(unsafe_code)]

pub mod api;
pub mod auth;
pub mod decode;
pub mod frame;
pub mod home_assistant;
pub mod meters;
pub mod mqtt;
#[cfg(test)]
mod preview;
pub mod storage;

use std::sync::{Mutex, MutexGuard, PoisonError};

/// The data stays usable even if another thread panicked while holding the lock.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whole numbers without ".0", as people expect them.
fn number(value: f64) -> serde_json::Value {
    if value.fract() == 0.0 && value.abs() < 1e15 { (value as i64).into() } else { value.into() }
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

pub fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let digits = text.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<Vec<_>>>()?;
    let (pairs, rest) = digits.as_chunks::<2>();
    (!pairs.is_empty() && rest.is_empty()).then(|| pairs.iter().map(|[high, low]| high << 4 | low).collect())
}
