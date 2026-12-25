//! The real API and web page on localhost with invented meters, for the browser tests in `web/e2e`.
//! `PREVIEW=1 cargo test --lib preview_server -- --ignored --nocapture`, ends when its input closes.
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex, atomic::AtomicU8, atomic::Ordering::Relaxed},
    time::Instant,
};

use serde_json::{Map, Value, json};

use crate::{
    api::{Api, Content, Method, Request, Shared},
    decode::tests::{KEY, heat, water, with_length},
    lock,
    storage::MemoryStorage,
    to_hex,
};

const PAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../web/page.html");

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn seed(shared: &Shared, kind: &str) {
    let mut meters = lock(&shared.meters);
    if kind == "empty" {
        return;
    }
    meters.on_telegram(&water(123_456), -55, 0);
    meters.change("99999901", &map(json!({ "key": to_hex(&KEY), "name": "Küche kalt" }))).unwrap();
    meters.on_telegram(&heat(), -70, 0);
    let strangers = if kind == "many" { 40 } else { 2 };
    for n in 0..strangers {
        let mut frame = vec![0, 0x44, 0x93, 0x44];
        frame.extend((0x9999_9950_u32 + n / 10 * 16 + n % 10).to_le_bytes());
        frame.extend([1, 8, 0x78, 0]);
        meters.on_telegram(&with_length(frame), -80 - (n % 15) as i16, 0);
    }
}

fn answer(stream: TcpStream, api: &Mutex<Api>, start: Instant) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let (method, uri) = (words.next().unwrap_or_default().to_owned(), words.next().unwrap_or_default().to_owned());
    let (mut host, mut content_type, mut cookie, mut length) = (None, None, None, 0);
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let Some((name, value)) = header.split_once(':') else { break };
        let value = value.trim().to_owned();
        match name.to_ascii_lowercase().as_str() {
            "host" => host = Some(value),
            "content-type" => content_type = Some(value),
            "cookie" => cookie = Some(value),
            "content-length" => length = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let response = lock(api).handle(
        &Request {
            method: if method == "POST" { Method::Post } else { Method::Get },
            uri: &uri,
            address: [127, 0, 0, 1].into(),
            host: host.as_deref(),
            content_type: content_type.as_deref(),
            cookie: cookie.as_deref(),
            authorization: None,
            body: Some(&body),
        },
        start.elapsed().as_millis() as u64,
    );
    let (kind, content) = match response.content {
        Content::Page => ("text/html; charset=utf-8", std::fs::read_to_string(PAGE)?),
        Content::Json(text) => ("application/json", text),
    };
    let set_cookie = response.cookie.map(|c| format!("Set-Cookie: {c}\r\n")).unwrap_or_default();
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 {} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{set_cookie}Connection: close\r\n\r\n{content}",
        response.status,
        content.len()
    )
}

#[test]
#[ignore = "server for the browser tests"]
fn preview_server() {
    // `cargo test -- --ignored` without the variable must not hang.
    if std::env::var_os("PREVIEW").is_none() {
        return;
    }
    let storage = Arc::new(MemoryStorage::default());
    let shared = Arc::new(Shared::load(storage.clone()).unwrap());
    let next = AtomicU8::new(1);
    let random = Box::new(move |out: &mut [u8]| out.fill_with(|| next.fetch_add(1, Relaxed)));
    let api = Arc::new(Mutex::new(Api::new(shared.clone(), storage, random)));
    // After the password was looked up: stored meters without one would count as a storage fault.
    seed(&shared, &std::env::var("SEED").unwrap_or_default());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!("\nPORT {}", listener.local_addr().unwrap().port());
    std::thread::spawn(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        std::process::exit(0);
    });
    let start = Instant::now();
    for stream in listener.incoming().flatten() {
        let api = api.clone();
        std::thread::spawn(move || answer(stream, &api, start));
    }
}
