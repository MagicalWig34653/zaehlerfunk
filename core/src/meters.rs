//! The devices that were heard, their keys and their latest values.
use std::{collections::BTreeMap, sync::Arc};

use serde_json::{Map, Value, json};

use crate::{
    decode::{DecodeError, Header, Key, Sender, Values, decode},
    home_assistant::{self, Batch, Step},
    number, parse_hex,
    storage::{Storage, StorageError},
};

const MAX_METERS: usize = 64;
const MAX_NAME: usize = 40;
/// A doubtful telegram is believed after so many of them that agree, spread over this time. The real
/// meter reports more often and every telegram of it that fits starts the count again.
const BELIEVE_AFTER: u8 = 3;
const BELIEVE_AFTER_MS: u64 = 5 * 60 * 1000;

/// Telegrams that decrypt but do not fit: a jump of the counter or another sender address.
#[derive(Clone)]
struct Doubt {
    since_ms: u64,
    count: u8,
    sender: Sender,
    values: Values,
}

#[derive(Clone, Default)]
pub struct Meter {
    pub header: Header,
    pub name: String,
    pub own: bool,
    pub key: Option<Key>,
    pub count: u32,
    pub last_ms: u64,
    pub rssi: i16,
    /// One telegram per layout is kept, so a new key can be checked at once.
    telegrams: Vec<Vec<u8>>,
    /// Sender of the telegrams that decoded, per layout.
    senders: BTreeMap<u8, Sender>,
    doubt: Option<Doubt>,
    /// `None` until a telegram was tried with the key.
    pub result: Option<Result<(), DecodeError>>,
    pub values: Values,
    /// New values wait for MQTT.
    publish: bool,
    /// Home Assistant knows this meter on the current connection.
    announced: bool,
    /// Home Assistant shall remove this meter.
    forget: bool,
}

impl Meter {
    fn is_ok(&self) -> bool {
        self.result == Some(Ok(()))
    }

    fn wanted(&self) -> bool {
        self.own && self.key.is_some()
    }

    /// Own flag, type, version, maker (3), key flag, key (16), name. Empty when there is nothing to keep.
    fn to_record(&self) -> Vec<u8> {
        if !self.own && self.key.is_none() && self.name.is_empty() {
            return Vec::new();
        }
        let flag = |on| if on { b'1' } else { b'0' };
        let maker = if self.header.manufacturer.len() == 3 { &self.header.manufacturer } else { "???" };
        let mut r = vec![flag(self.own), self.header.kind, self.header.version];
        r.extend(maker.as_bytes());
        r.push(flag(self.key.is_some()));
        r.extend(self.key.unwrap_or_default());
        r.extend(self.name.as_bytes());
        r
    }

    fn from_record(id: &str, record: &[u8]) -> Option<Self> {
        let (head, name) = record.split_at_checked(23)?;
        let maker = head[3..6].iter().all(u8::is_ascii_uppercase).then(|| String::from_utf8_lossy(&head[3..6]).into_owned());
        Some(Self {
            header: Header { id: id.into(), manufacturer: maker.unwrap_or_default(), version: head[2], kind: head[1], ci: 0 },
            name: String::from_utf8_lossy(name).into_owned(),
            own: head[0] == b'1',
            key: if head[6] == b'1' { head[7..23].try_into().ok() } else { None },
            ..Self::default()
        })
    }

    /// Tries a new key with the telegrams heard so far.
    fn decode_all(&mut self) {
        (self.result, self.doubt, self.values) = (None, None, Values::default());
        self.senders.clear();
        let Some(key) = self.key else { return };
        for telegram in &self.telegrams {
            let result = decode(telegram, &key).map(|(values, sender)| {
                self.values.merge(values);
                self.senders.insert(telegram[10], sender);
            });
            self.result = match (self.result, result) {
                (Some(Ok(())), _) | (_, Ok(())) => Some(Ok(())),
                (Some(Err(DecodeError::WrongKey)), _) => self.result,
                (_, r) => Some(r),
            };
        }
        self.publish = self.is_ok();
    }

    /// Whether these values can be used. Encryption alone does not prove it: old telegrams can be sent
    /// again, and a changed sender address changes the decrypted digits.
    fn believes(&mut self, ci: u8, values: &Values, sender: Sender, now_ms: u64) -> bool {
        if self.senders.get(&ci).is_none_or(|s| *s == sender) && values.plausible_after(&self.values) {
            self.doubt = None;
            return true;
        }
        let doubt = match &mut self.doubt {
            Some(d) if d.sender == sender && values.plausible_after(&d.values) => d,
            other => other.insert(Doubt { since_ms: now_ms, count: 0, sender, values: Values::default() }),
        };
        doubt.values = values.clone();
        doubt.count = doubt.count.saturating_add(1);
        if doubt.count < BELIEVE_AFTER || now_ms.saturating_sub(doubt.since_ms) < BELIEVE_AFTER_MS {
            return false;
        }
        self.doubt = None;
        self.values = Values::default();
        true
    }

    fn to_json(&self, id: &str, now_ms: u64) -> Value {
        let mut o = json!({
            "id": id, "name": self.name, "kind": self.header.kind_name(), "maker": self.header.maker_name(),
            "own": self.own, "count": self.count,
            "key": match (self.key, self.result) {
                (None, _) => "none",
                (_, None) => "waiting",
                (_, Some(Ok(()))) => "ok",
                (_, Some(Err(DecodeError::WrongKey))) => "wrong",
                (_, Some(Err(DecodeError::Unsupported))) => "unsupported",
            },
        });
        if self.count > 0 {
            o["age"] = (now_ms.saturating_sub(self.last_ms) / 1000).into();
            o["signal"] = self.rssi.into();
        }
        if self.is_ok() {
            let v = &self.values;
            let mut d = json!({ "unit": v.unit() });
            if let Some(total) = v.total {
                d["total"] = number(total);
            }
            if let Some(month) = &v.month {
                d["month"] = number(month.value);
                d["month_date"] = month.date.as_str().into();
            }
            if let Some(flow) = v.flow {
                d["flow"] = number(flow);
            }
            if v.status.is_some() {
                d["state"] = v.state().into();
            }
            if let Some(time) = &v.meter_time {
                d["meter_time"] = time.as_str().into();
            }
            o["values"] = d;
        }
        o
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ChangeError {
    BadId,
    BadKey,
    Full,
    Storage,
}

pub struct Meters {
    storage: Arc<dyn Storage>,
    list: BTreeMap<String, Meter>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
}

impl Meters {
    pub fn load(storage: Arc<dyn Storage>) -> Result<Self, StorageError> {
        let mut list = BTreeMap::new();
        for name in storage.names()? {
            let Some(id) = name.strip_prefix('m').filter(|id| valid_id(id)) else { continue };
            // One damaged entry must not hide the others.
            if let Some(meter) = storage.load(&name).ok().flatten().and_then(|r| Meter::from_record(id, &r)) {
                list.insert(id.to_owned(), meter);
            }
        }
        Ok(Self { storage, list })
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&Meter> {
        self.list.get(id)
    }

    /// Makes room by dropping the unknown device that has been silent the longest.
    fn make_room(&mut self, id: &str) -> bool {
        if self.list.contains_key(id) || self.list.len() < MAX_METERS {
            return true;
        }
        let unknown = |m: &Meter| !m.own && m.key.is_none() && m.name.is_empty() && !m.forget;
        let oldest = self.list.iter().filter(|(_, m)| unknown(m)).min_by_key(|(_, m)| m.last_ms).map(|(id, _)| id.clone());
        oldest.is_some_and(|id| self.list.remove(&id).is_some())
    }

    pub fn on_telegram(&mut self, frame: &[u8], rssi: i16, now_ms: u64) {
        let Some(header) = Header::parse(frame) else { return };
        if !self.make_room(&header.id) {
            return;
        }
        let kinds = if self.list.len() > MAX_METERS / 2 { 1 } else { 3 }; // saves memory among many devices
        let m = self.list.entry(header.id.clone()).or_default();
        let decoded = m.key.map(|key| decode(frame, &key));
        // Numbers can be forged: once a meter has decoded, only telegrams that decode may change it.
        if m.is_ok() && !matches!(decoded, Some(Ok(_))) {
            return;
        }
        // Doubtful telegrams change nothing.
        if let Some(Ok((values, sender))) = &decoded
            && !m.believes(header.ci, values, *sender, now_ms)
        {
            return;
        }
        let ci = header.ci;
        let changed = m.header.kind != header.kind || m.header.manufacturer != header.manufacturer;
        m.header = header;
        if m.count == 0 && changed && (m.own || m.key.is_some()) {
            // Added by hand before it was heard. If saving fails, only the kind is unknown after a restart.
            let _ = self.storage.save(&format!("m{}", m.header.id), &m.to_record());
        }
        m.count = m.count.saturating_add(1);
        (m.last_ms, m.rssi) = (now_ms, rssi);
        match m.telegrams.iter().position(|t| t.get(10) == frame.get(10)) {
            Some(same_layout) => m.telegrams[same_layout] = frame.to_vec(),
            None if m.telegrams.len() < kinds => m.telegrams.push(frame.to_vec()),
            None => {}
        }
        match decoded {
            None => {}
            Some(Ok((values, sender))) => {
                m.values.merge(values);
                m.senders.insert(ci, sender);
                m.publish = true;
                m.result = Some(Ok(()));
            }
            Some(Err(e)) => {
                m.result.get_or_insert(Err(e));
            }
        }
    }

    /// Changes name, own flag or key as sent by the user.
    pub fn change(&mut self, id: &str, input: &Map<String, Value>) -> Result<(), ChangeError> {
        if !valid_id(id) {
            return Err(ChangeError::BadId);
        }
        let key = match input.get("key").and_then(Value::as_str) {
            None => None,
            Some("") => Some(None),
            Some(text) => Some(Some(parse_hex(text).and_then(|k| Key::try_from(k).ok()).ok_or(ChangeError::BadKey)?)),
        };
        if !self.make_room(id) {
            return Err(ChangeError::Full);
        }
        let old = self.list.get(id);
        let mut next = old.cloned().unwrap_or_default();
        let published = next.wanted();
        next.header.id = id.into();
        if let Some(name) = input.get("name").and_then(Value::as_str) {
            next.name = name[..name.floor_char_boundary(MAX_NAME)].to_owned();
        }
        if let Some(own) = input.get("own").and_then(Value::as_bool) {
            next.own = own;
        }
        if let Some(key) = key {
            next.key = key;
            next.own |= key.is_some();
            next.decode_all();
        }
        self.storage.save(&format!("m{id}"), &next.to_record()).map_err(|_| ChangeError::Storage)?;
        if next.wanted() {
            next.forget = false;
            next.announced = false; // sends a changed name as well
            next.publish = next.is_ok();
        } else if published {
            next.forget = true;
        }
        self.list.insert(id.into(), next);
        Ok(())
    }

    pub fn to_json(&self, now_ms: u64) -> String {
        // One meter after the other: a tree of all of them would need many times the memory of the text.
        let mut out = format!("{{\"uptime\":{},\"meters\":[", now_ms / 1000);
        out.reserve(self.list.len() * 200);
        for (i, (id, m)) in self.list.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out += &m.to_json(id, now_ms).to_string();
        }
        out + "]}"
    }

    /// After a new connection: tells that the gateway is there and sends everything again. If sending
    /// fails, the caller has to start over once more.
    pub fn start_over(&mut self) -> Batch {
        for m in self.list.values_mut() {
            m.announced = false;
            m.publish = m.is_ok();
        }
        Batch { id: String::new(), step: Step::Online, messages: vec![home_assistant::online()] }
    }

    /// What is due for one meter.
    pub fn next_batch(&mut self) -> Option<Batch> {
        self.list.iter_mut().find_map(|(id, m)| {
            let (step, messages) = if m.forget {
                (m.forget, m.announced) = (false, false);
                (Step::Forget, home_assistant::withdraw(id))
            } else if !m.publish || !m.wanted() {
                return None;
            } else if m.announced {
                m.publish = false;
                (Step::Values, vec![home_assistant::values(id, m)])
            } else {
                m.announced = true;
                (Step::Announce, home_assistant::announce(id, m))
            };
            Some(Batch { id: id.clone(), step, messages })
        })
    }

    /// The batch could not be sent and is due again.
    pub fn give_back(&mut self, batch: &Batch) {
        let Some(m) = self.list.get_mut(&batch.id) else { return };
        match batch.step {
            Step::Online => {}
            Step::Forget => m.forget = !m.wanted(),
            Step::Announce => m.announced = false,
            Step::Values => m.publish = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        decode::tests::{KEY, heat, water, with_length},
        storage::MemoryStorage,
        to_hex,
    };

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn new() -> (Arc<MemoryStorage>, Meters) {
        let storage = Arc::new(MemoryStorage::default());
        (storage.clone(), Meters::load(storage).unwrap())
    }

    fn with_key() -> (Arc<MemoryStorage>, Meters) {
        let (s, mut m) = new();
        m.on_telegram(&water(1000), -60, 5000);
        m.change("99999901", &map(json!({ "key": to_hex(&KEY), "name": "Küche" }))).unwrap();
        (s, m)
    }

    fn stranger(n: u32) -> Vec<u8> {
        let mut f = vec![0, 0x44, 0x93, 0x44];
        f.extend(n.to_le_bytes());
        f.extend([1, 8, 0x78, 0]);
        with_length(f)
    }

    fn json_of(m: &Meters, id: &str) -> Value {
        let all: Value = serde_json::from_str(&m.to_json(8000)).unwrap();
        all["meters"].as_array().unwrap().iter().find(|m| m["id"] == id).unwrap().clone()
    }

    #[test]
    fn a_new_key_shows_values_at_once() {
        let (_, m) = with_key();
        let j = json_of(&m, "99999901");
        assert_eq!(
            (&j["key"], &j["own"], &j["name"], &j["age"], &j["signal"]),
            (&json!("ok"), &json!(true), &json!("Küche"), &json!(3), &json!(-60))
        );
        assert_eq!(j["values"], json!({"unit":"m³","total":1,"flow":42,"state":"In Ordnung","meter_time":"2026-12-23 12:33"}));
    }

    #[test]
    fn stored_records_keep_their_format_and_survive_a_restart() {
        let (s, _) = with_key();
        let expected = [&[b'1', 0x07, 0x1A][..], b"QDS1", &KEY, "Küche".as_bytes()].concat();
        assert_eq!(s.load("m99999901").unwrap().unwrap(), expected);
        let mut m = Meters::load(s.clone()).unwrap();
        assert_eq!(json_of(&m, "99999901")["key"], "waiting");
        assert_eq!(json_of(&m, "99999901")["kind"], "Kaltwasser");
        m.on_telegram(&water(1001), -60, 0);
        assert_eq!(json_of(&m, "99999901")["values"]["total"], 1.001);
        m.change("99999901", &map(json!({ "key": "", "name": "", "own": false }))).unwrap();
        assert!(s.names().unwrap().is_empty());
    }

    #[test]
    fn added_by_hand_before_it_was_heard() {
        let (s, mut m) = new();
        m.change("99999902", &map(json!({ "key": to_hex(&KEY) }))).unwrap();
        assert_eq!(&s.load("m99999902").unwrap().unwrap()[3..7], b"???1");
        m.on_telegram(&heat(), -70, 0);
        assert_eq!(&s.load("m99999902").unwrap().unwrap()[3..7], b"QDS1");
        assert_eq!(json_of(&m, "99999902")["values"]["month"], 357);
    }

    #[test]
    fn wrong_key_and_forged_telegrams() {
        let (_, mut m) = with_key();
        let mut forged = water(1000);
        forged[20] ^= 0x55;
        m.on_telegram(&forged, -10, 9000);
        assert_eq!((m.get("99999901").unwrap().count, m.get("99999901").unwrap().rssi), (1, -60));
        m.change("99999901", &map(json!({ "key": "00".repeat(16) }))).unwrap();
        assert_eq!(json_of(&m, "99999901")["key"], "wrong");
        assert!(json_of(&m, "99999901").get("values").is_none());
        m.on_telegram(&water(1000), -61, 9000);
        assert_eq!(m.get("99999901").unwrap().rssi, -61);
    }

    fn total(m: &Meters, id: &str) -> Option<f64> {
        m.get(id).unwrap().values.total
    }

    #[test]
    fn a_jump_is_believed_when_it_stays() {
        let (_, mut m) = with_key();
        for minute in [1, 3, 5] {
            m.on_telegram(&water(90_000 + minute), -60, u64::from(minute) * 60_000);
            assert_eq!(total(&m, "99999901"), Some(1.0));
        }
        m.on_telegram(&water(90_010), -60, 6 * 60_000);
        assert_eq!(total(&m, "99999901"), Some(90.01));
    }

    #[test]
    fn repeating_an_old_telegram_does_not_turn_the_counter_back() {
        let (_, mut m) = with_key();
        m.on_telegram(&water(9000), -60, 0);
        for second in 0..1000 {
            m.on_telegram(&water(1000), -60, second * 1000);
            if second % 120 == 0 {
                m.on_telegram(&water(9000), -60, second * 1000); // the real meter
            }
            assert_eq!(total(&m, "99999901"), Some(9.0));
        }
    }

    /// The addresses are not protected, but a change flips digits of the counter.
    #[test]
    fn changed_addresses_are_refused() {
        let (_, mut m) = with_key();
        m.change("99999902", &map(json!({ "key": to_hex(&KEY) }))).unwrap();
        m.on_telegram(&heat(), -70, 0);
        assert_eq!(total(&m, "99999902"), Some(1234.0));
        for (frame, id, places) in [(heat(), "99999902", &[2, 3, 8, 9, 17, 18, 19, 20][..]), (water(1000), "99999901", &[2, 3, 8, 9])] {
            let before = total(&m, id);
            for &place in places {
                for bit in 0..8 {
                    let mut forged = frame.clone();
                    forged[place] ^= 1 << bit;
                    m.on_telegram(&forged, -10, 1000);
                }
            }
            assert_eq!((total(&m, id), m.get(id).unwrap().count), (before, 1));
        }
        // After a restart the first telegram may be the forged one; the real meter has to win again.
        let (_, mut m) = new();
        m.change("99999902", &map(json!({ "key": to_hex(&KEY) }))).unwrap();
        let mut forged = heat();
        forged[20] ^= 0x51;
        m.on_telegram(&forged, -10, 0);
        assert_ne!(total(&m, "99999902"), Some(1234.0));
        for minute in 1..=7 {
            m.on_telegram(&heat(), -70, minute * 60_000);
        }
        assert_eq!(total(&m, "99999902"), Some(1234.0));
    }

    #[test]
    fn a_removed_key_leaves_nothing_behind_in_home_assistant() {
        let (_, mut m) = with_key();
        while m.next_batch().is_some() {}
        m.on_telegram(&water(1001), -60, 0);
        m.change("99999901", &map(json!({ "key": "" }))).unwrap();
        let gone = m.next_batch().unwrap();
        assert_eq!(gone.step, Step::Forget);
        assert!(m.next_batch().is_none());
        m.give_back(&gone);
        assert_eq!(m.next_batch().unwrap().step, Step::Forget);
    }

    #[test]
    fn invalid_input() {
        let (s, mut m) = new();
        assert_eq!(m.change("9999990", &Map::new()), Err(ChangeError::BadId));
        assert_eq!(m.change("9999990g", &Map::new()), Err(ChangeError::BadId));
        for key in ["12", "zz", &"0".repeat(31), &"ä".repeat(16)] {
            assert_eq!(m.change("99999901", &map(json!({ "key": key }))), Err(ChangeError::BadKey));
        }
        s.broken.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(m.change("99999901", &map(json!({ "own": true }))), Err(ChangeError::Storage));
        assert!(m.is_empty());
    }

    #[test]
    fn names_are_cut_between_characters() {
        let (_, mut m) = new();
        m.change("99999901", &map(json!({ "name": format!("a{}", "ä".repeat(30)) }))).unwrap();
        assert_eq!(m.get("99999901").unwrap().name.len(), 39);
    }

    #[test]
    fn many_devices_push_out_the_quietest_stranger() {
        let (_, mut m) = with_key();
        for n in 0..200 {
            m.on_telegram(&stranger(n), -90, 10_000 + u64::from(n));
        }
        assert_eq!(m.len(), MAX_METERS);
        assert!(m.get("99999901").is_some() && m.get("000000C7").is_some() && m.get("00000000").is_none());
        for n in 0..63 {
            m.change(&format!("{n:08}"), &map(json!({ "own": true }))).unwrap();
        }
        assert_eq!(m.change("77777777", &map(json!({ "own": true }))), Err(ChangeError::Full));
    }

    #[test]
    fn messages_for_home_assistant() {
        let (_, mut m) = with_key();
        m.on_telegram(&stranger(5), -90, 0);
        assert_eq!(m.start_over().messages[0].payload, "online");
        let announce = m.next_batch().unwrap();
        assert_eq!((announce.step, announce.messages.len()), (Step::Announce, 5));
        m.give_back(&announce);
        assert_eq!(m.next_batch().unwrap().step, Step::Announce);
        let values = m.next_batch().unwrap();
        assert_eq!((values.step, values.messages[0].topic.as_str()), (Step::Values, "zaehlerfunk/99999901"));
        let payload: Value = serde_json::from_str(&values.messages[0].payload).unwrap();
        assert_eq!(payload, json!({"total":1,"month":null,"flow":42,"state":"In Ordnung","signal":-60}));
        assert!(m.next_batch().is_none());
        m.give_back(&values);
        assert_eq!(m.next_batch().unwrap().step, Step::Values);

        m.change("99999901", &map(json!({ "own": false }))).unwrap();
        let gone = m.next_batch().unwrap();
        assert_eq!((gone.step, gone.messages.len()), (Step::Forget, 6));
        assert!(gone.messages.iter().all(|m| m.payload.is_empty()));
        assert!(m.next_batch().is_none());
    }
}
