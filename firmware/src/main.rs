//! Receives wM-Bus telegrams and offers the meters on a web page, as REST API and over MQTT.
//!
//! This part only connects the hardware and ESP-IDF; the logic is in the crate `zaehlerfunk` (`../core`).
//! Radio, web page, MQTT and Wi-Fi run independently, so a fault in one does not stop the others.
mod mqtt;
mod radio;
mod storage;
mod sx1262;
mod web;
mod wifi;

use std::sync::Arc;

use anyhow::{Result, anyhow};
use esp_idf_svc::{
    hal::{
        gpio::{AnyInputPin, AnyOutputPin},
        peripherals::Peripherals,
        reset,
        task::thread::ThreadSpawnConfiguration,
    },
    sys::{esp_fill_random, esp_timer_get_time},
};
use log::{error, info};
use zaehlerfunk::{
    api::{Api, Shared},
    lock,
    storage::Storage,
};

/// Since the board started. The system time would go on counting across a restart.
fn now_ms() -> u64 {
    // SAFETY: only reads a timer that runs from the start.
    unsafe { esp_timer_get_time() as u64 / 1000 }
}

fn random(out: &mut [u8]) {
    // SAFETY: writes exactly the given number of bytes into the slice.
    unsafe { esp_fill_random(out.as_mut_ptr().cast(), out.len()) };
}

fn spawn(name: &'static std::ffi::CStr, priority: u8, stack: usize, run: impl FnOnce() + Send + 'static) -> Result<()> {
    ThreadSpawnConfiguration { name: Some(name), priority, stack_size: stack, ..Default::default() }.set()?;
    std::thread::Builder::new().stack_size(stack).spawn(run)?;
    Ok(())
}

fn load() -> Result<(Arc<Shared>, Api)> {
    let storage: Arc<dyn Storage> = Arc::new(storage::Flash::open()?);
    let shared = Arc::new(Shared::load(storage.clone()).map_err(|_| anyhow!("stored meters are not readable"))?);
    let api = Api::new(shared.clone(), storage, Box::new(random));
    info!("Loaded {} meters, password {}", lock(&shared.meters).len(), if api.is_new() { "not set" } else { "set" });
    Ok((shared, api))
}

fn main() -> Result<()> {
    esp_idf_svc::sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    let p = Peripherals::take()?;
    // Without storage there is neither a password nor a key, so only the receiver runs.
    let (shared, api) = load().inspect_err(|e| error!("Storage not available: {e}")).ok().unzip();

    let parts = radio::Parts::<AnyOutputPin, AnyInputPin> {
        spi: p.spi2,
        watchdog: p.twdt,
        clock: p.pins.gpio9.into(),
        data_out: p.pins.gpio10.into(),
        data_in: p.pins.gpio11.into(),
        select: p.pins.gpio8.into(),
        reset: p.pins.gpio12.into(),
        busy: p.pins.gpio13.into(),
        irq: p.pins.gpio14.into(),
        amplifier_supply: p.pins.gpio7.into(),
        amplifier_enable: p.pins.gpio2.into(),
        amplifier_transmit: p.pins.gpio46.into(),
    };
    let for_radio = shared.clone();
    let started = spawn(c"radio", 7, 8192, move || {
        if let Err(e) = radio::run(parts, for_radio) {
            error!("Radio not available: {e}");
        }
    });
    if let Err(e) = started {
        error!("Radio not started: {e}");
    }

    let wifi = match wifi::start(p.modem) {
        Ok(wifi) => wifi,
        Err(e) => {
            error!("Wi-Fi not available: {e}");
            std::thread::sleep(wifi::PATIENCE);
            reset::restart();
        }
    };
    let _mdns = wifi::announce().inspect_err(|e| error!("Name zaehlerfunk.local not available: {e}"));
    if let Some(Err(e)) = api.map(web::start) {
        error!("Web page not available: {e}");
    }
    if let Some(Err(e)) = shared.map(|shared| spawn(c"mqtt", 4, 8192, move || mqtt::run(shared))) {
        error!("MQTT not started: {e}");
    }
    wifi::supervise(wifi)
}
