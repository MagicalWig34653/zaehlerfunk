//! Settings and state of the MQTT connection.
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering::Relaxed},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::storage::{Storage, StorageError};

const MAX_CA: usize = 3900;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub enabled: bool,
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// Own certificate authority (PEM); stored separately because of its size.
    #[serde(skip)]
    pub ca: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self { enabled: false, tls: true, host: String::new(), port: 8883, user: String::new(), password: String::new(), ca: String::new() }
    }
}

impl Settings {
    pub fn load(storage: &dyn Storage) -> Result<Self, StorageError> {
        let Some(json) = storage.load("mqtt")? else { return Ok(Self::default()) };
        let mut settings: Self = serde_json::from_slice(&json).map_err(|_| StorageError)?;
        // Without its own certificate the connection is refused at worst, so the rest stays usable.
        let ca = storage.load("mqtt_ca").ok().flatten().unwrap_or_default();
        settings.ca = String::from_utf8(ca).unwrap_or_default();
        Ok(settings)
    }

    pub fn save(&self, storage: &dyn Storage) -> Result<(), StorageError> {
        storage.save("mqtt", &serde_json::to_vec(self).map_err(|_| StorageError)?)?;
        storage.save("mqtt_ca", self.ca.as_bytes())
    }

    /// Applies what the user sent; the error is a message for the user.
    pub fn changed(&self, input: &Map<String, Value>) -> Result<Self, &'static str> {
        let flag = |name: &str, old: bool| input.get(name).and_then(Value::as_bool).unwrap_or(old);
        let text = |name: &str, old: &str| input.get(name).and_then(Value::as_str).unwrap_or(old).to_owned();
        let port = match input.get("port") {
            None => self.port,
            Some(p) => p.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|&p| p > 0).ok_or("Der Port liegt zwischen 1 und 65535.")?,
        };
        let mut new = Self {
            enabled: flag("enabled", self.enabled),
            tls: flag("tls", self.tls),
            host: text("host", &self.host),
            port,
            user: text("user", &self.user),
            password: text("password", &self.password),
            ca: text("ca", &self.ca),
        };
        if new.enabled && new.host.is_empty() {
            return Err("Trag bitte die Adresse des Servers ein.");
        }
        if new.host.len() > 200 || new.host.contains(|c: char| c.is_whitespace() || c.is_control() || "/:".contains(c)) {
            return Err("Bei der Adresse genügt der Name oder die IP, ohne http:// und Port.");
        }
        if new.user.len() > 200 || new.password.len() > 200 {
            return Err("Benutzername oder Passwort ist zu lang.");
        }
        if !new.ca.is_empty() && (new.ca.len() > MAX_CA || !new.ca.contains("-----BEGIN CERTIFICATE-----") || new.ca.contains('\0')) {
            return Err("Das Zertifikat muss mit -----BEGIN CERTIFICATE----- beginnen und darf höchstens 3900 Zeichen lang sein.");
        }
        if new.user.chars().chain(new.password.chars()).any(|c| c < ' ') {
            return Err("Benutzername und Passwort dürfen keine Steuerzeichen enthalten.");
        }
        if new.user.is_empty() {
            new.password.clear();
        }
        // Otherwise the stored password could be sent to any server.
        let moved = (&new.host, new.port, new.tls, &new.ca) != (&self.host, self.port, self.tls, &self.ca);
        if moved && !new.password.is_empty() && !input.get("password").is_some_and(Value::is_string) {
            return Err("Gib das MQTT-Passwort bitte noch einmal ein, weil sich Server, Verschlüsselung oder Zertifikat geändert haben.");
        }
        Ok(new)
    }
}

/// What the connection, the sender and the web page tell each other.
#[derive(Default)]
pub struct Link {
    pub connected: AtomicBool,
    /// Just connected: everything has to be sent again.
    pub fresh: AtomicBool,
    /// The settings were changed.
    pub restart: AtomicBool,
    /// For people, in German; empty when all is well.
    pub problem: Mutex<&'static str>,
}

pub enum Failure {
    /// Name or password refused.
    Refused,
    Certificate,
    Encryption,
    Unreachable,
    /// The settings cannot be used at all.
    Settings,
}

impl Link {
    pub fn on_connected(&self) {
        *crate::lock(&self.problem) = "";
        self.fresh.store(true, Relaxed);
        self.connected.store(true, Relaxed);
    }

    pub fn on_disconnected(&self) {
        self.connected.store(false, Relaxed);
    }

    pub fn on_failure(&self, failure: Failure) {
        *crate::lock(&self.problem) = match failure {
            Failure::Refused => "Der Server lehnt Benutzername oder Passwort ab.",
            Failure::Certificate => "Das Zertifikat passt nicht zum Server oder zur Adresse.",
            Failure::Encryption => "Die verschlüsselte Verbindung kommt nicht zustande. Stimmen Port und Zertifikat?",
            Failure::Unreachable => "Der Server ist nicht erreichbar.",
            Failure::Settings => "Die Angaben sind nicht verwendbar.",
        };
    }

    /// Forgets the old connection before a new one starts.
    pub fn reset(&self) {
        self.on_disconnected();
        self.fresh.store(false, Relaxed);
        *crate::lock(&self.problem) = "";
    }
}
