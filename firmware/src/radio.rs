//! Receives telegrams, prints them on USB and hands them to the gateway.
use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use esp_idf_svc::hal::{
    delay::{Delay, FreeRtos},
    gpio::{InputPin, OutputPin, PinDriver, Pull},
    spi::{SPI2, SpiBusDriver, SpiConfig, SpiDriver, SpiDriverConfig},
    task::watchdog::{TWDTConfig, TWDTDriver, WatchdogSubscription},
    units::FromValueType,
};
use log::{info, warn};
use zaehlerfunk::{api::Shared, frame::parse_mode_c, lock};

use crate::sx1262::{self, Radio};

/// The chip may have lost its settings after this time without reception; starting it again does no harm.
const SILENCE: Duration = Duration::from_secs(5 * 60);

/// Connections of the Heltec V4 pinout.
pub struct Parts<Out, In> {
    pub spi: SPI2<'static>,
    pub watchdog: esp_idf_svc::hal::task::watchdog::TWDT<'static>,
    pub clock: Out,
    pub data_out: Out,
    pub data_in: In,
    pub select: Out,
    pub reset: Out,
    pub busy: In,
    pub irq: In,
    pub amplifier_supply: Out,
    pub amplifier_enable: Out,
    pub amplifier_transmit: Out,
}

struct Hex<'a>(&'a [u8]);
impl fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

/// Only returns when the connections cannot be set up. Without `shared` the telegrams still appear on USB.
pub fn run<Out, In>(parts: Parts<Out, In>, shared: Option<Arc<Shared>>) -> Result<()>
where
    Out: OutputPin + 'static,
    In: InputPin + 'static,
{
    // Antenna amplifier: supply first, then enable; the last pin low means "receive".
    let mut supply = PinDriver::output(parts.amplifier_supply)?;
    supply.set_high()?;
    FreeRtos::delay_ms(2);
    let mut enable = PinDriver::output(parts.amplifier_enable)?;
    enable.set_high()?;
    let mut transmit = PinDriver::output(parts.amplifier_transmit)?;
    transmit.set_low()?;

    let bus = SpiDriver::new(parts.spi, parts.clock, parts.data_out, Some(parts.data_in), &SpiDriverConfig::new())?;
    let mut radio = Radio {
        spi: SpiBusDriver::new(bus, &SpiConfig::new().baudrate(2.MHz().into()))?,
        cs: PinDriver::output(parts.select)?,
        reset: PinDriver::output(parts.reset)?,
        busy: PinDriver::input(parts.busy, Pull::Floating)?,
        irq: PinDriver::input(parts.irq, Pull::Floating)?,
        delay: Delay::new_default(),
    };
    let mut watchdog = TWDTDriver::new(parts.watchdog, &TWDTConfig::default())?;
    let mut alive = watchdog.watch_current_task()?;
    loop {
        alive.feed()?;
        match radio.init() {
            Ok(errors) => info!("Radio listening, errors 0x{errors:04X}"),
            Err(e) => {
                warn!("Radio does not start: {e:?}");
                FreeRtos::delay_ms(1000);
                continue;
            }
        }
        let error = listen(&mut radio, &mut alive, shared.as_deref());
        warn!("Radio restarts: {error:?}");
        FreeRtos::delay_ms(100);
    }
}

fn listen<S, C, R, B, I, D>(radio: &mut Radio<S, C, R, B, I, D>, alive: &mut WatchdogSubscription, shared: Option<&Shared>) -> sx1262::Error
where
    S: embedded_hal::spi::SpiBus,
    C: embedded_hal::digital::OutputPin,
    R: embedded_hal::digital::OutputPin,
    B: embedded_hal::digital::InputPin,
    I: embedded_hal::digital::InputPin,
    D: embedded_hal::delay::DelayNs,
{
    let (mut valid, mut refused, mut report, mut heard) = (0u32, 0u32, Instant::now(), Instant::now());
    loop {
        let _ = alive.feed(); // if this ever fails, the watchdog restarts the board
        match radio.poll() {
            Ok(None) if heard.elapsed() > SILENCE => return sx1262::Error::Silent,
            Ok(None) => FreeRtos::delay_ms(1),
            Ok(Some(capture)) => match parse_mode_c(&capture.bytes) {
                Ok(frame) => {
                    heard = Instant::now();
                    valid = valid.wrapping_add(1);
                    // The Mac app reads this line.
                    info!("TLG mode=C1 rssi={} id={:08X} hex={}", capture.rssi_dbm, frame.id(), Hex(frame.bytes()));
                    if let Some(shared) = shared {
                        lock(&shared.meters).on_telegram(frame.bytes(), capture.rssi_dbm, crate::now_ms());
                    }
                }
                Err(_) => refused = refused.wrapping_add(1),
            },
            Err(e) => return e,
        }
        if report.elapsed() > Duration::from_secs(60) {
            info!("STAT valid={valid} refused={refused}");
            report = Instant::now();
        }
    }
}
