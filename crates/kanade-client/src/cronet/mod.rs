//! HTTP/3 as Chromium speaks it, through a libcronet loaded at run time.
//!
//! Cronet does the work on a thread of its own and reports back through
//! callbacks on that thread. All of its functions used here only post tasks
//! to it, so they may be called under a lock and from the callbacks.

mod ffi;
mod stream;

use std::ffi::{CStr, CString};
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::config::Server;
use crate::error::{Error, ErrorKind, Kind};
use crate::meter::Meter;
use crate::transport::{Head, Headers, Transport};
pub use stream::{Datagrams, Stream};

/// How long streams may take to end when the engine closes. They need one turn
/// of Cronet's thread.
const PATIENCE: Duration = Duration::from_secs(5);

/// Every libcronet that has been loaded, so that a program that starts many
/// clients loads it once.
static LOADED: Mutex<Vec<(PathBuf, Library)>> = Mutex::new(Vec::new());

/// A loaded libcronet. It stays loaded: Cronet cannot be unloaded.
#[derive(Debug, Clone, Copy)]
pub struct Library {
    api: ffi::Api,
    roots: Option<ffi::Roots>,
    datagrams: Option<ffi::Datagrams>,
}

impl Library {
    pub fn open(path: &Path) -> Result<Self> {
        let path = std::path::absolute(path)?;
        let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, library)) = loaded.iter().find(|(p, _)| *p == path) {
            return Ok(*library);
        }
        let library = Self::load(&path)?;
        loaded.push((path, library));
        Ok(library)
    }

    fn load(path: &Path) -> Result<Self> {
        // SAFETY: loading runs the library's initializers. The user chose
        // the file, and Chromium's do nothing that a process must prepare
        // for.
        let library = unsafe { libloading::Library::new(path) }
            .with_context(|| format!("cannot load {}", path.display()))?;
        let library = Box::leak(Box::new(library));
        // SAFETY: a library that has all of these names is a libcronet.
        let api = unsafe { ffi::Api::load(library) }
            .with_context(|| format!("{} is not a suitable libcronet", path.display()))?;
        // SAFETY: as above.
        let roots = unsafe { ffi::Roots::load(library) }.ok();
        // SAFETY: as above.
        let datagrams = unsafe { ffi::Datagrams::load(library) }.ok();
        Ok(Self {
            api,
            roots,
            datagrams,
        })
    }

    /// Whether it can carry UDP.
    pub fn has_datagrams(&self) -> bool {
        self.datagrams.is_some()
    }

    pub fn version(&self) -> String {
        // SAFETY: an engine that has not started may be asked for its
        // version and destroyed. The string belongs to the engine and is
        // copied before that.
        unsafe {
            let engine = (self.api.engine_create)();
            let version = CStr::from_ptr((self.api.engine_version)(engine));
            let version = version.to_string_lossy().into_owned();
            (self.api.engine_destroy)(engine);
            version
        }
    }
}

/// One set of connections, which clones share. It runs until it is
/// [closed](Transport::close) or the process ends.
#[derive(Debug, Clone)]
pub struct Engine(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    api: ffi::Api,
    engine: *mut ffi::Opaque,
    streams: *mut ffi::Opaque,
    datagrams: Option<ffi::Datagrams>,
    /// Without a path.
    url: String,
    count: Arc<Count>,
    meter: Arc<Meter>,
}

// SAFETY: the engine and its stream engine are only passed back to Cronet,
// whose functions may be called on any thread.
unsafe impl Send for Inner {}
// SAFETY: as above; nothing is changed through a shared reference.
unsafe impl Sync for Inner {}

/// The streams that Cronet has. An engine must outlive them.
#[derive(Debug)]
struct Count(watch::Sender<Streams>);

#[derive(Debug, Default)]
struct Streams {
    alive: usize,
    /// No new ones.
    closed: bool,
}

impl Count {
    /// One more, unless the engine is closing.
    fn enter(&self) -> bool {
        self.0.send_if_modified(|streams| {
            if !streams.closed {
                streams.alive += 1;
            }
            !streams.closed
        })
    }

    /// Cronet has freed one, or will before it does anything else.
    fn leave(&self) {
        self.0.send_modify(|streams| streams.alive -= 1);
    }

    /// Whether this was the first time.
    fn close(&self) -> bool {
        let close = |streams: &mut Streams| !std::mem::replace(&mut streams.closed, true);
        self.0.send_if_modified(close)
    }
}

impl Engine {
    /// `connect_to`: the address to connect to. Without one, Chromium
    /// resolves `server.name`. Either way the certificate has to be for the
    /// server's identity, and nothing here can turn that check off.
    pub fn start(
        library: Library,
        server: &Server,
        connect_to: Option<SocketAddr>,
    ) -> Result<Self, Error> {
        Self::metered(library, server, connect_to, Arc::default())
    }

    pub(crate) fn metered(
        library: Library,
        server: &Server,
        connect_to: Option<SocketAddr>,
        meter: Arc<Meter>,
    ) -> Result<Self, Error> {
        let Library {
            api,
            roots,
            datagrams,
        } = library;
        // Chromium takes the names for TLS, the certificate and HTTP from the
        // URL. Only its resolver learns that the server is somewhere else.
        let identity = server.identity();
        let host = CString::new(identity).kind(ErrorKind::Config)?;
        let port = i32::from(server.port);
        let destination = destination(server, connect_to);
        let options = CString::new(experimental_options(identity, destination.as_deref()))
            .kind(ErrorKind::Config)?;
        let trusted = match (&server.ca, roots) {
            (None, _) => None,
            (Some(_), None) => {
                return Err(anyhow!("this libcronet does not support server.ca"))
                    .kind(ErrorKind::Libcronet);
            }
            (Some(path), Some(roots)) => {
                let pem = std::fs::read(path)
                    .with_context(|| format!("cannot read {}", path.display()))
                    .kind(ErrorKind::Config)?;
                let pem = CString::new(pem).context("server.ca is not PEM");
                Some((roots, pem.kind(ErrorKind::Config)?))
            }
        };
        // SAFETY: the objects are used as Cronet documents: created here,
        // filled in with strings that it copies, and destroyed once the
        // engine has read them. The verifier belongs to the engine after it
        // is set. The stream engine is valid until the engine is shut down,
        // which `Inner::end` does.
        let (engine, result, streams) = unsafe {
            let engine = (api.engine_create)();
            if let Some((roots, pem)) = &trusted {
                let verifier = (roots.create_verifier)(pem.as_ptr());
                if verifier.is_null() {
                    (api.engine_destroy)(engine);
                    return Err(anyhow!("server.ca has no usable certificate"))
                        .kind(ErrorKind::Config);
                }
                (roots.set_verifier)(engine, verifier);
            }
            let params = (api.params_create)();
            // Report mistakes instead of aborting the process.
            (api.params_check_result)(params, false);
            (api.params_quic)(params, true);
            (api.params_http2)(params, false);
            (api.params_experimental)(params, options.as_ptr());
            // Use HTTP/3 from the first request on.
            let hint = (api.hint_create)();
            (api.hint_host)(hint, host.as_ptr());
            (api.hint_port)(hint, port);
            (api.hint_alternate_port)(hint, port);
            (api.params_add_hint)(params, hint);
            let result = (api.engine_start)(engine, params);
            (api.hint_destroy)(hint);
            (api.params_destroy)(params);
            (engine, result, (api.engine_streams)(engine))
        };
        let inner = Inner {
            api,
            engine,
            streams,
            datagrams,
            url: format!("https://{identity}:{port}"),
            count: Arc::new(Count(watch::Sender::default())),
            meter,
        };
        if result != 0 || streams.is_null() {
            inner.end();
            return Err(anyhow!("Cronet does not start (result {result})"))
                .kind(ErrorKind::Libcronet);
        }
        Ok(Self(Arc::new(inner)))
    }
}

impl Inner {
    /// Waits for Cronet's thread. Only without streams, and only once.
    fn end(&self) {
        // SAFETY: without streams nothing uses the engine any longer, and
        // `Count` lets no new ones in. This is not Cronet's thread, on which
        // it could not wait for itself.
        unsafe {
            let result = (self.api.engine_shutdown)(self.engine);
            if result != 0 {
                tracing::warn!("Cronet does not end (result {result})");
                return;
            }
            (self.api.engine_destroy)(self.engine);
        }
    }
}

impl Transport for Engine {
    type Stream = Stream;
    type Datagrams = Datagrams;

    async fn connect(&self, authority: &str, headers: Headers) -> io::Result<(Head, Stream)> {
        Stream::connect(self, "", ("-connect-authority", authority), headers).await
    }

    async fn connect_datagrams(
        &self,
        protocol: &'static str,
        path: &str,
        headers: Headers,
    ) -> io::Result<(Head, Stream, Datagrams)> {
        if self.0.datagrams.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this libcronet has no datagrams",
            ));
        }
        let kind = ("-connect-protocol", protocol);
        let (head, stream) = Stream::connect(self, path, kind, headers).await?;
        let datagrams = stream.datagrams();
        Ok((head, stream, datagrams))
    }

    /// Ends the connections and Cronet's thread as soon as all streams have
    /// been dropped.
    async fn close(&self) {
        let count = &self.0.count;
        if !count.close() {
            return;
        }
        let mut streams = count.0.subscribe();
        let none = timeout(PATIENCE, streams.wait_for(|s| s.alive == 0));
        if none.await.is_err() {
            // Better to keep the engine than to take it from under them.
            tracing::warn!("some streams do not end, so Cronet keeps running");
            return;
        }
        let inner = Arc::clone(&self.0);
        let _ = tokio::task::spawn_blocking(move || inner.end()).await;
    }
}

/// What Chromium has to resolve instead of the server's identity, as
/// `host:port`, if that is something else.
fn destination(server: &Server, connect_to: Option<SocketAddr>) -> Option<String> {
    if let Some(address) = connect_to {
        return Some(address.to_string());
    }
    let same = server.identity().eq_ignore_ascii_case(&server.name);
    (!same).then(|| format!("{}:{}", server.name, server.port))
}

/// Chromium's experimental options, as JSON. `name` and the host in
/// `destination` are checked host names or addresses, so nothing needs
/// escaping.
fn experimental_options(name: &str, destination: Option<&str>) -> String {
    // The main connection and the optional repair connection always request B2ON.
    let quic = r#""allow_server_migration":false,"client_connection_options":"B2ON""#;
    let resolver = destination.map_or_else(String::new, |destination| {
        format!(r#","HostResolverRules":{{"host_resolver_rules":"MAP {name} {destination}"}}"#)
    });
    format!(r#"{{"QUIC":{{{quic}}}{resolver}}}"#)
}

/// What a network error code means, for the codes that users can act on.
fn net_error(code: i32) -> io::Error {
    use io::ErrorKind;
    let (kind, name) = match code {
        -3 => (ErrorKind::Interrupted, "ERR_ABORTED"),
        -7 | -118 => (ErrorKind::TimedOut, "timed out"),
        -322 => (
            ErrorKind::Unsupported,
            "the server does not do extended CONNECT",
        ),
        -100 => (
            ErrorKind::ConnectionReset,
            "the server closed the connection",
        ),
        -101 => (ErrorKind::ConnectionReset, "ERR_CONNECTION_RESET"),
        -102 => (ErrorKind::ConnectionRefused, "ERR_CONNECTION_REFUSED"),
        -105 | -137 => (ErrorKind::NotFound, "cannot resolve the server's name"),
        -106 => (ErrorKind::NetworkUnreachable, "no network"),
        -109 => (ErrorKind::HostUnreachable, "server unreachable"),
        -200 => (ErrorKind::PermissionDenied, "certificate for another name"),
        -201 => (
            ErrorKind::PermissionDenied,
            "certificate expired or not yet valid",
        ),
        -202 => (
            ErrorKind::PermissionDenied,
            "certificate from an unknown authority",
        ),
        -356 => (ErrorKind::ConnectionAborted, "ERR_QUIC_PROTOCOL_ERROR"),
        -358 => (ErrorKind::ConnectionRefused, "ERR_QUIC_HANDSHAKE_FAILED"),
        _ => (ErrorKind::Other, "network error"),
    };
    io::Error::new(kind, format!("{name} (Cronet {code})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_engine_takes_no_streams() {
        let count = Count(watch::Sender::default());
        assert!(count.enter() && count.enter());
        count.leave();
        assert!(count.close());
        assert!(!count.enter() && !count.close());
        assert_eq!(count.0.borrow().alive, 1);
        count.leave();
        assert_eq!(count.0.borrow().alive, 0);
    }

    fn server(keys: &str) -> Server {
        toml::from_str(&format!("username = 'a'\npassword = 'b'\n{keys}")).unwrap()
    }

    #[test]
    fn only_the_resolver_learns_the_destination() {
        let address = Some("127.0.0.1:9".parse().unwrap());
        // As ever: nothing to say about a name that Chromium resolves itself.
        let plain = server("name = 'a.example'\nport = 8443");
        assert_eq!(destination(&plain, None), None);
        assert_eq!(destination(&plain, address).unwrap(), "127.0.0.1:9");

        let relay = server("name = 'relay.example'\nport = 8443\nsni = 'a.example'");
        assert_eq!(destination(&relay, None).unwrap(), "relay.example:8443");
        assert_eq!(destination(&relay, address).unwrap(), "127.0.0.1:9");
        assert_eq!(
            experimental_options(relay.identity(), destination(&relay, None).as_deref()),
            r#"{"QUIC":{"allow_server_migration":false,"client_connection_options":"B2ON"},"HostResolverRules":{"host_resolver_rules":"MAP a.example relay.example:8443"}}"#
        );

        let same = server("name = 'a.example'\nsni = 'A.example'");
        assert_eq!(destination(&same, None), None);
        let v6 = server("name = '2001:db8::1'\nsni = 'a.example'");
        assert_eq!(destination(&v6, v6.address()).unwrap(), "[2001:db8::1]:443");
    }

    #[test]
    fn ech_does_not_reach_chromium() {
        let options = |ech: bool| {
            let server = server(&format!("name = 'a.example'\nech = {ech}"));
            experimental_options(server.identity(), destination(&server, None).as_deref())
        };
        assert_eq!(options(true), options(false));
    }

    #[test]
    fn options() {
        assert_eq!(
            experimental_options("a.example", None),
            r#"{"QUIC":{"allow_server_migration":false,"client_connection_options":"B2ON"}}"#
        );
        assert_eq!(
            experimental_options("a.example", Some("127.0.0.1:9")),
            r#"{"QUIC":{"allow_server_migration":false,"client_connection_options":"B2ON"},"HostResolverRules":{"host_resolver_rules":"MAP a.example 127.0.0.1:9"}}"#
        );
    }
}
