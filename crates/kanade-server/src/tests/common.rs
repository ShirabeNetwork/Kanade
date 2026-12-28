//! A server, a client transport without Chromium, and a bad network.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::Server;
use crate::config::{Config, Congestion, Front, Tls, User};
use bytes::{Buf, Bytes};
use h3::client::SendRequest;
use h3::error::StreamError;
use h3::ext::Protocol;
use http::{HeaderMap, Method, Request, StatusCode};
use kanade_client::transport::{self, Head, Headers, Transport};
use kanade_proto::basic::Credentials;
use kanade_proto::bound::BIND_HEADER;
use kanade_proto::datagram::{Payloads, put_varint, take_varint};
use quinn::crypto::rustls::QuicClientConfig;
use rustls::pki_types::CertificateDer;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{Mutex, mpsc};

pub const NAME: &str = "proxy.example.org";
pub const USER: (&str, &str) = ("alice", "correct horse");
/// Is the gateway `home`, which [`USER`] may call. Nobody may call `office`.
pub const GATEWAY: (&str, &str) = ("box", "battery staple");

pub struct Running {
    pub address: SocketAddr,
    certificate: CertificateDer<'static>,
}

/// Only built into the Rust test harness. No runtime config can select this path.
pub fn peer(port: u16, tls: Tls, users: Vec<User>, allow_private_targets: bool) -> Server {
    Server::test_peer(Config {
        min_version: kanade_proto::version::MINIMUM.to_owned(),
        listen: ([127, 0, 0, 1], port).into(),
        tls,
        users,
        congestion: Congestion::Bbr,
        allow_private_targets,
        deny_targets: Vec::new(),
        max_tunnels: None,
        max_tunnels_per_user: None,
        front: Front {
            port: 443,
            socket: "/unused".into(),
            recovery: false,
        },
    })
    .unwrap()
}

pub fn user((name, password): (&str, &str)) -> User {
    User {
        name: name.to_owned(),
        password: password.to_owned(),
        ..User::default()
    }
}

/// Start a server on a loopback port.
pub fn server(allow_private_targets: bool) -> Running {
    let dir = std::env::temp_dir().join(format!(
        "kanade-test-{}",
        u128::from_ne_bytes(kanade_link::random())
    ));
    std::fs::create_dir(&dir).unwrap();
    let (certificate, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let made = rcgen::generate_simple_self_signed([NAME.to_owned()]).unwrap();
    std::fs::write(&certificate, made.cert.pem()).unwrap();
    std::fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    let server = peer(
        0,
        Tls {
            certificate: certificate.clone(),
            key: key.clone(),
        },
        vec![
            User {
                networks: vec!["home".into()],
                ..user(USER)
            },
            User {
                gateways: vec!["home".into(), "office".into()],
                ..user(GATEWAY)
            },
        ],
        allow_private_targets,
    );
    server.reload_certificate().unwrap();
    std::fs::remove_file(certificate).unwrap();
    std::fs::remove_file(key).unwrap();
    std::fs::remove_dir(dir).unwrap();
    let certificate = made.cert.der().clone();
    let address = server.local_addr().unwrap();
    tokio::spawn(async move { server.run().await });
    Running {
        address,
        certificate,
    }
}

type Requests = SendRequest<h3_quinn::OpenStreams, Bytes>;
type Received = mpsc::UnboundedSender<Bytes>;

#[derive(Clone)]
struct Connection {
    requests: Requests,
    quic: quinn::Connection,
    flows: Arc<std::sync::Mutex<HashMap<u64, Received>>>,
    datagrams: Arc<AtomicUsize>,
}

impl Connection {
    /// Hand every datagram to its flow.
    async fn read_datagrams(self) {
        while let Ok(datagram) = self.quic.read_datagram().await {
            self.datagrams.fetch_add(1, Ordering::Relaxed);
            let (id, payload) = take_varint(&datagram).unwrap();
            if let Some(flow) = self.flows.lock().unwrap().get(&id) {
                let _ = flow.send(datagram.slice_ref(payload));
            }
        }
    }
}

/// The datagrams of one flow.
#[derive(Debug)]
pub struct FlowDatagrams {
    quic: quinn::Connection,
    id: u64,
    received: Mutex<mpsc::UnboundedReceiver<Bytes>>,
}

impl transport::Datagrams for FlowDatagrams {
    fn max_size(&self) -> usize {
        self.quic.max_datagram_size().unwrap() - 8
    }

    fn send(&self, payloads: Payloads) {
        for payload in payloads.iter() {
            let mut datagram = Vec::new();
            put_varint(self.id, &mut datagram);
            datagram.extend_from_slice(payload);
            self.quic.send_datagram(datagram.into()).unwrap();
        }
    }

    async fn receive(&self) -> Option<Payloads> {
        let payload = self.received.lock().await.recv().await?;
        let mut payloads = Payloads::default();
        payloads.push(&[&payload]);
        Some(payloads)
    }
}

/// HTTP/3 with quinn, over one connection that opens on first use.
pub struct H3 {
    endpoint: quinn::Endpoint,
    address: SocketAddr,
    connection: Mutex<Option<Connection>>,
    /// Pass on requests for bound UDP flows as such.
    pub bind: bool,
    /// How many datagrams have come.
    pub datagrams: Arc<AtomicUsize>,
}

/// A QUIC client that trusts `server`. It offers HTTP/3 and `protocols`.
pub fn quic(server: &Running, protocols: impl IntoIterator<Item = Vec<u8>>) -> quinn::Endpoint {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(server.certificate.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    tls.alpn_protocols.extend(protocols);
    let crypto = Arc::new(QuicClientConfig::try_from(tls).unwrap());
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    endpoint.set_default_client_config(quinn::ClientConfig::new(crypto));
    endpoint
}

impl H3 {
    /// Trust `server` and reach it at `address`.
    pub fn new(server: &Running, address: SocketAddr) -> Self {
        Self {
            endpoint: quic(server, []),
            address,
            connection: Mutex::new(None),
            bind: true,
            datagrams: Arc::default(),
        }
    }

    async fn requests(&self) -> Requests {
        self.connection().await.requests
    }

    async fn connection(&self) -> Connection {
        let mut connection = self.connection.lock().await;
        if let Some(connection) = &*connection {
            return connection.clone();
        }
        let connecting = self.endpoint.connect(self.address, NAME).unwrap();
        let quic = connecting.await.unwrap();
        let (mut driver, requests) = h3::client::builder()
            .enable_extended_connect(true)
            .enable_datagram(true)
            .build(h3_quinn::Connection::new(quic.clone()))
            .await
            .unwrap();
        tokio::spawn(async move { driver.wait_idle().await });
        let new = Connection {
            requests,
            quic,
            flows: Arc::default(),
            datagrams: Arc::clone(&self.datagrams),
        };
        tokio::spawn(new.clone().read_datagrams());
        connection.insert(new).clone()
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

    /// Open a tunnel, say nothing, and listen until it ends.
    pub async fn listen_to(&self, target: SocketAddr) -> Result<Vec<u8>, StreamError> {
        let credentials = Credentials::new(USER.0, USER.1).unwrap();
        let request = Request::connect(target.to_string())
            .header("proxy-authorization", credentials.as_header())
            .header(kanade_proto::version::HEADER, kanade_proto::version::WIRE)
            .body(())
            .unwrap();
        let mut stream = self.requests().await.send_request(request).await?;
        assert_eq!(stream.recv_response().await?.status(), StatusCode::OK);
        let mut heard = Vec::new();
        while let Some(mut data) = stream.recv_data().await? {
            heard.extend_from_slice(&data.copy_to_bytes(data.remaining()));
        }
        Ok(heard)
    }
}

impl Transport for H3 {
    type Stream = DuplexStream;
    type Datagrams = FlowDatagrams;

    async fn connect(&self, authority: &str, headers: Headers) -> io::Result<(Head, DuplexStream)> {
        let (head, stream, _) = self.open(Request::connect(authority), headers).await?;
        Ok((head, stream))
    }

    async fn connect_datagrams(
        &self,
        protocol: &'static str,
        path: &str,
        mut headers: Headers,
    ) -> io::Result<(Head, DuplexStream, FlowDatagrams)> {
        headers.retain(|(name, _)| self.bind || *name != BIND_HEADER);
        let request = Request::connect(format!("https://{NAME}{path}"))
            .extension(protocol.parse::<Protocol>().ok().unwrap());
        let (head, stream, id) = self.open(request, headers).await?;
        let Connection { quic, flows, .. } = self.connection().await;
        let (sender, received) = mpsc::unbounded_channel();
        flows.lock().unwrap().insert(id, sender);
        let datagrams = FlowDatagrams {
            quic,
            id,
            received: Mutex::new(received),
        };
        Ok((head, stream, datagrams))
    }
}

impl H3 {
    /// Also returns the quarter stream ID.
    async fn open(
        &self,
        mut request: http::request::Builder,
        headers: Headers,
    ) -> io::Result<(Head, DuplexStream, u64)> {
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
        let id = stream.id().index();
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
        Ok((head, near, id))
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

/// A path to `server` for one client whose second packet takes `delay` longer
/// than all others.
pub async fn slow_second(server: SocketAddr, delay: Duration) -> SocketAddr {
    let near = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let far = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let address = near.local_addr().unwrap();
    let late = later(Arc::clone(&far), server, delay);
    tokio::spawn(async move {
        let mut client = None;
        let mut packets = 0;
        let (mut up, mut down) = ([0; 2048], [0; 2048]);
        loop {
            tokio::select! {
                Ok((len, from)) = near.recv_from(&mut up) => {
                    client = Some(from);
                    packets += 1;
                    if packets == 2 {
                        let _ = late.send(up[..len].to_vec());
                    } else {
                        let _ = far.send_to(&up[..len], server).await;
                    }
                }
                Ok((len, _)) = far.recv_from(&mut down) => {
                    let _ = near.send_to(&down[..len], client.unwrap()).await;
                }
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
