//! Compares the decoder with recorded telegrams: `check_captures <keys.csv> < lines`
//! Each line holds hex, total, month and flow in m³/h, separated by tabs ("-" = not compared).
//! Prints counts only, never keys or values.
use std::{collections::HashMap, io::stdin};
use zaehlerfunk::{
    decode::{Header, Key, decode},
    parse_hex,
};

fn main() {
    let csv = std::fs::read_to_string(std::env::args().nth(1).expect("usage: check_captures <keys.csv>")).expect("key file");
    let keys: HashMap<&str, Key> =
        csv.lines().filter_map(|l| l.trim().split_once(';')).filter_map(|(id, k)| Some((id, parse_hex(k)?.try_into().ok()?))).collect();
    let (mut same, mut different) = (0, 0);
    for line in stdin().lines().map_while(Result::ok) {
        let mut fields = line.split('\t');
        let Some(frame) = fields.next().and_then(parse_hex) else { continue };
        let Some((header, key)) = Header::parse(&frame).and_then(|h| Some((h.clone(), keys.get(h.id.as_str())?))) else { continue };
        let expected: Vec<Option<f64>> = fields.map(|f| f.parse().ok()).collect();
        let equal = decode(&frame, key).is_ok_and(|(v, _)| {
            [v.total, v.month.map(|m| m.value), v.flow.map(|f| f / 1000.0)]
                .iter()
                .zip(&expected)
                .all(|(is, should)| should.is_none_or(|s| is.is_some_and(|i| (i - s).abs() < 1e-6)))
        });
        if equal {
            same += 1
        } else {
            different += 1
        }
        if !equal {
            println!("different: {} CI {:02x}", header.id, header.ci);
        }
    }
    println!("keys {}, telegrams equal {same}, different {different}", keys.len());
    std::process::exit((same == 0 || different > 0).into());
}
