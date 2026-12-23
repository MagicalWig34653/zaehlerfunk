//! The REST API. Works on plain requests and answers, so it needs neither a network nor the board.
use std::{
    net::IpAddr,
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
};

use serde::de::{Deserialize, Deserializer, Error, MapAccess, Visitor};
use serde_json::{Map, Value, json};

use crate::{
    auth::{Auth, Random, Refusal},
    lock,
    meters::{ChangeError, Meters},
    mqtt::{Link, Settings},
    storage::{Storage, StorageError},
};

/// Longer request bodies are not even read.
pub const MAX_BODY: usize = 8192;
const MAX_LOGIN_BODY: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

pub struct Request<'a> {
    pub method: Method,
    /// Path with or without a query.
    pub uri: &'a str,
    pub address: IpAddr,
    pub host: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub cookie: Option<&'a str>,
    pub authorization: Option<&'a str>,
    /// `None` when it was too long or did not arrive in time.
    pub body: Option<&'a [u8]>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Content {
    /// The web page.
    Page,
    Json(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub content: Content,
    /// Value for `Set-Cookie`.
    pub cookie: Option<String>,
}

/// Shared by the receiver, the web page and the MQTT sender. No lock is held while sending anything.
pub struct Shared {
    pub meters: Mutex<Meters>,
    pub settings: Mutex<Settings>,
    pub link: Link,
}

impl Shared {
    pub fn load(storage: Arc<dyn Storage>) -> Result<Self, StorageError> {
        // Unreadable MQTT settings must not keep the gateway from starting; they can be entered again.
        let settings = Settings::load(&*storage).unwrap_or_default();
        Ok(Self { meters: Mutex::new(Meters::load(storage)?), settings: Mutex::new(settings), link: Link::default() })
    }
}

/// A request body: one flat object. Refusing nested values while reading keeps strangers from using up
/// the stack or the memory.
struct Input(Map<String, Value>);
struct Scalar(Value);

const MAX_FIELDS: usize = 16;

impl<'de> Deserialize<'de> for Input {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Input;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Input, A::Error> {
                let mut map = Map::new();
                while let Some((name, Scalar(value))) = fields.next_entry()? {
                    map.insert(name, value);
                    if map.len() > MAX_FIELDS {
                        return Err(A::Error::custom("too many fields"));
                    }
                }
                Ok(Input(map))
            }
        }
        d.deserialize_map(Fields)
    }
}

impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Simple;
        impl Visitor<'_> for Simple {
            type Value = Scalar;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("text, a number, true, false or null")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Scalar, E> {
                Ok(Scalar(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Scalar, E> {
                Ok(Scalar(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Scalar, E> {
                Ok(Scalar(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Scalar, E> {
                Ok(Scalar(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Scalar, E> {
                Ok(Scalar(v.into()))
            }
            fn visit_unit<E>(self) -> Result<Scalar, E> {
                Ok(Scalar(Value::Null))
            }
        }
        d.deserialize_any(Simple)
    }
}

pub struct Api {
    shared: Arc<Shared>,
    storage: Arc<dyn Storage>,
    auth: Auth,
}

fn ok(content: Value) -> Response {
    Response { status: 200, content: Content::Json(content.to_string()), cookie: None }
}

fn fail(status: u16, message: &str) -> Response {
    Response { status, ..ok(json!({ "error": message })) }
}

fn not_found() -> Response {
    fail(404, "Diese Seite gibt es nicht.")
}

fn not_saved() -> Response {
    fail(500, "Das ließ sich nicht speichern.")
}

/// Other names mean that a foreign website points its own address at this device (DNS rebinding).
fn known_host(host: Option<&str>) -> bool {
    let Some(host) = host else { return false };
    if host.starts_with('[') {
        return true;
    }
    let name = host.split(':').next().unwrap_or_default().to_ascii_lowercase();
    let is_address = !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    is_address || matches!(name.strip_prefix("zaehlerfunk"), Some("" | ".local" | ".fritz.box" | ".lan"))
}

fn session(cookie: Option<&str>) -> Option<&str> {
    cookie?.split(';').find_map(|c| c.trim().strip_prefix("session=")).filter(|t| !t.is_empty())
}

impl Api {
    pub fn new(shared: Arc<Shared>, storage: Arc<dyn Storage>, random: Random) -> Self {
        Self { shared, auth: Auth::load(storage.clone(), random), storage }
    }

    /// Whether a password still has to be chosen.
    pub fn is_new(&self) -> bool {
        self.auth.is_new()
    }

    pub fn handle(&mut self, request: &Request, now_ms: u64) -> Response {
        let path = request.uri.split('?').next().unwrap_or_default();
        if request.method == Method::Get && path == "/" {
            return Response { status: 200, content: Content::Page, cookie: None };
        }
        if !known_host(request.host) {
            return fail(403, "Bitte öffne das Gerät über zaehlerfunk.local oder seine IP-Adresse.");
        }
        match request.method {
            Method::Get => self.get(path, request, now_ms),
            Method::Post => self.post(path, request, now_ms),
        }
    }

    fn is_allowed(&mut self, r: &Request, now_ms: u64) -> bool {
        self.auth.is_allowed(session(r.cookie), r.authorization, r.address, now_ms)
    }

    fn get(&mut self, path: &str, request: &Request, now_ms: u64) -> Response {
        let allowed = self.is_allowed(request, now_ms);
        match path {
            "/api/session" => ok(json!({ "setup": self.auth.is_new(), "login": allowed })),
            _ if !allowed => fail(401, "Bitte melde dich an."),
            "/api/meters" => Response { content: Content::Json(lock(&self.shared.meters).to_json(now_ms)), ..ok(Value::Null) },
            "/api/mqtt" => {
                let (s, link) = (lock(&self.shared.settings).clone(), &self.shared.link);
                // Right after a change the state still belongs to the old connection.
                let current = !link.restart.load(Relaxed);
                let problem = if current { *lock(&link.problem) } else { "" };
                ok(json!({
                    "enabled": s.enabled, "host": s.host, "port": s.port, "tls": s.tls, "user": s.user,
                    "has_password": !s.password.is_empty(), "ca": s.ca,
                    "connected": current && link.connected.load(Relaxed), "problem": problem,
                }))
            }
            _ => not_found(),
        }
    }

    fn post(&mut self, path: &str, request: &Request, now_ms: u64) -> Response {
        // Browsers cannot send this type across sites without asking first.
        if !request.content_type.is_some_and(|t| t.starts_with("application/json")) {
            return fail(415, "Die Anfrage muss JSON sein.");
        }
        let open = matches!(path, "/api/setup" | "/api/login");
        if !open && !self.is_allowed(request, now_ms) {
            return fail(401, "Bitte melde dich an.");
        }
        let limit = if open { MAX_LOGIN_BODY } else { MAX_BODY };
        let Some(body) = request.body.filter(|b| !b.is_empty() && b.len() <= limit) else {
            return fail(400, "Die Anfrage ist leer oder zu lang.");
        };
        let Ok(Input(input)) = serde_json::from_slice(body) else {
            return fail(400, "Die Anfrage ist kein gültiges JSON.");
        };
        let password = input.get("password").and_then(Value::as_str).unwrap_or_default();
        match path {
            "/api/setup" | "/api/login" if self.auth.is_unreadable() => {
                fail(503, "Der Speicher ist gestört. Bitte starte das Gerät neu. Hilft das nicht, muss es über USB zurückgesetzt werden.")
            }
            "/api/setup" if !self.auth.is_new() => fail(409, "Es gibt schon ein Passwort."),
            "/api/setup" => self.set_password(password, now_ms),
            "/api/login" if password.len() > 100 => fail(401, "Das Passwort stimmt nicht."),
            "/api/login" => match self.auth.check_password(request.address, password, now_ms) {
                Ok(()) => self.log_in(now_ms),
                Err(refusal) => refused(refusal, 401, "Das Passwort stimmt nicht."),
            },
            "/api/logout" => {
                self.auth.end_session(session(request.cookie).unwrap_or_default());
                ok(json!({}))
            }
            "/api/password" => {
                let old = input.get("old").and_then(Value::as_str).unwrap_or_default();
                match self.auth.check_password(request.address, old, now_ms) {
                    Ok(()) => self.set_password(password, now_ms),
                    Err(refusal) => refused(refusal, 403, "Das bisherige Passwort stimmt nicht."),
                }
            }
            "/api/mqtt" => self.change_mqtt(&input),
            _ => match path.strip_prefix("/api/meters/") {
                Some(id) => self.change_meter(id, &input),
                None => not_found(),
            },
        }
    }

    fn log_in(&mut self, now_ms: u64) -> Response {
        let cookie = format!("session={}; Path=/; HttpOnly; SameSite=Strict", self.auth.new_session(now_ms));
        Response { cookie: Some(cookie), ..ok(json!({})) }
    }

    fn set_password(&mut self, password: &str, now_ms: u64) -> Response {
        if !(8..=100).contains(&password.len()) {
            return fail(400, "Das Passwort braucht 8 bis 100 Zeichen.");
        }
        match self.auth.set_password(password) {
            Ok(()) => self.log_in(now_ms),
            Err(StorageError) => fail(500, "Das Passwort ließ sich nicht speichern."),
        }
    }

    fn change_meter(&mut self, id: &str, input: &Map<String, Value>) -> Response {
        match lock(&self.shared.meters).change(id, input) {
            Ok(()) => ok(json!({})),
            Err(ChangeError::BadId) => fail(400, "Die Zählernummer hat 8 Stellen."),
            Err(ChangeError::BadKey) => fail(400, "Der Schlüssel hat 32 Zeichen aus 0–9 und A–F."),
            Err(ChangeError::Full) => fail(507, "Es sind schon zu viele Zähler gespeichert."),
            Err(ChangeError::Storage) => not_saved(),
        }
    }

    fn change_mqtt(&mut self, input: &Map<String, Value>) -> Response {
        let mut settings = lock(&self.shared.settings);
        let new = match settings.changed(input) {
            Ok(new) => new,
            Err(message) => return fail(400, message),
        };
        if new.save(&*self.storage).is_err() {
            return not_saved();
        }
        *settings = new;
        self.shared.link.restart.store(true, Relaxed);
        ok(json!({}))
    }
}

fn refused(refusal: Refusal, status: u16, message: &str) -> Response {
    match refusal {
        Refusal::Wrong => fail(status, message),
        Refusal::Locked => fail(429, "Zu viele Versuche. Warte bitte 30 Sekunden."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::MemoryStorage;
    use base64::{Engine, prelude::BASE64_STANDARD};
    use std::sync::atomic::AtomicU8;

    const PASSWORD: &str = "nur-ein-test";

    struct Device {
        api: Api,
        storage: Arc<MemoryStorage>,
        cookie: Option<String>,
        address: IpAddr,
        now: u64,
    }

    fn start(storage: Arc<MemoryStorage>) -> Device {
        let next = AtomicU8::new(1);
        let random = Box::new(move |out: &mut [u8]| out.fill_with(|| next.fetch_add(1, Relaxed)));
        let shared = Arc::new(Shared::load(storage.clone()).unwrap());
        Device { api: Api::new(shared, storage.clone(), random), storage, cookie: None, address: [192, 0, 2, 1].into(), now: 1000 }
    }

    impl Device {
        fn send<'a>(&mut self, change: impl FnOnce(&mut Request<'a>)) -> (u16, Value) {
            let cookie: Option<&'static str> = self.cookie.clone().map(|c| &*c.leak());
            let mut request = Request {
                method: Method::Get,
                uri: "/api/session",
                address: self.address,
                host: Some("zaehlerfunk.local"),
                content_type: Some("application/json"),
                cookie,
                authorization: None,
                body: Some(b""),
            };
            change(&mut request);
            let r = self.api.handle(&request, self.now);
            if let Some(c) = &r.cookie {
                assert!(c.ends_with("; Path=/; HttpOnly; SameSite=Strict"));
                self.cookie = c.split(';').next().map(|s| format!("other=1; {s}"));
            }
            let Content::Json(text) = r.content else { return (r.status, Value::Null) };
            (r.status, serde_json::from_str(&text).unwrap())
        }

        fn get(&mut self, uri: &str) -> (u16, Value) {
            self.send(|r| r.uri = uri)
        }

        fn post(&mut self, uri: &str, body: Value) -> (u16, Value) {
            let body = body.to_string();
            self.send(|r| (r.method, r.uri, r.body) = (Method::Post, uri, Some(body.as_bytes())))
        }
    }

    fn set_up() -> Device {
        let mut d = start(Arc::default());
        assert_eq!(d.post("/api/setup", json!({ "password": PASSWORD })).0, 200);
        d
    }

    #[test]
    fn password_record_keeps_its_format() {
        // Computed with Python: hashlib.pbkdf2_hmac("sha256", b"nur-ein-test", b"0102...10", 5000)
        let d = set_up();
        let salt = "0102030405060708090A0B0C0D0E0F10";
        assert_eq!(
            d.storage.load("password").unwrap().unwrap(),
            format!("{salt}{}", include_str!("../tests/password_hash.txt").trim()).into_bytes()
        );
    }

    #[test]
    fn first_start_login_and_logout() {
        let mut d = start(Arc::default());
        assert_eq!(d.get("/api/session").1, json!({ "setup": true, "login": false }));
        assert_eq!(d.get("/api/meters").0, 401);
        assert_eq!(d.post("/api/login", json!({ "password": "" })).0, 401);
        assert_eq!(d.post("/api/setup", json!({ "password": "kurz" })).0, 400);
        assert_eq!(d.post("/api/setup", json!({ "password": PASSWORD })).0, 200);
        assert_eq!(d.get("/api/session").1, json!({ "setup": false, "login": true }));
        assert_eq!(d.post("/api/setup", json!({ "password": "ein-anderes" })).0, 409);
        assert_eq!(d.post("/api/logout", json!({})).0, 200);
        assert_eq!(d.get("/api/meters").0, 401);

        let mut d = start(d.storage.clone());
        assert_eq!(d.post("/api/login", json!({ "password": "falsch" })).0, 401);
        assert_eq!(d.post("/api/login", json!({ "password": PASSWORD })).0, 200);
        assert_eq!(d.get("/api/meters"), (200, json!({ "uptime": 1, "meters": [] })));
        assert_eq!(d.get("/api/other").0, 404);
        assert_eq!(d.post("/api/other", json!({})).0, 404);
        d.now += 13 * 3600 * 1000;
        assert_eq!(d.get("/api/meters").0, 401, "session is over after twelve hours");
    }

    #[test]
    fn changing_the_password_ends_other_sessions() {
        let mut d = set_up();
        let other = d.cookie.clone();
        assert_eq!(d.post("/api/password", json!({ "old": "falsch", "password": "neues-passwort" })).0, 403);
        assert_eq!(d.post("/api/password", json!({ "old": PASSWORD, "password": "neu" })).0, 400);
        assert_eq!(d.post("/api/password", json!({ "old": PASSWORD, "password": "neues-passwort" })).0, 200);
        assert_eq!(d.get("/api/meters").0, 200);
        d.cookie = other;
        assert_eq!(d.get("/api/meters").0, 401);
    }

    #[test]
    fn guessing_locks_one_address_only() {
        let mut d = set_up();
        d.cookie = None;
        let wrong = json!({ "password": "falsch-falsch" });
        for _ in 0..4 {
            assert_eq!(d.post("/api/login", wrong.clone()).0, 401);
        }
        assert_eq!(d.post("/api/login", wrong).0, 429);
        assert_eq!(d.post("/api/login", json!({ "password": PASSWORD })).0, 429);
        d.address = [192, 0, 2, 2].into();
        assert_eq!(d.post("/api/login", json!({ "password": PASSWORD })).0, 200);
        (d.address, d.cookie) = ([192, 0, 2, 1].into(), None);
        d.now += 30_001;
        assert_eq!(d.post("/api/login", json!({ "password": PASSWORD })).0, 200);
    }

    #[test]
    fn only_four_sessions_at_a_time() {
        let mut d = set_up();
        let first = d.cookie.clone();
        for _ in 0..3 {
            d.post("/api/login", json!({ "password": PASSWORD }));
        }
        let last = std::mem::replace(&mut d.cookie, first);
        assert_eq!(d.get("/api/meters").0, 200);
        d.post("/api/login", json!({ "password": PASSWORD }));
        assert_eq!(d.post("/api/logout", json!({})).0, 200);
        d.cookie = last;
        assert_eq!(d.get("/api/meters").0, 200, "logging out ends only the own session");
    }

    #[test]
    fn scripts_can_send_the_password_directly() {
        let mut d = set_up();
        d.cookie = None;
        for (pair, status) in [("admin:nur-ein-test", 200), ("admin:falsch", 401), ("root:nur-ein-test", 401)] {
            let header = format!("Basic {}", BASE64_STANDARD.encode(pair));
            assert_eq!(d.send(|r| (r.uri, r.authorization) = ("/api/meters", Some(header.as_str()))).0, status, "{pair}");
        }
        assert_eq!(d.send(|r| (r.uri, r.authorization) = ("/api/meters", Some("Basic %%%"))).0, 401);
    }

    #[test]
    fn foreign_names_and_types_are_refused() {
        let mut d = set_up();
        for (host, status) in [
            (Some("zaehlerfunk"), 200),
            (Some("ZAEHLERFUNK.local:80"), 200),
            (Some("zaehlerfunk.fritz.box"), 200),
            (Some("192.168.0.9"), 200),
            (Some("[fe80::1]"), 200),
            (Some("evil.example"), 403),
            (Some("zaehlerfunk.evil.example"), 403),
            (Some("1.2.3.4.evil.example"), 403),
            (Some(""), 403),
            (None, 403),
        ] {
            assert_eq!(d.send(|r| (r.uri, r.host) = ("/api/meters", host)).0, status, "{host:?}");
        }
        for kind in [None, Some("text/plain"), Some("application/x-www-form-urlencoded")] {
            assert_eq!(
                d.send(|r| (r.method, r.uri, r.content_type, r.body) = (Method::Post, "/api/logout", kind, Some(&b"{}"[..]))).0,
                415
            );
        }
    }

    #[test]
    fn bad_bodies() {
        let mut d = set_up();
        for body in [None, Some(&b""[..]), Some(b"[]"), Some(b"{"), Some(b"\xFF")] {
            assert_eq!(d.send(|r| (r.method, r.uri, r.body) = (Method::Post, "/api/mqtt", body)).0, 400);
        }
        let deep = "[".repeat(8000);
        assert_eq!(d.send(|r| (r.method, r.uri, r.body) = (Method::Post, "/api/mqtt", Some(deep.as_bytes()))).0, 400);
        for value in ["[".repeat(400), "{\"a\":".repeat(150), "[{\"\":0}]".into()] {
            let body = format!("{{\"password\":{value}}}");
            assert_eq!(d.send(|r| (r.method, r.uri, r.body) = (Method::Post, "/api/login", Some(body.as_bytes()))).0, 400);
        }
        let many: Map<String, Value> = (0..17).map(|i| (i.to_string(), Value::Null)).collect();
        assert_eq!(d.post("/api/login", many.into()).0, 400);
        assert_eq!(d.post("/api/login", json!({ "password": "x".repeat(2000) })).0, 400);
        assert_eq!(d.post("/api/login", json!({ "password": "x".repeat(200) })).0, 401);
    }

    #[test]
    fn storage_fault_does_not_look_like_a_new_device() {
        let storage = Arc::new(MemoryStorage::default());
        storage.save("password", b"damaged").unwrap();
        let mut d = start(storage);
        assert_eq!(d.get("/api/session").1["setup"], false);
        assert_eq!(d.post("/api/setup", json!({ "password": PASSWORD })).0, 503);
        for name in ["m99999901", "mqtt"] {
            let storage = Arc::new(MemoryStorage::default());
            storage.save(name, b"left over").unwrap();
            let random = Box::new(|_: &mut [u8]| ());
            assert!(crate::auth::Auth::load(storage, random).is_unreadable(), "{name} without a password");
        }
        let mut d = set_up();
        d.storage.broken.store(true, Relaxed);
        assert_eq!(d.post("/api/mqtt", json!({ "host": "server" })).0, 500);
        assert_eq!(d.post("/api/meters/99999901", json!({ "own": true })).0, 500);
        assert_eq!(d.get("/api/mqtt").1["host"], "");
    }

    #[test]
    fn meters() {
        let mut d = set_up();
        assert_eq!(d.post("/api/meters/1", json!({})).0, 400);
        assert_eq!(d.post("/api/meters/99999901", json!({ "key": "12" })).0, 400);
        assert_eq!(d.post("/api/meters/99999901", json!({ "key": "AB".repeat(16), "name": "Bad" })).0, 200);
        let text = d.get("/api/meters").1;
        assert_eq!((&text["meters"][0]["key"], &text["meters"][0]["name"]), (&json!("waiting"), &json!("Bad")));
        assert!(!text.to_string().contains("ABAB"), "keys never leave the device");
    }

    #[test]
    fn mqtt_settings() {
        let mut d = set_up();
        let change = |d: &mut Device, v| d.post("/api/mqtt", v).0;
        assert_eq!(change(&mut d, json!({ "enabled": true })), 400, "no server");
        for bad in [
            json!({"host":"http://x"}),
            json!({"host":"a b"}),
            json!({"port":0}),
            json!({"port":70000}),
            json!({"port":-1}),
            json!({"port":"x"}),
            json!({"user":"a\nb"}),
            json!({"ca":"x"}),
            json!({"password":"x".repeat(201)}),
        ] {
            assert_eq!(change(&mut d, bad.clone()), 400, "{bad}");
        }
        assert_eq!(change(&mut d, json!({"enabled":true,"host":"server.lan","user":"u","password":"geheim"})), 200);
        assert!(d.api.shared.link.restart.load(Relaxed));
        let shown = d.get("/api/mqtt").1;
        assert_eq!(
            (&shown["has_password"], &shown["port"], &shown["tls"], &shown["connected"]),
            (&json!(true), &json!(8883), &json!(true), &json!(false))
        );
        assert!(!shown.to_string().contains("geheim"));
        for moved in [json!({"host":"other.lan"}), json!({"port":1883}), json!({"tls":false}), json!({"ca":"-----BEGIN CERTIFICATE-----"})]
        {
            assert_eq!(change(&mut d, moved), 400, "the password has to be entered again");
        }
        assert_eq!(change(&mut d, json!({"enabled":false})), 200);
        let stored = Settings::load(&*d.storage).unwrap();
        assert!((stored.host.as_str(), stored.password.as_str(), stored.enabled) == ("server.lan", "geheim", false));
        assert_eq!(change(&mut d, json!({"user":""})), 200);
        assert_eq!(d.get("/api/mqtt").1["has_password"], false);
    }

    #[test]
    fn stored_settings_stay_readable() {
        let s = MemoryStorage::default();
        s.save("mqtt", br#"{"enabled":true,"tls":false,"host":"h","port":1883,"user":"u","password":"p"}"#).unwrap();
        s.save("mqtt_ca", b"pem").unwrap();
        let m = Settings::load(&s).unwrap();
        assert!(m.enabled && !m.tls && m.port == 1883 && (m.host + &m.user + &m.password + &m.ca) == "huppem");
    }
}
