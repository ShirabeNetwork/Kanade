//! A server, a client transport without Chromium, and a bad network.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::{Buf, Bytes};
use h3::client::SendRequest;
use http::{HeaderMap, Method, Request, StatusCode};
use kanade_client::transport::{Head, Headers, Transport};
use kanade_server::Server;
use kanade_server::config::{Config, Congestion, Fallback, Tls, User};
use quinn::crypto::rustls::QuicClientConfig;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{Mutex, mpsc};

pub const NAME: &str = "proxy.example.org";
pub const USER: (&str, &str) = ("alice", "correct horse");

pub struct Running {
    pub address: SocketAddr,
    certificate: PathBuf,
}

/// Start a server on a loopback port.
pub fn server(fallback: Option<SocketAddr>, allow_private_targets: bool) -> Running {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let file = |kind: &str| {
        let name = format!("{}-{n}-{kind}.pem", std::process::id());
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
    };
    let (certificate, key) = (file("cert"), file("key"));
    let made = rcgen::generate_simple_self_signed([NAME.to_owned()]).unwrap();
    std::fs::write(&certificate, made.cert.pem()).unwrap();
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    let server = Server::bind(Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        tls: Tls {
            certificate: certificate.clone(),
            key,
        },
        users: vec![User {
            name: USER.0.to_owned(),
            password: USER.1.to_owned(),
        }],
        fallback: Fallback {
            upstream: fallback.map(|a| a.to_string()),
        },
        congestion: Congestion::Bbr,
        allow_private_targets,
    })
    .unwrap();
    server.reload_certificate().unwrap();
    let address = server.local_addr().unwrap();
    tokio::spawn(async move { server.run().await });
    Running {
        address,
        certificate,
    }
}

type Requests = SendRequest<h3_quinn::OpenStreams, Bytes>;

/// HTTP/3 with quinn, over one connection that opens on first use.
pub struct H3 {
    endpoint: quinn::Endpoint,
    address: SocketAddr,
    requests: Mutex<Option<Requests>>,
}

impl H3 {
    /// Trust `server` and reach it at `address`.
    pub fn new(server: &Running, address: SocketAddr) -> Self {
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_file(&server.certificate).unwrap())
            .unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let crypto = Arc::new(QuicClientConfig::try_from(tls).unwrap());
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        endpoint.set_default_client_config(quinn::ClientConfig::new(crypto));
        Self {
            endpoint,
            address,
            requests: Mutex::new(None),
        }
    }

    async fn requests(&self) -> Requests {
        let mut requests = self.requests.lock().await;
        if let Some(requests) = &*requests {
            return requests.clone();
        }
        let connecting = self.endpoint.connect(self.address, NAME).unwrap();
        let connection = h3_quinn::Connection::new(connecting.await.unwrap());
        let (mut driver, new) = h3::client::new(connection).await.unwrap();
        tokio::spawn(async move { driver.wait_idle().await });
        requests.insert(new).clone()
    }

    /// A request with an optional body, answered in full.
    pub async fn fetch(
        &self,
        method: Method,
        path: &str,
        body: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let request = Request::builder()
            .method(method)
            .uri(format!("https://{NAME}{path}"))
            .body(())
            .unwrap();
        let mut stream = self.requests().await.send_request(request).await.unwrap();
        if let Some(body) = body {
            stream
                .send_data(Bytes::copy_from_slice(body.as_bytes()))
                .await
                .unwrap();
        }
        stream.finish().await.unwrap();
        let head = stream.recv_response().await.unwrap();
        let mut body = Vec::new();
        while let Some(mut data) = stream.recv_data().await.unwrap() {
            body.extend_from_slice(&data.copy_to_bytes(data.remaining()));
        }
        let body = String::from_utf8(body).unwrap();
        (head.status(), head.headers().clone(), body)
    }
}

impl Transport for H3 {
    type Stream = DuplexStream;

    async fn connect(&self, authority: &str, headers: Headers) -> io::Result<(Head, DuplexStream)> {
        let mut request = Request::connect(authority);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let request = request.body(()).map_err(io::Error::other)?;
        let mut requests = self.requests().await;
        let mut stream = requests
            .send_request(request)
            .await
            .map_err(io::Error::other)?;
        let response = stream.recv_response().await.map_err(io::Error::other)?;
        let head = Head {
            status: response.status().as_u16(),
            headers: response
                .headers()
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_str().unwrap().to_owned()))
                .collect(),
        };
        let (near, far) = tokio::io::duplex(64 * 1024);
        let (mut from_app, mut to_app) = tokio::io::split(far);
        let (mut send, mut recv) = stream.split();
        tokio::spawn(async move {
            let mut buf = vec![0; 16 * 1024];
            while let Ok(len @ 1..) = from_app.read(&mut buf).await {
                if send
                    .send_data(Bytes::copy_from_slice(&buf[..len]))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            let _ = send.finish().await;
        });
        tokio::spawn(async move {
            while let Ok(Some(mut data)) = recv.recv_data().await {
                let data = data.copy_to_bytes(data.remaining());
                if to_app.write_all(&data).await.is_err() {
                    return;
                }
            }
            let _ = to_app.shutdown().await;
        });
        Ok((head, near))
    }
}

/// A TCP server that sends back what it gets and closes when told to.
pub async fn echo() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut from, mut to) = tcp.split();
                let _ = tokio::io::copy(&mut from, &mut to).await;
                let _ = to.shutdown().await;
            });
        }
    });
    address
}

/// A path to `server` with `delay` each way that loses one packet in
/// `one_in`, at random.
pub async fn lossy(server: SocketAddr, delay: Duration, one_in: u32) -> SocketAddr {
    let near = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let address = near.local_addr().unwrap();
    tokio::spawn(async move {
        let mut paths = HashMap::new();
        let mut buf = [0; 2048];
        loop {
            let (len, client) = near.recv_from(&mut buf).await.unwrap();
            if let Entry::Vacant(path) = paths.entry(client) {
                let far = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
                let up = later(Arc::clone(&far), server, delay);
                let down = later(Arc::clone(&near), client, delay);
                tokio::spawn(async move {
                    let mut buf = [0; 2048];
                    while let Ok((len, _)) = far.recv_from(&mut buf).await {
                        if !lost(one_in) {
                            let _ = down.send(buf[..len].to_vec());
                        }
                    }
                });
                path.insert(up);
            }
            if !lost(one_in) {
                let _ = paths[&client].send(buf[..len].to_vec());
            }
        }
    });
    address
}

fn lost(one_in: u32) -> bool {
    u32::from_ne_bytes(kanade_link::random()) % one_in == 0
}

fn later(
    socket: Arc<UdpSocket>,
    to: SocketAddr,
    delay: Duration,
) -> mpsc::UnboundedSender<Vec<u8>> {
    let (sender, mut queue) = mpsc::unbounded_channel::<Vec<u8>>();
    tokio::spawn(async move {
        while let Some(packet) = queue.recv().await {
            let socket = Arc::clone(&socket);
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let _ = socket.send_to(&packet, to).await;
            });
        }
    });
    sender
}
