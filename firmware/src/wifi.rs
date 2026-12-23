//! Joins the Wi-Fi network from `secrets.yaml` and stays there.
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use esp_idf_svc::{
    eventloop::EspSystemEventLoop,
    hal::{modem::Modem, reset},
    mdns::EspMdns,
    wifi::{AuthMethod, ClientConfiguration, Configuration, EspWifi, PmfConfiguration, PowerSaveMode, WifiEvent},
};

const SSID: &str = include_str!(concat!(env!("OUT_DIR"), "/wifi_ssid"));
const PASSWORD: &str = include_str!(concat!(env!("OUT_DIR"), "/wifi_password"));
/// Without Wi-Fi for this long the board starts again, in case only that helps.
pub const PATIENCE: Duration = Duration::from_secs(15 * 60);

pub fn start(modem: Modem<'static>) -> Result<EspWifi<'static>> {
    // Without storage: the access data come with the firmware and need no second copy.
    let events = EspSystemEventLoop::take()?;
    // Kept for as long as the board runs.
    std::mem::forget(events.subscribe::<WifiEvent, _>(|event| {
        if let WifiEvent::StaDisconnected(info) = event {
            log::warn!("Wi-Fi connection ended, reason {}", info.reason());
        }
    })?);
    let mut wifi = EspWifi::new(modem, events, None)?;
    wifi.set_configuration(&Configuration::Client(ClientConfiguration {
        ssid: SSID.try_into().map_err(|_| anyhow!("Wi-Fi name too long"))?,
        password: PASSWORD.try_into().map_err(|_| anyhow!("Wi-Fi password too long"))?,
        auth_method: if PASSWORD.is_empty() { AuthMethod::None } else { AuthMethod::WPA2Personal },
        pmf_cfg: PmfConfiguration::Capable { required: false },
        ..Default::default()
    }))?;
    wifi.start()?;
    // The board has mains power. While saving power it answered so late that the router ended the connection.
    wifi.set_power_save(PowerSaveMode::None)?;
    Ok(wifi)
}

/// Makes the board reachable as zaehlerfunk.local as long as the returned value lives.
pub fn announce() -> Result<EspMdns> {
    let mut mdns = EspMdns::take()?;
    mdns.set_hostname("zaehlerfunk")?;
    mdns.set_instance_name("Zählerfunk")?;
    mdns.add_service(None, "_http", "_tcp", 80, &[])?;
    Ok(mdns)
}

/// Connects again whenever the connection is lost.
pub fn supervise(mut wifi: EspWifi<'static>) -> ! {
    let mut online = false;
    let mut last_online = Instant::now();
    let mut last_try = None::<Instant>;
    loop {
        let up = wifi.is_up().unwrap_or(false);
        if up != online {
            online = up;
            match wifi.sta_netif().get_ip_info() {
                Ok(info) if up => log::info!("Wi-Fi connected, http://{}", info.ip),
                _ => log::warn!("Wi-Fi lost"),
            }
        }
        if up {
            last_online = Instant::now();
            last_try = None; // after a loss connect again at once
        } else if last_online.elapsed() > PATIENCE {
            log::error!("No Wi-Fi for 15 minutes, restarting");
            reset::restart();
        } else {
            // Errors only mean that an attempt is still running.
            if wifi.is_connected().unwrap_or(false) {
                // Joined, but no address yet.
                if last_try.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(40) {
                    let _ = wifi.disconnect();
                    last_try = None;
                }
            } else if last_try.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
                let _ = wifi.connect();
                last_try = Some(Instant::now());
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}
