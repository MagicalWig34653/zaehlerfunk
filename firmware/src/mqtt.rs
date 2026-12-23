//! Sends the meters to the MQTT server. Everything here runs in one thread, so a slow server delays nothing else.
//!
//! Uses the C client directly: the wrapper of esp-idf-svc panics when a server sends a topic that is not UTF-8.
use std::{
    ffi::{CStr, CString, c_void},
    ptr,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};

use anyhow::{Result, ensure};
use esp_idf_svc::sys::{self, esp};
use zaehlerfunk::{
    api::Shared,
    home_assistant::{Batch, Message, OFFLINE, STATUS_TOPIC},
    lock,
    mqtt::{Failure, Link, Settings},
};

const WILL_TOPIC: &CStr = c"zaehlerfunk/status";
/// mbedTLS: certificate not valid for this server, or no matching authority in the built-in list.
const CERTIFICATE_ERRORS: [i32; 2] = [0x2700, 0x3000];
const WILL: &CStr = c"offline";

pub fn run(shared: Arc<Shared>) {
    let mut connection = start(&shared);
    loop {
        if shared.link.restart.load(Relaxed) {
            drop(connection.take()); // the old one says goodbye before the new one appears
            shared.link.reset();
            // Until here the page ignores the status, which was still the one of the old connection.
            shared.link.restart.store(false, Relaxed);
            connection = start(&shared);
        }
        if let Some(connection) = connection.as_ref().filter(|_| shared.link.connected.load(Relaxed)) {
            send_next(&shared, connection);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn start(shared: &Arc<Shared>) -> Option<Connection> {
    shared.link.reset();
    let settings = lock(&shared.settings).clone();
    if !settings.enabled || settings.host.is_empty() {
        return None;
    }
    Connection::new(shared.clone(), &settings)
        .inspect_err(|e| {
            log::warn!("MQTT does not start: {e}");
            shared.link.on_failure(Failure::Settings);
        })
        .ok()
}

/// Sends what is due for one meter. No lock is held meanwhile.
fn send_next(shared: &Shared, connection: &Connection) {
    let send = |batch: &Batch| batch.messages.iter().all(|m| connection.enqueue(m));
    if shared.link.fresh.swap(false, Relaxed) {
        let batch = lock(&shared.meters).start_over();
        if !send(&batch) {
            shared.link.fresh.store(true, Relaxed);
        }
        return;
    }
    let batch = lock(&shared.meters).next_batch();
    if let Some(batch) = batch
        && !send(&batch)
    {
        lock(&shared.meters).give_back(&batch);
    }
}

struct Connection {
    client: sys::esp_mqtt_client_handle_t,
    /// Lives longer than the client, whose events point to it.
    shared: Arc<Shared>,
    /// The client keeps pointers into these.
    _texts: Vec<CString>,
}

impl Connection {
    fn new(shared: Arc<Shared>, settings: &Settings) -> Result<Self> {
        let texts = [&settings.host, &settings.user, &settings.password, &settings.ca]
            .into_iter()
            .map(|t| CString::new(t.as_str()))
            .collect::<Result<Vec<_>, _>>()?;
        let pointer = |i: usize| if texts[i].is_empty() { ptr::null() } else { texts[i].as_ptr() };

        let mut c = sys::esp_mqtt_client_config_t::default();
        c.broker.address.hostname = pointer(0);
        c.broker.address.port = settings.port.into();
        c.broker.address.transport = if settings.tls {
            sys::esp_mqtt_transport_t_MQTT_TRANSPORT_OVER_SSL
        } else {
            sys::esp_mqtt_transport_t_MQTT_TRANSPORT_OVER_TCP
        };
        if settings.tls && settings.ca.is_empty() {
            c.broker.verification.crt_bundle_attach = Some(sys::esp_crt_bundle_attach);
        } else if settings.tls {
            c.broker.verification.certificate = pointer(3);
        }
        c.credentials.username = pointer(1);
        c.credentials.authentication.password = pointer(2);
        c.session.last_will.topic = WILL_TOPIC.as_ptr();
        c.session.last_will.msg = WILL.as_ptr();
        c.session.last_will.qos = 1;
        c.session.last_will.retain = 1;
        c.session.keepalive = 30;
        c.network.reconnect_timeout_ms = 15_000;
        c.network.timeout_ms = 5_000;
        c.outbox.limit = 32_768;

        // SAFETY: all pointers in `c` refer to constants or to `texts`, which is kept until the client is gone.
        let client = unsafe { sys::esp_mqtt_client_init(&c) };
        ensure!(!client.is_null(), "settings refused");
        let connection = Self { client, shared, _texts: texts };
        let link = ptr::from_ref(&connection.shared.link).cast_mut().cast::<c_void>();
        // SAFETY: `link` lies inside the `Arc` that `connection` holds until the client is destroyed.
        esp!(unsafe { sys::esp_mqtt_client_register_event(client, sys::esp_mqtt_event_id_t_MQTT_EVENT_ANY, Some(on_event), link) })?;
        // SAFETY: the client was created above.
        esp!(unsafe { sys::esp_mqtt_client_start(client) })?;
        Ok(connection)
    }

    fn enqueue(&self, message: &Message) -> bool {
        let Ok(topic) = CString::new(message.topic.as_str()) else { return true }; // can never be sent
        let payload = message.payload.as_bytes();
        // The client takes a length of zero as "measure it yourself" unless the pointer is null.
        let data = if payload.is_empty() { ptr::null() } else { payload.as_ptr() };
        // SAFETY: the client lives as long as `self` and copies topic and payload.
        unsafe { sys::esp_mqtt_client_enqueue(self.client, topic.as_ptr(), data.cast(), payload.len() as i32, 1, 1, true) >= 0 }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the client is valid until `destroy`, which also ends its task, so no event follows.
        unsafe {
            if self.shared.link.connected.load(Relaxed) {
                // A regular goodbye does not trigger the last will, so say it here.
                sys::esp_mqtt_client_publish(self.client, WILL_TOPIC.as_ptr(), WILL.as_ptr(), WILL.count_bytes() as i32, 0, 1);
            }
            sys::esp_mqtt_client_stop(self.client);
            sys::esp_mqtt_client_destroy(self.client);
        }
    }
}

const _: () = {
    assert!(const_equal(WILL_TOPIC.to_bytes(), STATUS_TOPIC.as_bytes()));
    assert!(const_equal(WILL.to_bytes(), OFFLINE.as_bytes()));
};

const fn const_equal(a: &[u8], b: &[u8]) -> bool {
    let mut i = 0;
    while i < a.len() && i < b.len() && a[i] == b[i] {
        i += 1;
    }
    i == a.len() && i == b.len()
}

/// Runs in the task of the MQTT client.
extern "C" fn on_event(link: *mut c_void, _: sys::esp_event_base_t, id: i32, data: *mut c_void) {
    // SAFETY: registered with a pointer to the `Link` that outlives the client.
    let link = unsafe { &*link.cast::<Link>() };
    #[allow(non_upper_case_globals)]
    match id {
        sys::esp_mqtt_event_id_t_MQTT_EVENT_CONNECTED => {
            log::info!("MQTT connected");
            link.on_connected();
        }
        sys::esp_mqtt_event_id_t_MQTT_EVENT_DISCONNECTED => link.on_disconnected(),
        sys::esp_mqtt_event_id_t_MQTT_EVENT_ERROR => {
            // SAFETY: the client passes a valid event, and valid error details or null, during the call.
            let error = unsafe { data.cast::<sys::esp_mqtt_event_t>().as_ref().and_then(|e| e.error_handle.as_ref()) };
            let Some(error) = error else { return };
            link.on_failure(if error.error_type == sys::esp_mqtt_error_type_t_MQTT_ERROR_TYPE_CONNECTION_REFUSED {
                Failure::Refused
            } else if error.esp_tls_cert_verify_flags != 0 || CERTIFICATE_ERRORS.contains(&error.esp_tls_stack_err.abs()) {
                Failure::Certificate
            } else if error.esp_tls_stack_err != 0 {
                Failure::Encryption
            } else {
                Failure::Unreachable
            });
        }
        _ => {}
    }
}
