//! Connections and requests.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bytes::{Buf, Bytes};
use h3::error::Code;
use h3::ext::Protocol as Extended;
use http::header::{HeaderMap, HeaderValue, PROXY_AUTHORIZATION};
use http::{Method, Request, Response, StatusCode};
use kanade_link::{Link, random};
use kanade_proto::basic::Credentials;
use kanade_proto::pairing::{self, Flow, Token, Tokens};
use kanade_proto::recovery::Role;
use kanade_proto::{bound, datagram, padding, target::Target};
use quinn::congestion::{BbrConfig, ControllerFactory, CubicConfig};
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{
    Endpoint, EndpointConfig, IdleTimeout, Runtime, TokioRuntime, TransportConfig, VarInt,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::task::JoinSet;

use crate::config::{Config, Congestion, Tls};
use crate::fallback;
#[cfg(target_os = "linux")]
use crate::front::{Front, PEER_HEADER};
#[cfg(target_os = "linux")]
use crate::plain::{self, FromFront, ToFront};
use crate::tap::{ConnectionIds, Tap};
use crate::tunnel::{self, RecvStream, SendStream, Sink, Source};
use crate::udp::{self, Bound, Flows, Sockets};

/// Tunnels per connection. A client opens one connection for all of them.
const MAX_STREAMS: u32 = 512;
/// Data in flight per tunnel and per connection: 200 ms at 320 Mbit/s and
/// 1.3 Gbit/s.
const STREAM_WINDOW: u32 = 8 << 20;
const CONNECTION_WINDOW: u32 = 32 << 20;
/// Datagrams that congestion control holds back. When there are more, the
/// oldest are dropped: what is late is worth less than what is not.
const DATAGRAM_BUFFER: usize = 256 << 10;
const IDLE_TIMEOUT_MS: u32 = 60_000;
const SOCKET_BUFFER: usize = 4 << 20;
/// How often a recovery channel checks that its connection's client has not
/// moved to another address.
const ADDRESS_CHECK: Duration = Duration::from_secs(1);

/// A front's client that says nothing for so long has gone. Envoy gives up
/// earlier.
#[cfg(target_os = "linux")]
const GONE: Duration = Duration::from_secs(120);

/// Envoy sends its clients packets of 1200 bytes and drops datagrams that do
/// not fit. This leaves room for the headers.
#[cfg(target_os = "linux")]
const LARGEST_DATAGRAM: usize = 1170;

/// The proxy connection that a recovery channel belongs to.
#[derive(Debug, Clone)]
enum Proxy {
    Ours(quinn::Connection),
    /// One that ends in the front, by its client.
    #[cfg(target_os = "linux")]
    Front(SocketAddr),
}

struct Shared {
    users: Vec<Credentials>,
    fallback: Option<String>,
    allow_private: bool,
    tap: Arc<Tap>,
    tokens: Mutex<Tokens<Proxy>>,
    #[cfg(target_os = "linux")]
    front: Option<Arc<Front>>,
}

/// A bound server.
pub struct Server {
    endpoint: Endpoint,
    shared: Arc<Shared>,
    #[cfg(target_os = "linux")]
    plain: Option<tokio::net::TcpListener>,
    tls: Tls,
    congestion: Congestion,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Load the certificate and bind the socket. Needs a tokio runtime.
    pub fn bind(config: Config) -> Result<Self> {
        let server_config = server_config(&config.tls, config.congestion)?;
        let runtime = Arc::new(TokioRuntime);
        let socket = udp_socket(config.listen)
            .with_context(|| format!("cannot listen on {}", config.listen))?;
        let tap = Arc::new(Tap::new(runtime.wrap_udp_socket(socket)?));
        let mut endpoint_config = EndpointConfig::default();
        endpoint_config.cid_generator(|| Box::new(ConnectionIds));
        let endpoint = Endpoint::new_with_abstract_socket(
            endpoint_config,
            Some(server_config),
            Arc::clone(&tap) as _,
            runtime,
        )?;
        #[cfg(target_os = "linux")]
        let plain = match &config.front {
            Some(_) => Some(
                plain::listen(config.listen)
                    .with_context(|| format!("cannot listen on {}, TCP", config.listen))?,
            ),
            None => None,
        };
        let shared = Shared {
            users: config.credentials()?,
            fallback: config.fallback.upstream,
            allow_private: config.allow_private_targets,
            tap,
            tokens: Mutex::default(),
            #[cfg(target_os = "linux")]
            front: match &config.front {
                Some(front) => Some(Front::open(front.port).context("cannot watch the front")?),
                None => None,
            },
        };
        Ok(Self {
            endpoint,
            shared: Arc::new(shared),
            #[cfg(target_os = "linux")]
            plain,
            tls: config.tls,
            congestion: config.congestion,
        })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Read the certificate again, for connections from now on.
    pub fn reload_certificate(&self) -> Result<()> {
        let config = server_config(&self.tls, self.congestion)?;
        self.endpoint.set_server_config(Some(config));
        Ok(())
    }

    /// Serve until [`close`](Self::close).
    pub async fn run(&self) {
        #[cfg(target_os = "linux")]
        if let Some(plain) = &self.plain {
            tokio::select! {
                () = self.http3() => {}
                () = self.http2(plain) => {}
            }
            return;
        }
        self.http3().await;
    }

    #[cfg(target_os = "linux")]
    async fn http2(&self, listener: &tokio::net::TcpListener) {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                // Too many open files, for example. That can pass.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let shared = Arc::clone(&self.shared);
            tokio::spawn(async move {
                if let Err(e) = front_connection(shared, tcp).await {
                    tracing::debug!("connection from the front: {e:#}");
                }
            });
        }
    }

    async fn http3(&self) {
        while let Some(incoming) = self.endpoint.accept().await {
            let shared = Arc::clone(&self.shared);
            tokio::spawn(async move {
                let client = incoming.remote_address();
                if let Err(e) = connection(shared, incoming).await {
                    tracing::debug!("connection from {client}: {e:#}");
                }
            });
        }
    }

    /// Close every connection and wait for the clients to be told.
    pub async fn close(&self) {
        let code = VarInt::try_from(Code::H3_NO_ERROR.value()).unwrap_or_default();
        self.endpoint.close(code, b"");
        self.endpoint.wait_idle().await;
    }
}

fn udp_socket(listen: SocketAddr) -> Result<std::net::UdpSocket> {
    let socket = Socket::new(
        Domain::for_address(listen),
        Type::DGRAM,
        Some(Protocol::UDP),
    )?;
    if listen.is_ipv6() {
        // "[::]" means every address, on every system.
        socket.set_only_v6(false)?;
    }
    // Best effort: the system may allow less.
    let _ = socket.set_recv_buffer_size(SOCKET_BUFFER);
    let _ = socket.set_send_buffer_size(SOCKET_BUFFER);
    socket.bind(&listen.into())?;
    Ok(socket.into())
}

fn server_config(tls: &Tls, congestion: Congestion) -> Result<quinn::ServerConfig> {
    let certificates = CertificateDer::pem_file_iter(&tls.certificate)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .with_context(|| format!("certificate {}", tls.certificate.display()))?;
    let key = PrivateKeyDer::from_pem_file(&tls.key)
        .with_context(|| format!("key {}", tls.key.display()))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .context("certificate and key do not fit")?;
    tls.alpn_protocols = vec![b"h3".to_vec()];

    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(MAX_STREAMS.into())
        .stream_receive_window(STREAM_WINDOW.into())
        .receive_window(CONNECTION_WINDOW.into())
        .send_window(CONNECTION_WINDOW.into())
        .datagram_send_buffer_size(DATAGRAM_BUFFER)
        .max_idle_timeout(Some(IdleTimeout::from(VarInt::from_u32(IDLE_TIMEOUT_MS))))
        .congestion_controller_factory(match congestion {
            Congestion::Bbr => {
                Arc::new(BbrConfig::default()) as Arc<dyn ControllerFactory + Send + Sync>
            }
            Congestion::Cubic => Arc::new(CubicConfig::default()),
        });
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

async fn connection(shared: Arc<Shared>, incoming: quinn::Incoming) -> Result<()> {
    let quic = incoming.await?;
    let mut http = h3::server::builder()
        .enable_extended_connect(true)
        .enable_datagram(true)
        .build::<_, Bytes>(h3_quinn::Connection::new(quic.clone()))
        .await?;
    let flows = Arc::new(Flows::default());
    // Ends with this function: it would keep the connection open.
    let mut datagrams = JoinSet::new();
    datagrams.spawn({
        let (flows, quic) = (Arc::clone(&flows), quic.clone());
        async move { flows.forward(&quic).await }
    });
    while let Some(resolver) = http.accept().await? {
        let shared = Arc::clone(&shared);
        let flows = Arc::clone(&flows);
        let quic = quic.clone();
        tokio::spawn(async move {
            let done = async {
                let (request, stream) = resolver.resolve_request().await?;
                let (mut send, recv) = stream.split();
                let result = shared
                    .request(&quic, &flows, request, &mut send, recv)
                    .await;
                if result.is_err() {
                    // Dropping the stream would look like a normal end.
                    send.stop_stream(Code::H3_CONNECT_ERROR);
                }
                result
            };
            if let Err(e) = done.await {
                tracing::debug!("request from {}: {e:#}", quic.remote_address());
            }
        });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn front_connection(shared: Arc<Shared>, tcp: tokio::net::TcpStream) -> Result<()> {
    let mut http =
        plain::handshake(tcp, 4 * MAX_STREAMS, STREAM_WINDOW, 4 * CONNECTION_WINDOW).await?;
    while let Some(request) = http.accept().await {
        let (request, respond) = request?;
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            if let Err(e) = shared.front_request(request, respond).await {
                tracing::debug!("request from the front: {e:#}");
            }
        });
    }
    Ok(())
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

impl Shared {
    /// The user a request comes from. Looks at all of them, so that the time
    /// it takes does not tell which names exist.
    fn authenticate(&self, headers: &HeaderMap) -> Option<usize> {
        let given = headers.get(PROXY_AUTHORIZATION)?.as_bytes();
        let users = self.users.iter().enumerate();
        users.fold(
            None,
            |found, (i, user)| {
                if user.accepts(given) { Some(i) } else { found }
            },
        )
    }

    async fn request(
        &self,
        quic: &quinn::Connection,
        flows: &Flows,
        request: Request<()>,
        send: &mut SendStream,
        recv: RecvStream,
    ) -> Result<()> {
        if request.method() != Method::CONNECT {
            let client = quic.remote_address().ip();
            return match &self.fallback {
                Some(upstream) => fallback::forward(upstream, client, request, send, recv).await,
                None => fallback::refuse(send, StatusCode::NOT_FOUND).await,
            };
        }
        let headers = request.headers();
        let Some(user) = self.authenticate(headers) else {
            // What a web server that knows no CONNECT says.
            return fallback::refuse(send, StatusCode::METHOD_NOT_ALLOWED).await;
        };
        if let Some(protocol) = request.extensions().get::<Extended>() {
            let path = request.uri().path();
            let bind = header(headers, bound::BIND_HEADER) == Some(bound::BIND_VALUE);
            let target = match datagram::parse_path(path) {
                // Also if it asks to bind: the answer says that it is not.
                Some(target) => Some(target),
                None if bind && path == bound::PATH => None,
                None => return fallback::refuse(send, StatusCode::BAD_REQUEST).await,
            };
            if *protocol != Extended::CONNECT_UDP {
                return fallback::refuse(send, StatusCode::BAD_REQUEST).await;
            }
            return self
                .udp(quic, flows, target.as_ref(), headers, send, recv)
                .await;
        }
        let authority = request.uri().authority().map_or("", |a| a.as_str());
        match authority {
            pairing::PAIR_AUTHORITY => self.pair(quic, user, headers, send).await,
            pairing::JOIN_AUTHORITY => self.join(user, headers, send, recv).await,
            _ => match authority.parse() {
                Ok(target) => self.tunnel(&target, headers, send, recv).await,
                Err(_) => fallback::refuse(send, StatusCode::BAD_REQUEST).await,
            },
        }
    }

    async fn tunnel(
        &self,
        target: &Target,
        headers: &HeaderMap,
        send: &mut SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        let tcp = match tunnel::connect(target, self.allow_private).await {
            Ok(tcp) => tcp,
            Err(e) => {
                tracing::debug!("{target}: {e:#}");
                return fallback::refuse(send, StatusCode::BAD_GATEWAY).await;
            }
        };
        let (response, padded) = accept(headers)?;
        send.send_response(response).await?;
        let result = tunnel::run(send, &mut recv, tcp, padded).await;
        if result.is_err() {
            recv.stop_sending(Code::H3_CONNECT_ERROR);
        }
        result
    }

    /// A UDP flow, bound if there is no target. Its packets are datagrams of
    /// the connection.
    async fn udp(
        &self,
        quic: &quinn::Connection,
        flows: &Flows,
        target: Option<&Target>,
        headers: &HeaderMap,
        send: &mut SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        udp::check(quic)?;
        let sockets = match target {
            Some(target) => udp::connect(target, self.allow_private)
                .await
                .with_context(|| target.to_string())
                .map(Sockets::One),
            None => Bound::new(self.allow_private).await.map(Sockets::Any),
        };
        let sockets = match sockets {
            Ok(sockets) => sockets,
            Err(e) => {
                tracing::debug!("UDP: {e:#}");
                return fallback::refuse(send, StatusCode::BAD_GATEWAY).await;
            }
        };
        let parts = header(headers, datagram::PARTS_HEADER) == Some(datagram::PARTS_VERSION);
        let mut response =
            Response::builder().header(datagram::CAPSULE_HEADER, datagram::CAPSULE_VALUE);
        if parts {
            response = response.header(datagram::PARTS_HEADER, datagram::PARTS_VERSION);
        }
        if let Sockets::Any(any) = &sockets {
            response = response
                .header(bound::BIND_HEADER, bound::BIND_VALUE)
                .header(bound::ADDRESS_HEADER, any.addresses());
        }
        let flow = flows.open(send.send_id().index(), sockets);
        send.send_response(response.body(())?).await?;
        flow.run(quic, send, &mut recv, parts, self.largest_datagram())
            .await?;
        recv.stop_sending(Code::H3_NO_ERROR);
        send.finish().await?;
        Ok(())
    }

    /// What fits between this server and the client.
    fn largest_datagram(&self) -> usize {
        #[cfg(target_os = "linux")]
        if self.front.is_some() {
            return LARGEST_DATAGRAM;
        }
        usize::MAX
    }

    /// The connection between the client and whatever it sees as the server,
    /// and the ID in the client's packets.
    fn proxy(&self, quic: &quinn::Connection, headers: &HeaderMap) -> (Proxy, Option<Flow>) {
        #[cfg(target_os = "linux")]
        if let Some(front) = &self.front
            && quic.remote_address().ip().is_loopback()
            && let Some(client) = header(headers, PEER_HEADER).and_then(|a| a.parse().ok())
        {
            return (Proxy::Front(client), front.flow(client));
        }
        let _ = headers;
        let flow = self.tap.flow(quic.remote_address());
        (Proxy::Ours(quic.clone()), flow)
    }

    /// Offer recovery for the connection this request came on.
    async fn pair(
        &self,
        quic: &quinn::Connection,
        user: usize,
        headers: &HeaderMap,
        send: &mut SendStream,
    ) -> Result<()> {
        let (proxy, flow) = self.proxy(quic, headers);
        send.send_response(self.offer(proxy, flow, user, headers)?)
            .await?;
        send.finish().await?;
        Ok(())
    }

    /// The answer to a client that wants recovery.
    fn offer(
        &self,
        proxy: Proxy,
        flow: Option<Flow>,
        user: usize,
        headers: &HeaderMap,
    ) -> Result<Response<()>> {
        let (Some(pairing::VERSION), Some(flow)) = (header(headers, pairing::VERSION_HEADER), flow)
        else {
            return Ok(fallback::refusal(StatusCode::NOT_IMPLEMENTED));
        };
        let token = Token::new(random());
        self.tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .issue(token, user, proxy, Instant::now());
        let mut secret = HeaderValue::try_from(token.to_hex())?;
        secret.set_sensitive(true);
        let response = Response::builder()
            .header(pairing::VERSION_HEADER, pairing::VERSION)
            .header(pairing::TOKEN_HEADER, secret)
            .header(pairing::FLOW_HEADER, flow.to_hex())
            .body(())?;
        Ok(response)
    }

    /// The connection that a client's token is for.
    fn redeem(&self, user: usize, headers: &HeaderMap) -> Option<(Token, Proxy)> {
        let token = header(headers, pairing::TOKEN_HEADER).and_then(Token::parse)?;
        let mut tokens = self.tokens.lock().unwrap_or_else(PoisonError::into_inner);
        Some((token, tokens.redeem(&token, user, Instant::now())?))
    }

    /// Turn this stream into the recovery channel of another connection.
    async fn join(
        &self,
        user: usize,
        headers: &HeaderMap,
        send: &mut SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        let Some((token, proxy)) = self.redeem(user, headers) else {
            return fallback::refuse(send, StatusCode::FORBIDDEN).await;
        };
        send.send_response(Response::new(())).await?;
        let result = self.channel(&token, proxy, send, &mut recv).await;
        recv.stop_sending(Code::H3_NO_ERROR);
        result?;
        send.finish().await?;
        Ok(())
    }

    /// Recovery for `proxy`, until that or the channel ends.
    async fn channel(
        &self,
        token: &Token,
        proxy: Proxy,
        send: &mut impl Sink,
        recv: &mut impl Source,
    ) -> Result<()> {
        let link = Arc::new(Link::new(Role::Server));
        match proxy {
            Proxy::Ours(proxy) => {
                let client = proxy.remote_address();
                let attached = self.tap.attach(client, Arc::clone(&link));
                link.start(token.epoch());
                tracing::debug!("recovery for {client} is up");
                let inject = |packets| self.tap.inject(client, packets);
                let result = tokio::select! {
                    r = read_channel(&link, inject, &mut recv) => r,
                    r = write_channel(&link, send) => r,
                    () = until(|| proxy.close_reason().is_some()) => Ok(()),
                    () = until(|| proxy.remote_address() != client) => Ok(()),
                };
                tracing::debug!("recovery for {client} is down: {:?}", link.stats());
                drop(attached);
                result
            }
            #[cfg(target_os = "linux")]
            Proxy::Front(client) => {
                let front = self.front.as_ref().context("no front")?;
                let attached = front.attach(client, Arc::clone(&link));
                link.start(token.epoch());
                tracing::debug!("recovery for {client} behind the front is up");
                let inject = |packets| front.inject(client, packets);
                let result = tokio::select! {
                    r = read_channel(&link, inject, &mut recv) => r,
                    r = write_channel(&link, send) => r,
                    () = until(|| front.is_quiet(client, GONE)) => Ok(()),
                };
                tracing::debug!("recovery for {client} is down: {:?}", link.stats());
                drop(attached);
                result
            }
        }
    }
}

/// The answer to a client that gets its tunnel, and whether that is padded.
fn accept(headers: &HeaderMap) -> Result<(Response<()>, bool)> {
    let padded = padding::choose(
        header(headers, padding::REQUEST_HEADER),
        headers.contains_key(padding::PADDING_HEADER),
    );
    let mut response = Response::builder();
    if padded {
        response = response
            .header(padding::PADDING_HEADER, padding::header_value(random()))
            .header(padding::REPLY_HEADER, "1");
    }
    Ok((response.body(())?, padded))
}

#[cfg(target_os = "linux")]
impl Shared {
    /// A request for a TCP tunnel or for recovery, passed on by the front.
    async fn front_request(
        &self,
        request: Request<h2::RecvStream>,
        mut respond: h2::server::SendResponse<Bytes>,
    ) -> Result<()> {
        let (head, body) = request.into_parts();
        let headers = &head.headers;
        let authority = head.uri.authority().map_or("", |a| a.as_str());
        let mut refuse = |status| -> Result<()> {
            respond.send_response(fallback::refusal(status), true)?;
            Ok(())
        };
        if head.method != Method::CONNECT || head.extensions.get::<h2::ext::Protocol>().is_some() {
            return refuse(StatusCode::NOT_IMPLEMENTED);
        }
        let Some(user) = self.authenticate(headers) else {
            return refuse(StatusCode::METHOD_NOT_ALLOWED);
        };
        let mut recv = FromFront::new(body);
        let mut send;
        let result = match authority {
            pairing::PAIR_AUTHORITY => {
                let client = header(headers, PEER_HEADER).and_then(|a| a.parse().ok());
                let (Some(front), Some(client)) = (&self.front, client) else {
                    return refuse(StatusCode::NOT_IMPLEMENTED);
                };
                let answer = self.offer(Proxy::Front(client), front.flow(client), user, headers)?;
                respond.send_response(answer, true)?;
                return Ok(());
            }
            pairing::JOIN_AUTHORITY => {
                let Some((token, proxy)) = self.redeem(user, headers) else {
                    return refuse(StatusCode::FORBIDDEN);
                };
                send = ToFront(respond.send_response(Response::new(()), false)?);
                let result = self.channel(&token, proxy, &mut send, &mut recv).await;
                match result {
                    Ok(()) => send.end().await,
                    Err(e) => Err(e),
                }
            }
            _ => {
                let Ok(target) = authority.parse::<Target>() else {
                    return refuse(StatusCode::BAD_REQUEST);
                };
                let tcp = match tunnel::connect(&target, self.allow_private).await {
                    Ok(tcp) => tcp,
                    Err(e) => {
                        tracing::debug!("{target}: {e:#}");
                        return refuse(StatusCode::BAD_GATEWAY);
                    }
                };
                let (response, padded) = accept(headers)?;
                send = ToFront(respond.send_response(response, false)?);
                tunnel::run(&mut send, &mut recv, tcp, padded).await
            }
        };
        if result.is_err() {
            send.abort();
        }
        result
    }
}

async fn read_channel(
    link: &Link,
    inject: impl Fn(Vec<Vec<u8>>),
    recv: &mut impl Source,
) -> Result<()> {
    while let Some(mut data) = recv.next().await? {
        while data.has_remaining() {
            let chunk = data.chunk();
            let len = chunk.len();
            inject(link.read(chunk)?);
            data.advance(len);
        }
    }
    Ok(())
}

async fn write_channel(link: &Link, send: &mut impl Sink) -> Result<()> {
    loop {
        let records = link.next_write().await;
        send.data(records.into()).await?;
    }
}

/// Look every now and then.
async fn until(condition: impl Fn() -> bool) {
    while !condition() {
        tokio::time::sleep(ADDRESS_CHECK).await;
    }
}
