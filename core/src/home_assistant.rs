//! Messages for Home Assistant (MQTT discovery).
use serde_json::{Value, json};

use crate::{meters::Meter, number};

pub const STATUS_TOPIC: &str = "zaehlerfunk/status";
pub const OFFLINE: &str = "offline";

/// All messages are sent with "retain" and quality of service 1.
#[derive(Debug, PartialEq, Eq)]
pub struct Message {
    pub topic: String,
    pub payload: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Online,
    Forget,
    Announce,
    Values,
}

pub struct Batch {
    pub id: String,
    pub step: Step,
    pub messages: Vec<Message>,
}

struct Entity {
    key: &'static str,
    name: &'static str,
    /// Unit and class; `None` for counters, where they depend on the meter.
    unit: Option<(&'static str, &'static str)>,
    state_class: Option<&'static str>,
    diagnostic: bool,
}

const ENTITIES: [Entity; 5] = [
    Entity { key: "total", name: "Zählerstand", unit: None, state_class: Some("total_increasing"), diagnostic: false },
    Entity { key: "month", name: "Stand am letzten Monatsende", unit: None, state_class: None, diagnostic: false },
    Entity {
        key: "flow",
        name: "Durchfluss",
        unit: Some(("L/h", "volume_flow_rate")),
        state_class: Some("measurement"),
        diagnostic: false,
    },
    Entity { key: "state", name: "Zustand", unit: None, state_class: None, diagnostic: true },
    Entity { key: "signal", name: "Empfang", unit: Some(("dBm", "signal_strength")), state_class: Some("measurement"), diagnostic: true },
];

fn config_topic(id: &str, key: &str) -> String {
    format!("homeassistant/sensor/zaehlerfunk_{id}/{key}/config")
}

pub fn online() -> Message {
    Message { topic: STATUS_TOPIC.into(), payload: "online".into() }
}

pub fn announce(id: &str, m: &Meter) -> Vec<Message> {
    let kind = m.header.kind_name();
    let name = if m.name.is_empty() { format!("{kind} {id}") } else { m.name.clone() };
    ENTITIES
        .iter()
        .filter(|e| e.key != "flow" || !m.values.heat)
        .map(|e| {
            let mut o = json!({
                "name": e.name,
                "unique_id": format!("zaehlerfunk_{id}_{}", e.key),
                "state_topic": format!("zaehlerfunk/{id}"),
                "value_template": format!("{{{{ value_json.{} }}}}", e.key),
                "availability_topic": STATUS_TOPIC,
                "device": {
                    "identifiers": [format!("zaehlerfunk_{id}")],
                    "name": name, "manufacturer": m.header.maker_name(), "model": kind, "serial_number": id,
                },
            });
            if let Some((unit, class)) = e.unit {
                o["unit_of_measurement"] = unit.into();
                o["device_class"] = class.into();
            }
            if matches!(e.key, "total" | "month") {
                o["unit_of_measurement"] = m.values.unit().into();
            }
            if e.key == "total" {
                o["device_class"] = if m.values.heat { "energy" } else { "water" }.into();
            }
            if let Some(class) = e.state_class {
                o["state_class"] = class.into();
            }
            if e.diagnostic {
                o["entity_category"] = "diagnostic".into();
            }
            Message { topic: config_topic(id, e.key), payload: o.to_string() }
        })
        .collect()
}

pub fn values(id: &str, m: &Meter) -> Message {
    let v = &m.values;
    let payload: Value = json!({
        "total": v.total.map(number), "month": v.month.as_ref().map(|m| number(m.value)), "flow": v.flow.map(number), "state": v.state(), "signal": m.rssi,
    });
    Message { topic: format!("zaehlerfunk/{id}"), payload: payload.to_string() }
}

/// Empty retained messages remove the device.
pub fn withdraw(id: &str) -> Vec<Message> {
    let topics = ENTITIES.iter().map(|e| config_topic(id, e.key));
    std::iter::once(format!("zaehlerfunk/{id}")).chain(topics).map(|topic| Message { topic, payload: String::new() }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{Header, Values};

    #[test]
    fn water_and_heat() {
        let header = Header { manufacturer: "QDS".into(), kind: 7, ..Header::default() };
        let mut m = Meter::default();
        m.header = header;
        let parse = |list: Vec<Message>| -> Vec<Value> { list.iter().map(|m| serde_json::from_str(&m.payload).unwrap()).collect() };
        let water = parse(announce("99999901", &m));
        assert_eq!(water.len(), 5);
        assert_eq!(
            water[0],
            json!({
                "name": "Zählerstand", "unique_id": "zaehlerfunk_99999901_total", "state_topic": "zaehlerfunk/99999901",
                "value_template": "{{ value_json.total }}", "availability_topic": "zaehlerfunk/status",
                "unit_of_measurement": "m³", "device_class": "water", "state_class": "total_increasing",
                "device": {"identifiers": ["zaehlerfunk_99999901"], "name": "Kaltwasser 99999901", "manufacturer": "Qundis",
                           "model": "Kaltwasser", "serial_number": "99999901"},
            })
        );
        assert!(water[1].get("device_class").is_none() && water[1]["unit_of_measurement"] == "m³");
        assert_eq!((&water[2]["unit_of_measurement"], &water[3]["entity_category"]), (&json!("L/h"), &json!("diagnostic")));

        m.values = Values { heat: true, ..Values::default() };
        m.name = "Bad".into();
        let heat = announce("99999901", &m);
        assert!(heat.len() == 4 && heat.iter().all(|m| !m.topic.contains("flow")));
        let heat = parse(heat);
        assert_eq!(
            (&heat[0]["device_class"], &heat[0]["unit_of_measurement"], &heat[0]["device"]["name"]),
            (&json!("energy"), &json!("kWh"), &json!("Bad"))
        );
    }
}
