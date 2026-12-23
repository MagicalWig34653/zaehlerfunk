// SPDX-License-Identifier: GPL-3.0-or-later
//! SX1262 as a receiver for wM-Bus mode C. The driver has no transmit command.
//!
//! The settings follow the C++ driver of https://github.com/Kustonium/esphome-wmbus-bridge-rawonly
//! (GPL-3.0-or-later), see NOTICE.
use embedded_hal::{
    delay::DelayNs,
    digital::{InputPin, OutputPin},
    spi::SpiBus,
};

const FREQUENCY_HZ: u64 = 868_950_000;
const BITRATE: u32 = 100_000;
const DEVIATION_HZ: u64 = 45_000;
const CRYSTAL_HZ: u32 = 32_000_000;
/// The radio always captures this many bytes after the sync word; the frame is cut out later.
pub const CAPTURE: usize = 255;

const RX_DONE: u16 = 0x0002;

#[derive(Debug)]
pub enum Error {
    /// The chip did not become ready.
    Busy,
    Spi,
    Pin,
    /// Suspiciously long without any reception.
    Silent,
}

pub struct Radio<S, C, R, B, I, D> {
    pub spi: S,
    pub cs: C,
    pub reset: R,
    pub busy: B,
    pub irq: I,
    pub delay: D,
}

pub struct Capture {
    pub bytes: [u8; CAPTURE],
    pub rssi_dbm: i16,
}

impl<S: SpiBus, C: OutputPin, R: OutputPin, B: InputPin, I: InputPin, D: DelayNs> Radio<S, C, R, B, I, D> {
    fn wait_ready(&mut self) -> Result<(), Error> {
        for _ in 0..20_000 {
            if self.busy.is_low().map_err(|_| Error::Pin)? {
                return Ok(());
            }
            self.delay.delay_us(10);
        }
        Err(Error::Busy)
    }

    /// Sends `command`, then reads `answer`.
    fn transfer(&mut self, command: &[u8], answer: &mut [u8]) -> Result<(), Error> {
        self.wait_ready()?;
        self.cs.set_low().map_err(|_| Error::Pin)?;
        let result = self
            .spi
            .write(command)
            .and_then(|()| {
                answer.fill(0);
                self.spi.transfer_in_place(answer)
            })
            .and_then(|()| self.spi.flush());
        self.cs.set_high().map_err(|_| Error::Pin)?;
        self.delay.delay_us(1); // the chip raises BUSY up to 600 ns after the command
        result.map_err(|_| Error::Spi)
    }

    fn command(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.transfer(bytes, &mut [])
    }

    /// Changes only the bits in `mask`.
    fn modify(&mut self, register: u16, mask: u8, bits: u8) -> Result<(), Error> {
        let [high, low] = register.to_be_bytes();
        let mut value = [0];
        self.transfer(&[0x1D, high, low, 0], &mut value)?;
        self.command(&[0x0D, high, low, value[0] & !mask | bits])
    }

    /// Resets and configures the chip. Returns its error flags; 0 means all calibrations succeeded.
    pub fn init(&mut self) -> Result<u16, Error> {
        self.cs.set_high().map_err(|_| Error::Pin)?;
        self.reset.set_low().map_err(|_| Error::Pin)?;
        self.delay.delay_ms(5);
        self.reset.set_high().map_err(|_| Error::Pin)?;
        self.delay.delay_ms(15);

        self.command(&[0x80, 0x00])?; // standby
        self.modify(0x08AC, 0xFF, 0x96)?; // boosted receive gain
        self.modify(0x06D1, 0x18, 0x08)?; // GFSK baseline values from Semtech's reference code
        self.modify(0x089B, 0x1C, 0x00)?;
        self.modify(0x08B8, 0x10, 0x10)?;
        self.modify(0x06AC, 0x70, 0x00)?;
        self.command(&[0x9D, 0x01])?; // DIO2 drives the antenna switch
        self.command(&[0x97, 0x06, 0x00, 0x00, 0x40])?; // DIO3 powers the oscillator: 3.0 V, 1 ms
        self.delay.delay_ms(5);
        self.command(&[0x89, 0x7F])?; // calibrate again, now with that oscillator
        self.delay.delay_ms(10);
        self.command(&[0x98, 0xD7, 0xDB])?; // image calibration for 863 to 870 MHz
        self.command(&[0x07, 0x00, 0x00])?; // the oscillator error from power-on is expected

        self.command(&[0x8A, 0x00])?; // GFSK
        let [f3, f2, f1, f0] = (((FREQUENCY_HZ << 25) / u64::from(CRYSTAL_HZ)) as u32).to_be_bytes();
        self.command(&[0x86, f3, f2, f1, f0])?;
        self.command(&[0x8F, 0x00, 0x00])?; // buffer start
        let [_, r2, r1, r0] = (CRYSTAL_HZ / BITRATE * 32).to_be_bytes();
        let [_, d2, d1, d0] = (((DEVIATION_HZ << 25) / u64::from(CRYSTAL_HZ)) as u32).to_be_bytes();
        // Pulse shape BT 0.5, bandwidth 234.3 kHz
        self.command(&[0x8B, r2, r1, r0, 0x09, 0x0A, d2, d1, d0])?;
        // 64 preamble bits, detector 16 bits, 16 bit sync word, no address, fixed length, no CRC, no whitening
        self.command(&[0x8C, 0x00, 0x40, 0x05, 16, 0x00, 0x00, CAPTURE as u8, 0x01, 0x00])?;
        self.command(&[0x0D, 0x06, 0xC0, 0x54, 0x3D, 0, 0, 0, 0, 0, 0])?; // sync word
        let [m1, m0] = RX_DONE.to_be_bytes();
        self.command(&[0x08, m1, m0, m1, m0, 0, 0, 0, 0])?; // "captured" on DIO1

        self.listen()?;
        self.delay.delay_ms(5);
        let mut errors = [0; 3];
        self.transfer(&[0x17], &mut errors)?;
        Ok(u16::from_be_bytes([errors[1], errors[2]]))
    }

    /// Waits for one capture; the chip stops listening after it.
    fn listen(&mut self) -> Result<(), Error> {
        self.command(&[0x02, 0xFF, 0xFF])?;
        self.command(&[0x80, 0x01])?;
        self.command(&[0x82, 0x00, 0x00, 0x00])
    }

    /// Returns a finished capture, if there is one, and listens again.
    pub fn poll(&mut self) -> Result<Option<Capture>, Error> {
        if self.irq.is_low().map_err(|_| Error::Pin)? {
            return Ok(None);
        }
        let mut status = [0; 4]; // status, flags, level at the sync word, average level
        self.transfer(&[0x14], &mut status)?;
        let mut place = [0; 3]; // status, length, start
        self.transfer(&[0x13], &mut place)?;
        let mut capture = Capture { bytes: [0; CAPTURE], rssi_dbm: -i16::from(status[2]) / 2 };
        self.transfer(&[0x1E, place[2], 0], &mut capture.bytes)?;
        self.listen()?;
        Ok(Some(capture))
    }
}
