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
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::config::Server;
use crate::transport::{Head, Headers, Transport};
pub use stream::{Datagrams, Stream};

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
        // SAFETY: loading runs the library's initializers. The user chose
        // the file, and Chromium's do nothing that a process must prepare
        // for.
        let library = unsafe { libloading::Library::new(&path) }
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

/// One set of connections. It runs until the process ends.
#[derive(Debug)]
pub struct Engine {
    api: ffi::Api,
    streams: *mut ffi::Opaque,
    datagrams: Option<ffi::Datagrams>,
    /// Without a path.
    url: String,
}

// SAFETY: the stream engine is only passed back to Cronet, whose functions
// may be called on any thread.
unsafe impl Send for Engine {}
// SAFETY: as above; nothing is changed through a shared reference.
unsafe impl Sync for Engine {}

impl Engine {
    /// `connect_to`: the address to connect to. Without one, Chromium
    /// resolves `server.name`. Either way the certificate has to be for the
    /// server's identity, and nothing here can turn that check off.
    pub fn start(
        library: Library,
        server: &Server,
        connect_to: Option<SocketAddr>,
    ) -> Result<Self> {
        let Library {
            api,
            roots,
            datagrams,
        } = library;
        // Chromium takes the names for TLS, the certificate and HTTP from the
        // URL. Only its resolver learns that the server is somewhere else.
        let identity = server.identity();
        let host = CString::new(identity)?;
        let port = i32::from(server.port);
        let destination = destination(server, connect_to);
        let options = CString::new(experimental_options(identity, destination.as_deref()))?;
        let trusted = match (&server.ca, roots) {
            (None, _) => None,
            (Some(_), None) => anyhow::bail!("this libcronet does not support server.ca"),
            (Some(path), Some(roots)) => {
                let pem = std::fs::read(path)
                    .with_context(|| format!("cannot read {}", path.display()))?;
                Some((roots, CString::new(pem).context("server.ca is not PEM")?))
            }
        };
        // SAFETY: the objects are used as Cronet documents: created here,
        // filled in with strings that it copies, and destroyed once the
        // engine has read them. The verifier belongs to the engine after it
        // is set. The engine itself is never destroyed, so its stream engine
        // stays valid.
        let (result, streams) = unsafe {
            let engine = (api.engine_create)();
            if let Some((roots, pem)) = &trusted {
                let verifier = (roots.create_verifier)(pem.as_ptr());
                ensure!(!verifier.is_null(), "server.ca has no usable certificate");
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
            (result, (api.engine_streams)(engine))
        };
        ensure!(result == 0, "Cronet does not start (result {result})");
        ensure!(!streams.is_null(), "Cronet has no stream engine");
        Ok(Self {
            api,
            streams,
            datagrams,
            url: format!("https://{identity}:{port}"),
        })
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
        if self.datagrams.is_none() {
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
