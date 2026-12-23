//! Checks and unpacks received wM-Bus mode C frames (EN 13757-4). No allocation.

/// Longest frame without checksums: the length byte plus 255 bytes.
pub const MAX_FRAME: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The bytes after the sync word do not announce a mode C frame.
    NotModeC,
    BadLength,
    /// The capture ended before the frame did.
    Truncated,
    Checksum,
}

/// A frame whose checksums were correct, with the checksums removed.
pub struct Frame {
    data: [u8; MAX_FRAME],
    len: usize,
}

impl Frame {
    pub fn bytes(&self) -> &[u8] {
        &self.data[..self.len]
    }

    /// The eight digits printed on the meter, one digit per half byte.
    pub fn id(&self) -> u32 {
        u32::from_le_bytes([self.data[4], self.data[5], self.data[6], self.data[7]])
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let end = self.len + bytes.len();
        self.data.get_mut(self.len..end).ok_or(Error::BadLength)?.copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }

    /// Appends the data of one block after checking the two checksum bytes at its end.
    fn push_block(&mut self, block: &[u8]) -> Result<(), Error> {
        let (data, sum) = block.split_last_chunk::<2>().ok_or(Error::BadLength)?;
        if crc(data) != u16::from_be_bytes(*sum) {
            return Err(Error::Checksum);
        }
        self.push(data)
    }
}

/// EN 13757 checksum.
pub fn crc(data: &[u8]) -> u16 {
    !data
        .iter()
        .fold(0u16, |crc, &byte| (0..8).fold(crc ^ (u16::from(byte) << 8), |c, _| if c & 0x8000 != 0 { (c << 1) ^ 0x3D65 } else { c << 1 }))
}

/// Unpacks what the radio captured after the sync word 0x543D.
pub fn parse_mode_c(raw: &[u8]) -> Result<Frame, Error> {
    let (format_a, rest) = match raw {
        [0x54, 0xCD, rest @ ..] => (true, rest),
        [0x54, 0x3D, rest @ ..] => (false, rest),
        _ => return Err(Error::NotModeC),
    };
    let length = usize::from(*rest.first().ok_or(Error::Truncated)?);
    let mut frame = Frame { data: [0; MAX_FRAME], len: 0 };
    if format_a {
        // The length leaves out the checksums: one block of 10 bytes, then blocks of up to 16.
        if length < 11 {
            return Err(Error::BadLength);
        }
        let (mut left, mut at, mut size) = (length + 1, 0, 10);
        while left > 0 {
            let end = at + left.min(size) + 2;
            frame.push_block(rest.get(at..end).ok_or(Error::Truncated)?)?;
            left -= left.min(size);
            (at, size) = (end, 16);
        }
    } else {
        // The length includes the checksums: up to 128 bytes, then the rest.
        if length < 13 {
            return Err(Error::BadLength);
        }
        for block in rest.get(..=length).ok_or(Error::Truncated)?.chunks(128) {
            frame.push_block(block)?;
        }
    }
    frame.data[0] = (frame.len - 1) as u8;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_crc(data: &[u8]) -> Vec<u8> {
        [data, &crc(data).to_be_bytes()].concat()
    }

    /// Invented meter 99999901.
    fn payload(len: usize) -> Vec<u8> {
        let mut p = vec![(len - 1) as u8, 0x44, 0x93, 0x44, 0x01, 0x99, 0x99, 0x99, 0x1A, 0x07, 0x78];
        p.extend((p.len()..len).map(|i| i as u8));
        p
    }

    fn format_a(p: &[u8]) -> Vec<u8> {
        let mut raw = vec![0x54, 0xCD];
        raw.extend(with_crc(&p[..10]));
        p[10..].chunks(16).for_each(|c| raw.extend(with_crc(c)));
        raw
    }

    fn format_b(p: &[u8]) -> Vec<u8> {
        let mut p = p.to_vec();
        let blocks = p.len().div_ceil(126);
        p[0] = (p.len() + 2 * blocks - 1) as u8;
        let mut raw = vec![0x54, 0x3D];
        p.chunks(126).for_each(|c| raw.extend(with_crc(c)));
        raw
    }

    #[test]
    fn checksum_matches_the_standard() {
        assert_eq!(crc(b"123456789"), 0xC2B7); // published check value of CRC-16/EN-13757
    }

    #[test]
    fn both_formats_of_every_length() {
        for len in 12..=256 {
            let p = payload(len);
            let mut raw = format_a(&p);
            raw.extend([0xAA; 20]); // noise after the frame
            let f = parse_mode_c(&raw).unwrap();
            assert_eq!(f.bytes(), p);
            assert_eq!(f.id(), 0x9999_9901);
            if len <= 252 {
                assert_eq!(parse_mode_c(&format_b(&p)).unwrap().bytes(), p, "format B, {len}");
            }
        }
    }

    #[test]
    fn damaged_or_cut_frames_are_refused() {
        for raw in [format_a(&payload(60)), format_b(&payload(200))] {
            for i in 0..raw.len() {
                assert!(parse_mode_c(&raw[..i]).is_err());
                let mut bad = raw.clone();
                bad[i] ^= 0x10;
                assert!(parse_mode_c(&bad).is_err(), "byte {i}");
            }
        }
    }

    /// A length that does not fit the frame format.
    #[test]
    fn forged_length_of_129_bytes_is_refused() {
        let mut data = vec![0u8; 126];
        data[0] = 0x80;
        data[1] = 0x44;
        let mut raw = vec![0x54, 0x3D];
        raw.extend(with_crc(&data));
        raw.extend([0; 60]);
        assert!(parse_mode_c(&raw).is_err());
    }

    #[test]
    fn random_captures_never_panic() {
        let mut x = 0x2545_F491u32;
        let mut raw = [0u8; 255];
        for round in 0..200_000usize {
            for b in raw.iter_mut() {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                *b = x as u8;
            }
            raw[0] = 0x54;
            raw[1] = if round % 2 == 0 { 0xCD } else { 0x3D };
            let _ = parse_mode_c(&raw[..round % 256]);
        }
    }
}
