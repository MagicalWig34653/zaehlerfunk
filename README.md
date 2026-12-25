# Zählerfunk

**Read your own water and heat meters over the air with a cheap ESP32-S3 LoRa board, and send them to
Home Assistant.** A standalone wireless M-Bus (wM-Bus) receiver in Rust: the board receives, decrypts and
decodes by itself. No USB stick, no cloud, no extra server.

*Deutsch: Funk-Wasserzähler und Wärmezähler (wM-Bus, z. B. von Qundis) mit einem ESP32-Board selbst
auslesen und in Home Assistant anzeigen. Die Weboberfläche ist auf Deutsch.*

- Web page (in German) protected by a password: every meter in range, signal strength, readings, keys
- Home Assistant finds your meters by itself (MQTT discovery), over MQTT or MQTTS with certificate check
- REST API for scripts
- Receives only: the radio driver has no transmit command

## What it supports

| | |
|---|---|
| Board | Heltec WiFi LoRa 32 V4 pinout (ESP32-S3 with PSRAM, 16 MB flash, SX1262). Tested on the Meshnology ESP32 LoRa V4. Boards with other pins need changes in `firmware/src/main.rs`. |
| Radio | wM-Bus mode C1, 868.95 MHz. **No T1 or S1.** Telegrams longer than about 220 bytes do not fit the receive buffer. |
| Meters | Qundis walk-by telegrams and OMS security mode 5 (AES-128-CBC). Tested with Qundis cold water, hot water and heat meters. |

Other devices show up with their number, but without readings.

**You need the AES key of each meter.** Ask your metering company or landlord for it. This project does not
break or guess keys. Only decrypt meters that are yours.

## Install

You need Rust, Python 3, Git and a USB cable. Attach the antenna first.

```sh
cargo install espup espflash ldproxy
espup install --targets esp32s3 --export-file ~/.espup-export.sh
. ~/.espup-export.sh

git clone https://github.com/MagicalWig34653/zaehlerfunk && cd zaehlerfunk
cp secrets.example.yaml secrets.yaml     # enter your Wi-Fi name and password
cd firmware
cargo build --release                    # the first build downloads ESP-IDF
espflash flash --monitor target/xtensa-esp32s3-espidf/release/zaehlerfunk-firmware
```

Always run `espflash` in `firmware/`: `espflash.toml` there names the partition table.

Then open <http://zaehlerfunk.local> **right away: the first visitor chooses the password.** Enter the keys,
mark your meters as your own and, if you like, enter your MQTT server. Only your own meters are sent to Home
Assistant.

## REST API

Log in with HTTP Basic, user `admin` and your password. `POST` takes `application/json`.

| Request | Purpose |
|---|---|
| `GET /api/meters` | All meters with signal and readings |
| `POST /api/meters/<number>` | Change `name`, `own` or `key` (32 hex digits, empty removes it) |
| `GET /api/mqtt`, `POST /api/mqtt` | MQTT settings and connection state |

Keys and the MQTT password are never returned.

## Security, and its limits

- Use it in your home network only. The web page is plain HTTP, like on many smart home devices.
- Keys, MQTT password and Wi-Fi password are stored unencrypted on the board. Whoever holds the board can read them.
- wM-Bus telegrams carry no signature. A jump in a reading only counts once it is confirmed for five minutes.
- The expiry date of MQTT certificates is not checked, because the board has no clock.
- The firmware image contains your Wi-Fi password. Do not share images you built.

Forgot the password? Erase the stored settings, including all keys, and start over:
`espflash erase-region 0xF90000 0x70000`

Please report security problems privately under *Security → Report a vulnerability*.

## Development

- `core/`: all the logic (telegrams, decryption, storage format, login, API, Home Assistant). No `unsafe`,
  runs and tests on any computer: `cd core && cargo test`
- `firmware/`: connects the logic with the board, based on ESP-IDF
- `web/page.html`: the web page, one file without dependencies
- `web/e2e/`: browser tests of the page against the real API with invented meters, and pictures of every view:
  `cd web/e2e && npm ci && npx playwright install chromium && npm test`

`--features test-storage` uses a separate storage area, so tests on the board leave the real settings alone.
`--features erase-test-storage` empties that area at every start.

Never put real keys, meter numbers, readings or recorded telegrams into code, tests or issues.

## License

[AGPL-3.0-only](LICENSE). `firmware/src/sx1262.rs` is GPL-3.0-or-later, see [NOTICE](NOTICE).
