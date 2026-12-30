//! The C API. `include/kanade.h` documents it, and what it asks of callers is
//! what the unsafe code here relies on.
#![expect(
    clippy::missing_safety_doc,
    reason = "the header says what each function expects"
)]
#![expect(
    missing_debug_implementations,
    reason = "C cannot print them, and one holds a password"
)]

mod config;
mod libcronet;
mod log;

use std::ffi::{CStr, CString, c_char, c_void};
use std::mem::offset_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::time::Duration;

use kanade_client::lan::Device;
use kanade_client::{ErrorKind, Running};
use tokio::runtime::{Builder, Runtime};

use config::Config;

const API_VERSION: u32 = 1;

/// How long to wait for a thread that is resolving a name.
const RESOLVER: Duration = Duration::from_secs(1);

type Status = i32;
const OK: Status = 0;
const ARGUMENT: Status = 1;
const CONFIG: Status = 2;
const LISTEN: Status = 3;
const LIBCRONET: Status = 4;
const UNREACHABLE: Status = 5;
const REFUSED: Status = 6;
const INTERNAL: Status = 7;

/// A status that is not `OK`, and why.
pub struct Failure(Status, String);

impl Failure {
    fn argument(why: impl ToString) -> Self {
        Self(ARGUMENT, why.to_string())
    }

    fn config(why: impl ToString) -> Self {
        Self(CONFIG, why.to_string())
    }
}

impl From<kanade_client::Error> for Failure {
    fn from(error: kanade_client::Error) -> Self {
        let status = match error.kind() {
            ErrorKind::Config => CONFIG,
            ErrorKind::Listen => LISTEN,
            ErrorKind::Libcronet => LIBCRONET,
            ErrorKind::Unreachable => UNREACHABLE,
            ErrorKind::Refused => REFUSED,
            _ => INTERNAL,
        };
        Self(status, error.to_string())
    }
}

/// Run the body of a function. A panic must not get into the caller's code.
///
/// # Safety
/// `error` is null or takes a pointer.
unsafe fn guard(error: *mut *mut c_char, body: impl FnOnce() -> Result<(), Failure>) -> Status {
    let result = catch_unwind(AssertUnwindSafe(body))
        .unwrap_or_else(|_| Err(Failure(INTERNAL, "a mistake in kanade: it panicked".into())));
    let (status, message) = match result {
        Ok(()) => (OK, ptr::null_mut()),
        Err(Failure(status, why)) if !error.is_null() => {
            let why = CString::new(why.replace('\0', "?")).unwrap_or_default();
            (status, why.into_raw())
        }
        Err(Failure(status, _)) => (status, ptr::null_mut()),
    };
    if !error.is_null() {
        // SAFETY: the caller vouches for it.
        unsafe { error.write(message) };
    }
    status
}

/// Text that the caller frees, or null.
fn give(text: impl FnOnce() -> Option<String>) -> *mut c_char {
    let text = catch_unwind(AssertUnwindSafe(text)).ok().flatten();
    let text = text.and_then(|text| CString::new(text).ok());
    text.map_or(ptr::null_mut(), CString::into_raw)
}

/// # Safety
/// `text` is null or a C string that nobody changes during the call.
unsafe fn optional<'a>(text: *const c_char, what: &str) -> Result<Option<&'a str>, Failure> {
    if text.is_null() {
        return Ok(None);
    }
    // SAFETY: just checked, and the caller vouches for the rest.
    let text = unsafe { CStr::from_ptr(text) }.to_str();
    text.map(Some)
        .map_err(|_| Failure::argument(format!("{what} is not UTF-8")))
}

/// # Safety
/// As for [`optional`].
unsafe fn required<'a>(text: *const c_char, what: &str) -> Result<&'a str, Failure> {
    // SAFETY: the caller vouches for it.
    let text = unsafe { optional(text, what) }?;
    text.ok_or_else(|| Failure::argument(format!("{what} is NULL")))
}

/// # Safety
/// `config` is null or came from this library and has not been freed. Nobody
/// else uses it during the call.
unsafe fn change(
    config: *mut Config,
    body: impl FnOnce(&mut Config) -> Result<(), Failure>,
) -> Status {
    // SAFETY: no message goes anywhere. The caller vouches for the pointer.
    unsafe {
        guard(ptr::null_mut(), || {
            let config = config.as_mut();
            body(config.ok_or_else(|| Failure::argument("config is NULL"))?)
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kanade_api_version() -> u32 {
    API_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn kanade_version() -> *const c_char {
    const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "\0");
    VERSION.as_ptr().cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_string_free(text: *mut c_char) {
    if !text.is_null() {
        // SAFETY: it came from `into_raw` in `guard` or `give`.
        drop(unsafe { CString::from_raw(text) });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kanade_config_new() -> *mut Config {
    Box::into_raw(Box::new(Config::new()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_load(
    path: *const c_char,
    config: *mut *mut Config,
    error: *mut *mut c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        guard(error, || {
            let out = config
                .as_mut()
                .ok_or_else(|| Failure::argument("config is NULL"))?;
            *out = ptr::null_mut();
            let loaded = Config::load(required(path, "path")?)?;
            *out = Box::into_raw(Box::new(loaded));
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_free(config: *mut Config) {
    if !config.is_null() {
        // SAFETY: it came from `into_raw` in one of the two functions above.
        drop(unsafe { Box::from_raw(config) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_server(
    config: *mut Config,
    name: *const c_char,
    port: u16,
    username: *const c_char,
    password: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            let name = required(name, "name")?;
            let login = (
                required(username, "username")?,
                required(password, "password")?,
            );
            config.set_server(name, port, login)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_link(
    config: *mut Config,
    link: *const c_char,
    error: *mut *mut c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        guard(error, || {
            let config = config.as_mut();
            let config = config.ok_or_else(|| Failure::argument("config is NULL"))?;
            config.set_link(required(link, "link")?)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_server_ip(
    config: *mut Config,
    ip: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe { change(config, |config| config.set_ip(optional(ip, "ip")?)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_server_sni(
    config: *mut Config,
    sni: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            config.set_sni(optional(sni, "sni")?);
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_server_ca(
    config: *mut Config,
    path: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            config.set_ca(optional(path, "path")?);
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_loss(config: *mut Config, loss: i32) -> Status {
    // SAFETY: the pointer is as the header demands.
    unsafe { change(config, |config| config.set_loss(loss)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_max_connections(
    config: *mut Config,
    count: u32,
) -> Status {
    // SAFETY: the pointer is as the header demands.
    unsafe {
        change(config, |config| {
            config.set_max_connections(count);
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_idle_timeout(
    config: *mut Config,
    timeout_ms: u32,
) -> Status {
    // SAFETY: the pointer is as the header demands.
    unsafe {
        change(config, |config| {
            config.set_idle_timeout(Duration::from_millis(timeout_ms.into()));
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_memory_limit(config: *mut Config, bytes: u64) -> Status {
    // SAFETY: the pointer is as the header demands.
    unsafe { change(config, |config| config.set_memory_limit(bytes)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_libcronet(
    config: *mut Config,
    path: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            config.set_libcronet(optional(path, "path")?);
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_add_socks5(
    config: *mut Config,
    address: *const c_char,
    port: u16,
    username: *const c_char,
    password: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe { kanade_config_add_socks5_via(config, ptr::null(), address, port, username, password) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_add_socks5_via(
    config: *mut Config,
    network: *const c_char,
    address: *const c_char,
    port: u16,
    username: *const c_char,
    password: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            let network = optional(network, "network")?;
            let login = (
                optional(username, "username")?,
                optional(password, "password")?,
            );
            config.add_socks5(network, required(address, "address")?, port, login)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_add_forward(
    config: *mut Config,
    address: *const c_char,
    port: u16,
    target: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe { kanade_config_add_forward_via(config, ptr::null(), address, port, target) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_add_forward_via(
    config: *mut Config,
    network: *const c_char,
    address: *const c_char,
    port: u16,
    target: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            let network = optional(network, "network")?;
            let target = required(target, "target")?;
            config.add_forward(network, required(address, "address")?, port, target, false)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_add_forward_udp(
    config: *mut Config,
    address: *const c_char,
    port: u16,
    target: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe { kanade_config_add_forward_udp_via(config, ptr::null(), address, port, target) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_add_forward_udp_via(
    config: *mut Config,
    network: *const c_char,
    address: *const c_char,
    port: u16,
    target: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            let network = optional(network, "network")?;
            let target = required(target, "target")?;
            config.add_forward(network, required(address, "address")?, port, target, true)
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kanade_device_key_new() -> *mut c_char {
    give(|| Some(Device::generate().ok()?.secret()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_device_key_public(key: *const c_char) -> *mut c_char {
    give(|| {
        // SAFETY: the pointer is as the header demands.
        let key = unsafe { required(key, "key") }.ok()?;
        Some(key.parse::<Device>().ok()?.public().to_string())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_device_key(
    config: *mut Config,
    key: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            config.set_device_key(required(key, "key")?)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_add_network(
    config: *mut Config,
    id: *const c_char,
    key: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            config.add_network(required(id, "id")?, required(key, "key")?);
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_set_gateway(
    config: *mut Config,
    id: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            config.set_gateway(required(id, "id")?);
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_config_add_visitor(
    config: *mut Config,
    name: *const c_char,
    key: *const c_char,
    allow: *const c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        change(config, |config| {
            let (name, key) = (required(name, "name")?, required(key, "key")?);
            config.add_visitor(name, key, required(allow, "allow")?)
        })
    }
}

/// `kanade_client`.
pub struct Client {
    running: Running,
    /// See [`Config::networks`].
    networks: [Vec<Option<String>>; 3],
    /// Its own, so that a client brings its threads and takes them away.
    runtime: Runtime,
}

impl Client {
    fn start(config: &Config, timeout: Duration) -> Result<Self, Failure> {
        let networks = config.networks();
        let config = config.complete()?;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        let runtime = Builder::new_multi_thread()
            .worker_threads(threads)
            .thread_name("kanade")
            .enable_all()
            .build()
            .map_err(|e| Failure(INTERNAL, format!("no threads: {e}")))?;
        let started = runtime.block_on(async {
            let running = kanade_client::start(config).await?;
            if !timeout.is_zero()
                && let Err(e) = running.check(timeout).await
            {
                running.stop().await;
                return Err(e);
            }
            Ok(running)
        });
        match started {
            Ok(running) => Ok(Self {
                running,
                networks,
                runtime,
            }),
            Err(e) => {
                runtime.shutdown_timeout(RESOLVER);
                Err(e.into())
            }
        }
    }

    fn stop(self) {
        self.runtime.block_on(self.running.stop());
        self.runtime.shutdown_timeout(RESOLVER);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_start(
    config: *const Config,
    timeout_ms: u32,
    client: *mut *mut Client,
    error: *mut *mut c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        guard(error, || {
            let out = client
                .as_mut()
                .ok_or_else(|| Failure::argument("client is NULL"))?;
            *out = ptr::null_mut();
            let config = config
                .as_ref()
                .ok_or_else(|| Failure::argument("config is NULL"))?;
            let started = Client::start(config, Duration::from_millis(timeout_ms.into()))?;
            *out = Box::into_raw(Box::new(started));
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_check(
    client: *const Client,
    timeout_ms: u32,
    error: *mut *mut c_char,
) -> Status {
    // SAFETY: the pointers are as the header demands.
    unsafe {
        guard(error, || {
            let client = client
                .as_ref()
                .ok_or_else(|| Failure::argument("client is NULL"))?;
            let timeout = Duration::from_millis(timeout_ms.into());
            let answer = client.running.check(timeout);
            Ok(client.runtime.block_on(answer)?)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_port(client: *const Client, kind: i32, index: usize) -> u16 {
    // SAFETY: the pointer is as the header demands.
    let Some(client) = (unsafe { client.as_ref() }) else {
        return 0;
    };
    let listening = client.running.listening();
    let addresses = match kind {
        0 => &listening.socks5,
        1 => &listening.forward,
        2 => &listening.forward_udp,
        _ => return 0,
    };
    addresses.get(index).map_or(0, |address| address.port())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_port_via(
    client: *const Client,
    network: *const c_char,
    kind: i32,
    index: usize,
) -> u16 {
    let mut port = 0;
    // SAFETY: the pointers are as the header demands. No message goes
    // anywhere.
    unsafe {
        guard(ptr::null_mut(), || {
            let network = optional(network, "network")?;
            let known = client.as_ref().map(|client| &client.networks);
            let kinds = known.zip(usize::try_from(kind).ok());
            let Some(ways) = kinds.and_then(|(known, kind)| known.get(kind)) else {
                return Ok(());
            };
            let mut there = (0..ways.len()).filter(|at| ways[*at].as_deref() == network);
            if let Some(at) = there.nth(index) {
                port = kanade_port(client, kind, at);
            }
            Ok(())
        })
    };
    port
}

/// `kanade_stats`. More may come, but only at the end.
#[repr(C)]
pub struct Stats {
    size: usize,
    connections: u64,
    flows: u64,
    buffered: u64,
    sent: u64,
    received: u64,
    closed: u64,
    refused: u64,
    memory: u64,
    memory_limit: u64,
}

impl Stats {
    /// Its size in the first version that had it.
    const LEAST: usize = offset_of!(Self, memory_limit) + size_of::<u64>();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_get_stats(client: *const Client, stats: *mut Stats) -> Status {
    // SAFETY: the pointers are as the header demands. No message goes
    // anywhere.
    unsafe {
        guard(ptr::null_mut(), || {
            let client = client
                .as_ref()
                .ok_or_else(|| Failure::argument("client is NULL"))?;
            if stats.is_null() {
                return Err(Failure::argument("stats is NULL"));
            }
            // This may be all there is, so there is no reference to the rest.
            let size = (&raw const (*stats).size).read();
            if size < Stats::LEAST {
                return Err(Failure::argument("stats has no size"));
            }
            let now = client.running.stats();
            let now = Stats {
                size,
                connections: now.connections as u64,
                flows: now.flows as u64,
                buffered: now.buffered as u64,
                sent: now.sent,
                received: now.received,
                closed: now.closed,
                refused: now.refused,
                memory: now.memory,
                memory_limit: now.memory_limit,
            };
            let known = size.min(size_of::<Stats>());
            let out = stats.cast::<u8>();
            ptr::copy_nonoverlapping((&raw const now).cast(), out, known);
            // What a newer header has and this library does not.
            ptr::write_bytes(out.add(known), 0, size - known);
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_release(client: *const Client, quiet_ms: u32) -> u32 {
    let mut closed = 0;
    // SAFETY: the pointer is as the header demands. No message goes anywhere.
    unsafe {
        guard(ptr::null_mut(), || {
            if let Some(client) = client.as_ref() {
                let quiet = Duration::from_millis(quiet_ms.into());
                closed = client.runtime.block_on(client.running.release(quiet));
            }
            Ok(())
        })
    };
    closed as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_stop(client: *mut Client) {
    if client.is_null() {
        return;
    }
    // SAFETY: it came from `into_raw` in `kanade_start`, and no message goes
    // anywhere.
    unsafe {
        let client = Box::from_raw(client);
        guard(ptr::null_mut(), || {
            client.stop();
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn kanade_set_log(
    level: i32,
    function: Option<log::Function>,
    context: *mut c_void,
) {
    log::set(level, function, context);
}
