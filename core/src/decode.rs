//! Reads meter values from telegrams (EN 13757-3, OMS mode 5, Qundis walk-by).
use aes::Aes128;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::NoPadding};

pub type Key = [u8; 16];

const WALK_BY_HEADER: usize = 5;
const WALK_BY_DATA: usize = 48;
/// Qundis keeps the last month end in this storage slot.
const MONTH_STORAGE: u32 = 17;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    /// Eight digits as printed on the meter.
    pub id: String,
    /// Three letters; empty for a meter that was added by hand and not heard yet.
    pub manufacturer: String,
    pub version: u8,
    pub kind: u8,
    /// Layout of the telegram.
    pub ci: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    WrongKey,
    Unsupported,
}
use DecodeError::{Unsupported, WrongKey};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Status byte of the telegram header.
    pub byte: u8,
    /// Error flags, bit 0 = no flow (Qundis heat meters).
    pub flags: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Month {
    pub value: f64,
    /// YYYY-MM-DD
    pub date: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Values {
    /// Counters in kWh instead of m³.
    pub heat: bool,
    pub total: Option<f64>,
    pub month: Option<Month>,
    /// Litres per hour.
    pub flow: Option<f64>,
    pub status: Option<Status>,
    /// YYYY-MM-DD HH:MM
    pub meter_time: Option<String>,
}

impl Header {
    pub fn parse(frame: &[u8]) -> Option<Self> {
        if frame.len() < 12 || usize::from(frame[0]) + 1 != frame.len() {
            return None;
        }
        let code = u16::from_le_bytes([frame[2], frame[3]]);
        let letters = [10, 5, 0].map(|shift| (code >> shift & 31) as u8 + 64);
        if !letters.iter().all(u8::is_ascii_uppercase) {
            return None;
        }
        Some(Self {
            id: format!("{:08X}", u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]])),
            manufacturer: letters.map(char::from).iter().collect(),
            version: frame[8],
            kind: frame[9],
            ci: frame[10],
        })
    }

    /// For people, in German.
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            0x06 | 0x15 => "Warmwasser",
            0x07 | 0x16 => "Kaltwasser",
            0x04 | 0x0C | 0x0D => "Wärmezähler",
            0x37 if self.manufacturer == "QDS" => "Wärmezähler",
            0x37 => "Funkgerät",
            0x08 | 0x80 => "Heizkostenverteiler",
            0x1A => "Rauchmelder",
            0x02 => "Stromzähler",
            0x03 => "Gaszähler",
            _ if self.manufacturer == "HAG" => "Rauchmelder",
            _ => "Funkgerät",
        }
    }

    pub fn maker_name(&self) -> &'static str {
        match self.manufacturer.as_str() {
            "QDS" => "Qundis",
            "TCH" => "Techem",
            "HAG" => "Hager",
            "LSE" => "Landis+Gyr",
            "KAM" => "Kamstrup",
            "ZRI" => "Zenner",
            "DME" | "HYD" => "Diehl",
            "SEN" => "Sensus",
            "EFE" => "Engelmann",
            _ => "",
        }
    }
}

impl Values {
    pub fn merge(&mut self, newer: Values) {
        if newer.total.is_some() {
            // Telegram kinds round differently; the counter must not step back because of that.
            let rounding = self.heat == newer.heat && newer.total < self.total && newer.plausible_after(self);
            if !rounding {
                self.total = newer.total;
            }
            self.heat = newer.heat;
        }
        self.month = newer.month.or(self.month.take());
        self.flow = newer.flow.or(self.flow);
        self.status = newer.status.or(self.status);
        self.meter_time = newer.meter_time.or(self.meter_time.take());
    }

    /// No step back and no jump. The radio protocol has no signature, so a damaged or replayed telegram can still decrypt.
    pub fn plausible_after(&self, old: &Values) -> bool {
        let (Some(new), Some(before)) = (self.total, old.total) else { return true };
        let step = new - before;
        self.heat == old.heat && if self.heat { step > -1.0 && step < 1000.0 } else { step > -0.01 && step < 10.0 }
    }

    pub fn unit(&self) -> &'static str {
        if self.heat { "kWh" } else { "m³" }
    }

    /// For people, in German.
    pub fn state(&self) -> &'static str {
        let Status { byte, flags } = self.status.unwrap_or_default();
        if flags & 1 != 0 {
            "Kein Durchfluss"
        } else if byte & 0x04 != 0 {
            "Batterie schwach"
        } else if flags != 0 || byte & 0x1C != 0 {
            "Zähler meldet eine Störung"
        } else {
            "In Ordnung"
        }
    }
}

fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = rest.split_at_checked(n)?;
    *rest = tail;
    Some(head)
}

fn take_byte(rest: &mut &[u8]) -> Option<u8> {
    take(rest, 1).map(|b| b[0])
}

/// Two's complement, little endian, one to eight bytes.
fn signed(data: &[u8]) -> f64 {
    let negative = data.last().is_some_and(|b| b & 0x80 != 0);
    let mut bytes = [if negative { 0xFF } else { 0 }; 8];
    bytes[..data.len()].copy_from_slice(data);
    i64::from_le_bytes(bytes) as f64
}

fn bcd(data: &[u8]) -> Option<f64> {
    data.iter()
        .rev()
        .try_fold(0u64, |v, b| (b >> 4 <= 9 && b & 15 <= 9).then(|| v * 100 + u64::from(b >> 4) * 10 + u64::from(b & 15)))
        .map(|v| v as f64)
}

/// Dividing by an exact power gives the closest number, so 123.456 is not shown as 123.45600000000002.
fn scale(value: f64, exponent: i32) -> f64 {
    if exponent < 0 { value / 10f64.powi(-exponent) } else { value * 10f64.powi(exponent) }
}

/// Date type G.
fn date(data: &[u8]) -> Option<String> {
    let &[low, high] = data else { return None };
    let (day, month, year) = (low & 31, high & 15, low >> 5 | (high & 0xF0) >> 1);
    (day != 0 && (1..=12).contains(&month) && year <= 99).then(|| format!("20{year:02}-{month:02}-{day:02}"))
}

/// Date and time type F.
fn date_time(data: &[u8]) -> Option<String> {
    let (minute, hour) = (data.first()? & 63, data.get(1)? & 31);
    let day = date(data.get(2..4)?)?;
    (minute <= 59 && hour <= 23).then(|| format!("{day} {hour:02}:{minute:02}"))
}

/// Manufacturer, number, version, type: the start of the AES vector.
type Address = [u8; 8];

/// Sender of a telegram: outer and inner address. They are part of the AES vector but not protected,
/// so a changed one also changes decrypted digits. For one meter and layout they always stay the same.
pub type Sender = [Address; 2];

fn decrypt(key: &Key, address: &Address, counter: u8, data: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut vector = [counter; 16];
    vector[..8].copy_from_slice(address);
    let mut plain = data.to_vec();
    cbc::Decryptor::<Aes128>::new(key.into(), &vector.into()).decrypt_padded::<NoPadding>(&mut plain).map_err(|_| Unsupported)?;
    Ok(plain)
}

struct Record<'a> {
    dif: u8,
    vif: u8,
    /// First extension byte after `vif`, or 0.
    extension: u8,
    storage: u32,
    /// One tariff or subunit, not the whole counter.
    partial: bool,
    data: &'a [u8],
}

/// Cuts off the next data record; `None` at the end, at damaged data and at a manufacturer specific rest.
fn next_record<'a>(rest: &mut &'a [u8]) -> Option<Record<'a>> {
    let dif = loop {
        match take_byte(rest)? {
            0x2F => {}
            dif => break dif,
        }
    };
    if dif & 15 == 15 {
        return None;
    }
    let (mut storage, mut shift, mut partial, mut more) = (u32::from(dif >> 6 & 1), 1, false, dif);
    while more & 0x80 != 0 {
        if shift > 13 {
            return None;
        }
        more = take_byte(rest)?;
        storage |= u32::from(more & 15) << shift;
        partial |= more & 0x70 != 0;
        shift += 4;
    }
    let vif = take_byte(rest)?;
    let (mut extension, mut more, mut first) = (0, vif, true);
    while more & 0x80 != 0 {
        more = take_byte(rest)?;
        if first {
            extension = more;
            first = false;
        }
    }
    let length = match dif & 15 {
        n @ 1..=4 => n.into(),
        5 => 4,
        6 | 14 => 6,
        7 => 8,
        n @ 9..=12 => usize::from(n - 8),
        13 => take_byte(rest)?.into(),
        _ => 0,
    };
    Some(Record { dif, vif, extension, storage, partial, data: take(rest, length)? })
}

struct Decoder<'a> {
    key: &'a Key,
    address: Address,
    qundis: bool,
    values: Values,
}

impl Decoder<'_> {
    /// Encrypted Qundis block: month end, totals and a trailing 0x2F as plausibility mark.
    fn walk_by(&mut self, block: &[u8]) -> Result<(), DecodeError> {
        let p = decrypt(self.key, &self.address, block[2], &block[WALK_BY_HEADER..])?;
        if p[2] != 0x07 || p[47] != 0x2F {
            return Err(WrongKey);
        }
        let exponent = match p[4] {
            0x06 => 0,
            0x13 => -3,
            _ => return Err(Unsupported),
        };
        self.values.heat = p[4] == 0x06;
        self.values.total = Some(scale(bcd(&p[7..11]).ok_or(Unsupported)?, exponent));
        if let (Some(date), Some(value)) = (date(&p[17..19]), bcd(&p[19..23])) {
            self.values.month = Some(Month { value: scale(value, exponent), date });
        }
        self.values.status.get_or_insert_default().byte = block[3];
        Ok(())
    }

    /// Anyone can send open records, so readings are only taken from decrypted ones; open records
    /// may still carry the inner address, error flags and the meter time.
    fn records(&mut self, mut rest: &[u8], decrypted: bool) -> Result<(), DecodeError> {
        let mut result = Err(Unsupported);
        let (mut month, mut month_date) = (None, None);
        while let Some(Record { dif, vif, extension, storage, partial, data }) = next_record(&mut rest) {
            if vif == 0x79 && data.len() == 8 {
                // Full address of the meter behind a radio module.
                if data[..4] != self.address[2..6] {
                    return Err(Unsupported);
                }
                self.address = [data[4], data[5], data[0], data[1], data[2], data[3], data[6], data[7]];
                continue;
            }
            if self.qundis && vif == 0xFF && extension == 0x5F && data.len() == WALK_BY_HEADER + WALK_BY_DATA {
                match self.walk_by(data) {
                    Err(Unsupported) => {}
                    Err(WrongKey) => return Err(WrongKey),
                    Ok(()) => result = Ok(()),
                }
                continue;
            }
            if vif == 0x6D && data.len() == 4 {
                self.values.meter_time = date_time(data);
                continue;
            }
            if dif >> 4 & 3 != 0 {
                continue; // only instantaneous values
            }
            if vif == 0xFD && extension == 0x17 && data.len() <= 2 {
                let flags = data.iter().rev().fold(0, |v, &b| v << 8 | u16::from(b));
                self.values.status.get_or_insert_default().flags = flags;
                continue;
            }
            if !decrypted || partial {
                continue;
            }
            if vif == 0x6C && data.len() == 2 {
                if storage == MONTH_STORAGE {
                    month_date = date(data);
                }
                continue;
            }
            let value = match dif & 15 {
                9..=12 | 14 => bcd(data),
                1..=4 | 6 | 7 => Some(signed(data)),
                _ => None, // text, floating point or nothing
            };
            let (Some(value), unit) = (value, vif & 0x7F) else { continue };
            match unit {
                0x00..=0x07 | 0x10..=0x17 if vif & 0x80 == 0 => {
                    let energy = unit <= 0x07;
                    // A heat meter may add a volume; its counter is the energy.
                    if !energy && self.values.heat && self.values.total.is_some() {
                        continue;
                    }
                    let value = scale(value, i32::from(unit & 7) - 6);
                    if storage == 0 {
                        self.values.total = Some(value);
                        self.values.heat = energy;
                        result = Ok(());
                    } else if storage == MONTH_STORAGE {
                        month = Some(value);
                    }
                }
                0x38..=0x3F => self.values.flow = Some(scale(value, i32::from(unit & 7) - 3)),
                _ => {}
            }
        }
        if let (Some(value), Some(date)) = (month, month_date) {
            self.values.month = Some(Month { value, date });
        }
        result
    }
}

pub fn decode(frame: &[u8], key: &Key) -> Result<(Values, Sender), DecodeError> {
    let header = Header::parse(frame).ok_or(Unsupported)?;
    let outer = frame[2..10].try_into().map_err(|_| Unsupported)?;
    let mut decoder = Decoder { key, address: outer, qundis: header.manufacturer == "QDS", values: Values::default() };
    let mut rest = &frame[11..];
    match header.ci {
        0x78 => return decoder.records(rest, false).map(|()| (decoder.values, [outer, decoder.address])),
        0x7A => {}
        0x72 => {
            // Long header: the meter's own address follows.
            let &[n0, n1, n2, n3, m0, m1, version, kind] = take(&mut rest, 8).ok_or(Unsupported)? else { return Err(Unsupported) };
            // A changed inner number would shift the decrypted digits unnoticed.
            if [n0, n1, n2, n3] != frame[4..8] {
                return Err(Unsupported);
            }
            decoder.address = [m0, m1, n0, n1, n2, n3, version, kind];
        }
        _ => return Err(Unsupported),
    }
    let &[counter, status, config_low, config_high] = take(&mut rest, 4).ok_or(Unsupported)? else { return Err(Unsupported) };
    decoder.values.status = Some(Status { byte: status, flags: 0 });
    // An open telegram proves nothing about its sender, so it never sets the values of a meter with a key.
    if config_high & 31 != 5 {
        return Err(Unsupported);
    }
    let encrypted = take(&mut rest, usize::from(config_low >> 4) * 16).filter(|e| !e.is_empty()).ok_or(Unsupported)?;
    let plain = decrypt(key, &decoder.address, counter, encrypted)?;
    if !plain.starts_with(&[0x2F, 0x2F]) {
        return Err(WrongKey);
    }
    decoder.records(&plain, true)?;
    // Bytes after the encrypted part are not trusted; Qundis puts the meter time there.
    let sender = [outer, decoder.address];
    let _ = decoder.records(rest, false);
    Ok((decoder.values, sender))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{decode as decode_with_sender, *};
    use cbc::cipher::BlockModeEncrypt;

    pub const KEY: Key = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    const WATER: Address = [0x93, 0x44, 0x01, 0x99, 0x99, 0x99, 0x1A, 0x07];
    const OPEN_TOTAL: [u8; 6] = [0x0C, 0x13, 0x99, 0x99, 0x99, 0x99];

    fn decode(frame: &[u8], key: &Key) -> Result<Values, DecodeError> {
        decode_with_sender(frame, key).map(|(values, _)| values)
    }

    fn encrypt(plain: &[u8], address: &Address, counter: u8) -> Vec<u8> {
        let mut vector = [counter; 16];
        vector[..8].copy_from_slice(address);
        let mut data = plain.to_vec();
        cbc::Encryptor::<Aes128>::new(&KEY.into(), &vector.into()).encrypt_padded::<NoPadding>(&mut data, plain.len()).unwrap();
        data
    }

    pub fn with_length(mut frame: Vec<u8>) -> Vec<u8> {
        frame[0] = (frame.len() - 1) as u8;
        frame
    }

    fn water_records(records: &[u8]) -> Vec<u8> {
        let mut plain = [&[0x2F, 0x2F], records].concat();
        plain.resize(32, 0x2F);
        with_length([&[0, 0x44][..], &WATER, &[0x7A, 0x2A, 0x00, 0x20, 0x25], &encrypt(&plain, &WATER, 0x2A)].concat())
    }

    /// Invented meter 99999901, short header, mode 5.
    pub fn water(litres: u32) -> Vec<u8> {
        let d = u32::from_str_radix(&litres.to_string(), 16).unwrap().to_le_bytes();
        water_records(&[0x0C, 0x13, d[0], d[1], d[2], d[3], 0x02, 0x3B, 0x2A, 0x00, 0x04, 0x6D, 0x21, 0x0C, 0x57, 0x3C])
    }

    /// Radio module of the invented heat meter 99999902: the vector uses the inner address, status "no flow".
    pub fn heat() -> Vec<u8> {
        let inner = [0x93, 0x44, 0x02, 0x99, 0x99, 0x99, 0x3F, 0x04];
        let mut block = vec![0x81, 0, 0x07, 0xC0, 0x06, 0xFF, 0xFF, 0x34, 0x12, 0, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0x5E, 0x3B, 0x57, 0x03, 0, 0];
        block.resize(47, 0);
        block.push(0x2F);
        let head = [
            0, 0x44, 0x93, 0x44, 0x02, 0x99, 0x99, 0x99, 0x3F, 0x37, 0x78, 0x07, 0x79, 0x02, 0x99, 0x99, 0x99, 0x93, 0x44, 0x3F, 0x04,
            0x0D, 0xFF, 0x5F, 0x35, 0x00, 0x82, 0x28, 0x10, 0x35,
        ];
        with_length([&head[..], &encrypt(&block, &inner, 0x28), &[0x02, 0xFD, 0x17, 0x01, 0x00]].concat())
    }

    #[test]
    fn water_meter() {
        let f = water(123_456);
        let h = Header::parse(&f).unwrap();
        assert_eq!((h.id.as_str(), h.manufacturer.as_str(), h.kind_name(), h.maker_name()), ("99999901", "QDS", "Kaltwasser", "Qundis"));
        let v = decode(&f, &KEY).unwrap();
        assert_eq!((v.total, v.flow, v.heat), (Some(123.456), Some(42.0), false));
        assert_eq!(v.meter_time.as_deref(), Some("2026-12-23 12:33"));
        assert_eq!(decode(&f, &[0; 16]), Err(WrongKey));
    }

    #[test]
    fn heat_meter_behind_a_radio_module() {
        let v = decode(&heat(), &KEY).unwrap();
        assert_eq!((v.total, v.heat), (Some(1234.0), true));
        assert_eq!(v.month, Some(Month { value: 357.0, date: "2026-11-30".into() }));
        assert_eq!(v.status, Some(Status { byte: 0x10, flags: 1 }));
        assert_eq!(v.state(), "Kein Durchfluss");
        assert_eq!(decode(&heat(), &[0; 16]), Err(WrongKey));
    }

    #[test]
    fn month_end_from_records() {
        // storage 17 = 1 | 8 << 1: 5 m³ on 2026-11-30
        let v = decode(&water_records(&[0x0C, 0x13, 0, 0x90, 0, 0, 0xCC, 0x08, 0x13, 0, 0x50, 0, 0, 0xC2, 0x08, 0x6C, 0x5E, 0x3B]), &KEY)
            .unwrap();
        assert_eq!((v.total, v.month), (Some(9.0), Some(Month { value: 5.0, date: "2026-11-30".into() })));
    }

    #[test]
    fn forged_telegrams_set_no_readings() {
        let f = water(123_456);
        let tail = with_length([&f[..], &OPEN_TOTAL].concat());
        assert_eq!(decode(&tail, &KEY).unwrap().total, Some(123.456), "open record behind the encrypted part");
        assert!(decode(&with_length([&f[..13], &[0, 0], &OPEN_TOTAL].concat()), &KEY).is_err(), "open telegram");
        assert!(decode(&with_length([&f[..10], &[0x78], &OPEN_TOTAL].concat()), &KEY).is_err(), "open walk-by total");
        let mut moved = heat();
        moved[13] ^= 1;
        assert!(decode(&moved, &KEY).is_err(), "changed inner number");
    }

    #[test]
    fn tariffs_and_negative_flow() {
        let r = [0x0C, 0x06, 0x10, 0, 0, 0, 0x8C, 0x10, 0x06, 0x06, 0, 0, 0, 0x8C, 0x20, 0x06, 0x04, 0, 0, 0, 0x02, 0x3B, 0xFF, 0xFF];
        let v = decode(&water_records(&r), &KEY).unwrap();
        assert_eq!((v.total, v.flow), (Some(10.0), Some(-1.0)));
    }

    #[test]
    fn text_fields_are_not_numbers() {
        let text = [&[0x0D, 0x78, 0x0A][..], b"1234567890", &[0x0C, 0x13, 0x01, 0, 0, 0]].concat();
        assert_eq!(decode(&water_records(&text), &KEY).unwrap().total, Some(0.001));
    }

    #[test]
    fn long_header_uses_the_inner_address() {
        let inner = [0x2D, 0x2C, 0x01, 0x99, 0x99, 0x99, 0x01, 0x07];
        let mut plain = vec![0x2F, 0x2F, 0x04, 0x13, 0x39, 0x30, 0, 0];
        plain.resize(16, 0x2F);
        let head = [
            0, 0x44, 0x93, 0x44, 0x01, 0x99, 0x99, 0x99, 0x1A, 0x07, 0x72, 0x01, 0x99, 0x99, 0x99, 0x2D, 0x2C, 0x01, 0x07, 9, 0, 0x10, 0x05,
        ];
        let mut f = with_length([&head[..], &encrypt(&plain, &inner, 9)].concat());
        assert_eq!(decode(&f, &KEY).unwrap().total, Some(12.345));
        f[11] ^= 1;
        assert_eq!(decode(&f, &KEY), Err(Unsupported), "changed inner number");
    }

    #[test]
    fn plausibility() {
        let heat = |total| Values { heat: true, total: Some(total), ..Values::default() };
        let mut old = heat(100.0);
        assert!(heat(99.6).plausible_after(&old));
        assert!(!heat(90.0).plausible_after(&old) && !heat(5000.0).plausible_after(&old));
        old.merge(heat(99.6));
        assert_eq!(old.total, Some(100.0), "rounding does not lower the counter");
        old.merge(heat(101.0));
        assert_eq!(old.total, Some(101.0));
    }

    #[test]
    fn cut_and_damaged_telegrams_never_panic() {
        for t in [water(1), heat()] {
            for n in 0..t.len() {
                if n > 0 {
                    let _ = decode(&with_length(t[..n].to_vec()), &KEY);
                }
                for bit in 0..8 {
                    let mut bad = t.clone();
                    bad[n] ^= 1 << bit;
                    let _ = decode(&bad, &KEY);
                }
            }
        }
        // Random records behind a correct encryption.
        let mut x = 0x2545_F491u32;
        for _ in 0..100_000 {
            let r: Vec<u8> = (0..30)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect();
            let _ = decode(&water_records(&r), &KEY);
        }
    }
}
