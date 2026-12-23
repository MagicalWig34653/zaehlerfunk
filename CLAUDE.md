# Zählerfunk

- Public repository: no real keys, meter numbers, readings, recorded telegrams, Wi-Fi data or private paths. Tests use invented meters (`999999xx`).
- Code, comments and logs in English; the web page is German.
- The radio only receives. Never add a transmit command.
- Never erase `nvs` on a real board; test on the board with `--features test-storage`.
- Keep the storage format, existing boards must keep their settings.
- Checks: `cd core && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`; firmware: `cd firmware && cargo build --release`.
