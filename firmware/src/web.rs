//! Connects the web server of ESP-IDF with the API.
use std::{
    ffi::{CStr, c_void},
    net::{IpAddr, Ipv6Addr},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use esp_idf_svc::{
    handle::RawHandle,
    http::{
        self,
        server::{Configuration, EspHttpConnection, EspHttpServer},
    },
    sys::{self, EspError, httpd_req_to_sockfd, lwip_shutdown},
};
use zaehlerfunk::api::{Api, Content, MAX_BODY, Method, Request, Response};

const PAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html.gz"));
const PAGE_POLICY: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; \
    img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const BODY_TIME: Duration = Duration::from_secs(5);
/// Longer than any proper request takes.
const STUCK_AFTER: Duration = Duration::from_secs(12);
const MAX_CLIENTS: usize = 5;
/// lwIP: no more receiving.
const SHUT_RD: i32 = 0;
/// lwIP: ends a running write as well.
const SHUT_RDWR: i32 = 2;

/// Starts the server for as long as the board runs.
pub fn start(api: Api) -> Result<()> {
    let mut server = EspHttpServer::new(&Configuration {
        stack_size: 12288,
        max_open_sockets: MAX_CLIENTS,
        max_uri_handlers: 2,
        uri_match_wildcard: true,
        ..Default::default()
    })?;
    let api = Arc::new(Mutex::new(api));
    for (method, idf_method) in [(Method::Get, http::Method::Get), (Method::Post, http::Method::Post)] {
        let api = api.clone();
        server.fn_handler("/*", idf_method, move |mut request| serve(&api, method, request.connection()))?;
    }
    let handle = server.handle() as usize; // a number, because pointers cannot be given to threads
    std::mem::forget(server);
    crate::spawn(c"web_guard", 6, 4096, move || guard(handle as sys::httpd_handle_t))
}

/// The server handles one request after the other and waits for as long as a client sends its headers or
/// takes the answer bit by bit. This notices that the server is stuck and ends the open connections; browsers simply connect again.
fn guard(server: sys::httpd_handle_t) -> ! {
    static ALIVE: AtomicBool = AtomicBool::new(true);
    extern "C" fn alive(_: *mut c_void) {
        ALIVE.store(true, Relaxed);
    }
    loop {
        // SAFETY: the server is never stopped, and `alive` uses nothing but a static value.
        if ALIVE.swap(false, Relaxed) && unsafe { sys::httpd_queue_work(server, Some(alive), ptr::null_mut()) } != sys::ESP_OK {
            ALIVE.store(true, Relaxed); // try again
        }
        std::thread::sleep(STUCK_AFTER);
        if ALIVE.load(Relaxed) {
            continue;
        }
        log::warn!("A slow request blocked the web server, connections closed");
        let mut sockets = [0; MAX_CLIENTS];
        let mut count = sockets.len();
        // SAFETY: the list has `count` places. A stuck server closes no sockets, so the numbers stay valid.
        unsafe {
            if sys::httpd_get_client_list(server, &mut count, sockets.as_mut_ptr()) == sys::ESP_OK {
                sockets.iter().take(count).for_each(|&socket| _ = lwip_shutdown(socket, SHUT_RDWR));
            }
        }
        ALIVE.store(true, Relaxed); // ask again, in case the last question got lost
    }
}

fn serve(api: &Mutex<Api>, method: Method, connection: &mut EspHttpConnection) -> Result<(), EspError> {
    let raw = connection.handle();
    // The wrapper's `uri()` panics on bytes that are not UTF-8, which anyone could send.
    // SAFETY: the server keeps the request valid while this handler runs and ends the URI with a zero byte.
    let (length, uri) = unsafe { ((*raw).content_len, CStr::from_ptr((*raw).uri.as_ptr()).to_string_lossy().into_owned()) };
    let address = connection.raw_connection()?.source_ipv6().unwrap_or(Ipv6Addr::UNSPECIFIED);
    let address = address.to_ipv4_mapped().map_or(IpAddr::V6(address), IpAddr::V4);
    let [host, content_type, cookie, authorization] =
        ["Host", "Content-Type", "Cookie", "Authorization"].map(|name| connection.header(name).map(str::to_owned));

    // A GET needs no body; whatever comes along stays unread.
    let body = if method == Method::Post { read_body(connection, length) } else { Some(Vec::new()) };
    let unread = length > 0 && body.as_ref().is_none_or(Vec::is_empty);
    let request = Request {
        method,
        uri: &uri,
        address,
        host: host.as_deref(),
        content_type: content_type.as_deref(),
        cookie: cookie.as_deref(),
        authorization: authorization.as_deref(),
        body: body.as_deref(),
    };
    let response = zaehlerfunk::lock(api).handle(&request, crate::now_ms());
    if response.status == 429 {
        log::warn!("Too many wrong passwords from {address}");
    }
    let sent = send(connection, &response);
    if unread {
        // The server would wait for the rest as long as the client likes; now it closes the connection.
        // SAFETY: the request is valid while this handler runs; the call only takes the socket number.
        unsafe { lwip_shutdown(httpd_req_to_sockfd(raw), SHUT_RD) };
    }
    sent
}

/// `None` when the body is too long or does not arrive in time.
fn read_body(connection: &mut EspHttpConnection, length: usize) -> Option<Vec<u8>> {
    if length > MAX_BODY {
        return None;
    }
    let start = Instant::now();
    let mut body = vec![0; length];
    let mut read = 0;
    while read < length {
        match connection.read(&mut body[read..]) {
            Ok(n) if n > 0 && start.elapsed() < BODY_TIME => read += n,
            _ => return None,
        }
    }
    Some(body)
}

fn send(connection: &mut EspHttpConnection, response: &Response) -> Result<(), EspError> {
    let mut headers = vec![
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
        ("Referrer-Policy", "no-referrer"),
    ];
    let content = match &response.content {
        Content::Page => {
            headers.extend([
                ("Content-Type", "text/html; charset=utf-8"),
                ("Content-Encoding", "gzip"),
                ("Content-Security-Policy", PAGE_POLICY),
            ]);
            PAGE
        }
        Content::Json(text) => {
            headers.push(("Content-Type", "application/json"));
            text.as_bytes()
        }
    };
    if let Some(cookie) = &response.cookie {
        headers.push(("Set-Cookie", cookie));
    }
    let message = match response.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        507 => "Insufficient Storage",
        _ => "Internal Server Error",
    };
    connection.initiate_response(response.status, Some(message), &headers)?;
    connection.write_all(content)?;
    Ok(())
}
