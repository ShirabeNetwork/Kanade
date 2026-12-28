//! Connections and requests.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
#[cfg(target_os = "linux")]
use bytes::Bytes;
use http::header::{HeaderMap, HeaderName, HeaderValue, PROXY_AUTHORIZATION};
use http::{Method, StatusCode};
use kanade_link::{Link, random};
use kanade_proto::basic::Credentials;
use kanade_proto::pairing::{self, Flow, Token, Tokens};
use kanade_proto::recovery::Role;
use kanade_proto::{bound, datagram, lan, padding, target::Target, version};
use quinn::congestion::{BbrConfig, ControllerFactory, CubicConfig};
use quinn::{
    Endpoint, IdleTimeout, MtuDiscoveryConfig, Runtime, TokioRuntime, TransportConfig, VarInt,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::admission::Admission;
use crate::config::{Config, Congestion, Tls};
use crate::envoy::request::Request;
use crate::envoy::{self, code, endpoint, tls};
#[cfg(target_os = "linux")]
use crate::front::{Front, PEER_HEADER};
use crate::gateways::Gateways;
use crate::http3::{self, RecvStream, SendStream, WrongLength};
#[cfg(target_os = "linux")]
use crate::plain::{self, FromFront, ToFront};
use crate::reach::Policy;
use crate::tap::Tap;
use crate::tunnel::{self, Sink, Source};
use crate::udp::{self, Bound, Flows, Sockets};

/// Data on its way to the client, on all streams: 200 ms at 1.3 Gbit/s.
const SEND_WINDOW: u32 = 32 << 20;
/// Datagrams that congestion control holds back. When there are more, the
/// oldest are dropped: what is late is worth less than what is not.
const DATAGRAM_BUFFER: usize = 256 << 10;
const SOCKET_BUFFER: usize = 4 << 20;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
/// How often a recovery channel checks that its connection's client has not
/// moved to another address.
const ADDRESS_CHECK: Duration = Duration::from_secs(1);
/// A front sends its clients packets of 1200 bytes and drops datagrams that
/// do not fit. This leaves room for the headers.
const LARGEST_BEHIND_FRONT: usize = 1170;
/// A front's client that says nothing for so long has gone. Envoy gives up
/// earlier.
#[cfg(target_os = "linux")]
const GONE: Duration = Duration::from_secs(360);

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
    policy: Arc<Policy>,
    admission: Admission,
    tap: Arc<Tap>,
    tokens: Mutex<Tokens<Proxy>>,
    gateways: Gateways,
    /// All clients come through an Envoy on this machine.
    has_front: bool,
    #[cfg(target_os = "linux")]
    front: Option<Arc<Front>>,
}

/// Only the test harness can construct a direct peer for transport tests.
enum Mode {
    Envoy,
    #[cfg(test)]
    TestPeer,
}

/// A bound server.
pub struct Server {
    endpoint: Endpoint,
    shared: Arc<Shared>,
    #[cfg(target_os = "linux")]
    plain: Option<plain::Listener>,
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
    /// Whether the certificate and key of a [loaded](Config::load)
    /// configuration are usable too. Opens no socket.
    pub fn check(config: &Config) -> Result<()> {
        config.front()?;
        server_config(&config.tls, config.congestion).map(drop)
    }

    /// Load the certificate and bind the sockets. Needs a tokio runtime.
    pub fn bind(config: Config) -> Result<Self> {
        Self::start(config, Mode::Envoy)
    }

    #[cfg(test)]
    pub(crate) fn test_peer(config: Config) -> Result<Self> {
        anyhow::ensure!(
            config.listen.ip().is_loopback(),
            "test peer must use loopback"
        );
        Self::start(config, Mode::TestPeer)
    }

    fn start(config: Config, mode: Mode) -> Result<Self> {
        let front = match mode {
            Mode::Envoy => Some(config.front()?),
            #[cfg(test)]
            Mode::TestPeer => None,
        };
        let server_config = server_config(&config.tls, config.congestion)?;
        let runtime = Arc::new(TokioRuntime);
        let socket = udp_socket(config.listen)
            .with_context(|| format!("cannot listen on {}", config.listen))?;
        let tap = Arc::new(Tap::new(runtime.wrap_udp_socket(socket)?));
        let endpoint = Endpoint::new_with_abstract_socket(
            endpoint::config()?,
            Some(server_config),
            Arc::clone(&tap) as _,
            runtime,
        )?;
        #[cfg(target_os = "linux")]
        let plain = front
            .map(|f| plain::Listener::bind(&f.socket))
            .transpose()
            .context("cannot bind the HTTP/2 backend")?;
        let shared = Shared {
            users: config.credentials()?,
            policy: Arc::new(Policy::new(
                config.allow_private_targets,
                &config.deny_targets,
            )),
            admission: Admission::new(
                config.max_tunnels,
                config.max_tunnels_per_user,
                config.users.len(),
            ),
            tap,
            tokens: Mutex::default(),
            gateways: Gateways::new(&config.users),
            has_front: front.is_some(),
            #[cfg(target_os = "linux")]
            front: match front {
                Some(front) if front.recovery => watch(front.port)?,
                _ => None,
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

    /// Tunnels from the front.
    #[cfg(target_os = "linux")]
    async fn http2(&self, listener: &plain::Listener) {
        loop {
            let Ok(stream) = listener.accept().await else {
                // Too many open files, for example. That can pass.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let shared = Arc::clone(&self.shared);
            tokio::spawn(async move {
                let result = front_connection(shared, stream).await;
                if let Err(e) = result {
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
        let code = VarInt::from_u64(code::NO_ERROR).unwrap_or_default();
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
    tls::issue_tickets(&mut tls)?;

    let crypto = Arc::new(tls::Config::new(tls)?);
    let mut config = quinn::ServerConfig::new(crypto, endpoint::token_key());
    endpoint::issue_tokens(&mut config);
    config.transport_config(Arc::new(transport(
        congestion,
        Some(MtuDiscoveryConfig::default()),
    )));
    Ok(config)
}

fn transport(congestion: Congestion, discovery: Option<MtuDiscoveryConfig>) -> TransportConfig {
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(envoy::MAX_STREAMS.into())
        .max_concurrent_uni_streams(envoy::MAX_UNIDIRECTIONAL_STREAMS.into())
        .stream_receive_window(envoy::STREAM_WINDOW.into())
        .receive_window(envoy::CONNECTION_WINDOW.into())
        .send_window(SEND_WINDOW.into())
        .datagram_send_buffer_size(DATAGRAM_BUFFER)
        .mtu_discovery_config(discovery)
        .initial_rtt(envoy::INITIAL_RTT)
        .max_idle_timeout(Some(IdleTimeout::from(VarInt::from_u32(
            envoy::IDLE_TIMEOUT_MS + envoy::IDLE_GRACE_MS as u32,
        ))))
        .congestion_controller_factory(match congestion {
            Congestion::Bbr => {
                Arc::new(BbrConfig::default()) as Arc<dyn ControllerFactory + Send + Sync>
            }
            Congestion::Cubic => Arc::new(CubicConfig::default()),
        });
    transport
}

async fn connection(shared: Arc<Shared>, incoming: quinn::Incoming) -> Result<()> {
    let mut connecting = endpoint::accept(incoming, None)?;
    // Only then is it known that the client allows streams.
    let id = {
        let data = timeout(HANDSHAKE_TIMEOUT, connecting.handshake_data()).await??;
        data.downcast_ref::<Option<Flow>>().copied().flatten()
    };
    // What the server says first goes out with its part of the handshake.
    let (quic, handshake) = connecting
        .into_0rtt()
        .map_err(|_| anyhow::anyhow!("no connection"))?;
    let flows = Arc::new(Flows::default());
    // End with this function: they would keep the connection open.
    let mut tasks = JoinSet::new();
    tasks.spawn({
        let (flows, quic) = (Arc::clone(&flows), quic.clone());
        async move { flows.forward(&quic).await }
    });
    tasks.spawn({
        let quic = quic.clone();
        // The loop below fails for the same reason.
        async move { http3::control(&quic).await.unwrap_or_default() }
    });
    if timeout(HANDSHAKE_TIMEOUT, handshake).await.is_err() {
        quic.close(VarInt::default(), b"");
    }
    loop {
        let (send, recv) = match quic.accept_bi().await {
            Ok(streams) => streams,
            Err(e) => {
                if let Some(id) = id {
                    shared.tap.ended(id, quic.remote_address(), None);
                }
                return Err(e.into());
            }
        };
        let shared = Arc::clone(&shared);
        let flows = Arc::clone(&flows);
        let quic = quic.clone();
        tokio::spawn(async move {
            let send = SendStream::new(send);
            let recv = RecvStream::new(recv, quic.clone());
            if let Err(e) = shared.stream(&quic, &flows, send, recv).await {
                tracing::debug!("request from {}: {e:#}", quic.remote_address());
            }
        });
    }
}

/// Recovery for the front's clients, if this process may have it.
#[cfg(target_os = "linux")]
fn watch(port: u16) -> Result<Option<Arc<Front>>> {
    match Front::open(port) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            tracing::warn!("clients cannot have `recovery`: that needs CAP_NET_RAW");
            Ok(None)
        }
        front => front.map(Some).context("cannot watch the front's packets"),
    }
}

#[cfg(target_os = "linux")]
async fn front_connection(
    shared: Arc<Shared>,
    io: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
) -> Result<()> {
    let mut http = timeout(HANDSHAKE_TIMEOUT, plain::handshake(io)).await??;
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

fn value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

impl Shared {
    /// The user a request comes from. Looks at all of them, so that the time
    /// it takes does not tell which names exist.
    fn authenticate(&self, headers: &HeaderMap) -> Option<usize> {
        if !version::agrees(
            headers
                .get_all(version::HEADER)
                .iter()
                .map(HeaderValue::as_bytes),
        ) {
            return None;
        }
        let mut auth = headers.get_all(PROXY_AUTHORIZATION).iter();
        let given = auth.next()?.as_bytes();
        if auth.next().is_some() {
            return None;
        }
        let users = self.users.iter().enumerate();
        users.fold(
            None,
            |found, (i, user)| {
                if user.accepts(given) { Some(i) } else { found }
            },
        )
    }

    /// One request, and what becomes of its stream if that fails: dropping
    /// it would look like a normal end.
    async fn stream(
        &self,
        quic: &quinn::Connection,
        flows: &Flows,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        let mut is_tunnel = false;
        let stopped = send.stopped();
        let result = async {
            let Some(mut request) = recv.request(&mut send).await? else {
                return Ok(());
            };
            is_tunnel = request.method == Method::CONNECT;
            if request.content_length.is_some() {
                // Fails if there is no body.
                recv.has_ended().await?;
            }
            if request.expects_continue() {
                let status = StatusCode::CONTINUE;
                send.send_head(status, &HeaderMap::new()).await?;
            }
            self.request(quic, flows, request, &mut send, &mut recv)
                .await
        };
        let result = tokio::select! {
            result = result => result,
            Some(code) = stopped => {
                send.reset(code);
                if !is_tunnel {
                    recv.drain().await?;
                }
                anyhow::bail!("the client does not want the answer");
            }
        };
        let Err(error) = &result else {
            return Ok(());
        };
        match error.downcast_ref() {
            Some(quinn::ReadError::Reset(_)) if !is_tunnel => {
                // Envoy says nothing more about it.
                let stopped = send.stopped();
                tokio::select! {
                    _ = quic.closed() => {}
                    Some(code) = stopped => send.reset(code),
                }
            }
            _ if error.is::<WrongLength>() => send.reset(code::GENERAL_PROTOCOL_ERROR),
            _ if is_tunnel => send.reset(code::CONNECT_ERROR),
            _ => send.reset(code::REQUEST_REJECTED),
        }
        result
    }

    async fn request(
        &self,
        quic: &quinn::Connection,
        flows: &Flows,
        request: Request,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        if request.method != Method::CONNECT
            || (self.has_front && request.protocol.as_deref() != Some(datagram::PROTOCOL))
        {
            return send.answer(StatusCode::NOT_FOUND).await;
        }
        if request.is_misplaced_udp() {
            return send.answer(StatusCode::NOT_FOUND).await;
        }
        let headers = &request.headers;
        let Some(user) = self.authenticate(headers) else {
            return send.answer(StatusCode::NOT_FOUND).await;
        };
        let Some(_permits) = self.admission.try_open(user) else {
            return send.answer(StatusCode::TOO_MANY_REQUESTS).await;
        };
        if let Some(protocol) = &request.protocol {
            let bind = value(headers, bound::BIND_HEADER) == Some(bound::BIND_VALUE);
            let target = match datagram::parse_path(&request.path) {
                // Also if it asks to bind: the answer says that it is not.
                Some(target) => Some(target),
                None if bind && request.path == bound::PATH => None,
                None => return send.answer(StatusCode::BAD_REQUEST).await,
            };
            if protocol != datagram::PROTOCOL {
                return send.answer(StatusCode::BAD_REQUEST).await;
            }
            return self
                .udp(quic, flows, target.as_ref(), (user, headers), send, recv)
                .await;
        }
        match request.authority.as_str() {
            pairing::PAIR_AUTHORITY => self.pair(quic, user, send).await,
            pairing::JOIN_AUTHORITY => self.join(user, headers, send, recv).await,
            lan::LISTEN_AUTHORITY => {
                let listening = match self.gateways.listen(user, headers) {
                    Ok(listening) => listening,
                    Err(status) => return send.answer(status).await,
                };
                send.send_head(StatusCode::OK, &accepted_headers()).await?;
                listening.run(send, recv).await
            }
            authority @ (lan::CALL_AUTHORITY | lan::ANSWER_AUTHORITY) => {
                let stream = match self.gateways.stream(user, authority, headers).await {
                    Ok(stream) => stream,
                    Err(status) => return send.answer(status).await,
                };
                let (answer, padded) = accept(headers)?;
                send.send_head(StatusCode::OK, &answer).await?;
                let (mut from, mut to) = tokio::io::split(stream);
                let result = tunnel::copy(send, recv, &mut from, &mut to, padded).await;
                if result.is_err() {
                    recv.stop(code::CONNECT_ERROR);
                }
                result
            }
            authority => match authority.parse() {
                Ok(target) => self.tunnel(&target, headers, send, recv).await,
                Err(_) => send.answer(StatusCode::BAD_REQUEST).await,
            },
        }
    }

    async fn tunnel(
        &self,
        target: &Target,
        headers: &HeaderMap,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        let tcp = match tunnel::connect(target, &self.policy).await {
            Ok(tcp) => tcp,
            Err(e) => {
                tracing::debug!("{target}: {e:#}");
                return send.answer(StatusCode::BAD_GATEWAY).await;
            }
        };
        let (answer, padded) = accept(headers)?;
        send.send_head(StatusCode::OK, &answer).await?;
        let result = tunnel::run(send, recv, tcp, padded).await;
        if result.is_err() {
            recv.stop(code::CONNECT_ERROR);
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
        (user, headers): (usize, &HeaderMap),
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        if !headers
            .get_all(datagram::PARTS_HEADER)
            .iter()
            .map(HeaderValue::as_bytes)
            .eq([datagram::PARTS_VERSION.as_bytes()])
        {
            return send.answer(StatusCode::BAD_REQUEST).await;
        }
        udp::check(quic)?;
        // Until the gateway answers it.
        let mut call = None;
        let reserved = target.map(Target::to_string);
        let sockets = match target {
            Some(_) if reserved.as_deref() == Some(lan::CALL_AUTHORITY) => {
                let (registered, peer) = match self.gateways.call_packets(user, headers) {
                    Ok(called) => called,
                    Err(status) => return send.answer(status).await,
                };
                call = Some(registered);
                Ok(Sockets::Peer(peer))
            }
            Some(_) if reserved.as_deref() == Some(lan::ANSWER_AUTHORITY) => {
                let Some(peer) = self.gateways.answer_packets(user, headers) else {
                    return send.answer(StatusCode::BAD_GATEWAY).await;
                };
                Ok(Sockets::Peer(peer))
            }
            Some(target) => udp::connect(target, &self.policy)
                .await
                .with_context(|| target.to_string())
                .map(Sockets::One),
            None => Bound::new(Arc::clone(&self.policy)).await.map(Sockets::Any),
        };
        let sockets = match sockets {
            Ok(sockets) => sockets,
            Err(e) => {
                tracing::debug!("UDP: {e:#}");
                return send.answer(StatusCode::BAD_GATEWAY).await;
            }
        };
        let mut answer = accepted_headers();
        let mut add = |name, value| {
            answer.insert(HeaderName::from_static(name), value);
        };
        add(
            datagram::CAPSULE_HEADER,
            HeaderValue::from_static(datagram::CAPSULE_VALUE),
        );
        add(
            datagram::PARTS_HEADER,
            HeaderValue::from_static(datagram::PARTS_VERSION),
        );
        if let Sockets::Any(any) = &sockets {
            add(
                bound::BIND_HEADER,
                HeaderValue::from_static(bound::BIND_VALUE),
            );
            add(bound::ADDRESS_HEADER, any.addresses().try_into()?);
        }
        if let Some(call) = &call {
            let mut token = HeaderValue::try_from(call.token.to_hex())?;
            token.set_sensitive(true);
            add(lan::CALL_HEADER, token);
        }
        let flow = flows.open(send.index(), sockets);
        send.send_head(StatusCode::OK, &answer).await?;
        flow.run(quic, send, recv, LARGEST_BEHIND_FRONT).await?;
        send.finish()
    }

    /// Offer recovery for the connection this request came on.
    async fn pair(
        &self,
        quic: &quinn::Connection,
        user: usize,
        send: &mut SendStream,
    ) -> Result<()> {
        // Not for the front's own connection: that loses nothing.
        let flow = self.tap.flow(quic.remote_address());
        let flow = flow.filter(|_| !self.has_front);
        let proxy = Proxy::Ours(quic.clone());
        let Some(answer) = self.offer(proxy, flow, user)? else {
            return send.answer(StatusCode::NOT_IMPLEMENTED).await;
        };
        send.send_head(StatusCode::OK, &answer).await?;
        send.finish()
    }

    /// The answer to a client that wants recovery for `proxy`, whose packets
    /// have the connection ID `flow`.
    fn offer(&self, proxy: Proxy, flow: Option<Flow>, user: usize) -> Result<Option<HeaderMap>> {
        let Some(flow) = flow else {
            return Ok(None);
        };
        let token = Token::new(random());
        self.tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .issue(token, user, proxy, Instant::now());
        let mut secret = HeaderValue::try_from(token.to_hex())?;
        secret.set_sensitive(true);
        let mut answer = accepted_headers();
        for (name, value) in [
            (pairing::TOKEN_HEADER, secret),
            (pairing::FLOW_HEADER, flow.to_hex().try_into()?),
        ] {
            answer.insert(HeaderName::from_static(name), value);
        }
        Ok(Some(answer))
    }

    /// What a client's token is for.
    fn redeem(&self, user: usize, headers: &HeaderMap) -> Option<(Token, Proxy)> {
        let token = value(headers, pairing::TOKEN_HEADER).and_then(Token::parse)?;
        let mut tokens = self.tokens.lock().unwrap_or_else(PoisonError::into_inner);
        Some((token, tokens.redeem(&token, user, Instant::now())?))
    }

    /// Turn this stream into the recovery channel of another connection.
    async fn join(
        &self,
        user: usize,
        headers: &HeaderMap,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        let Some((token, proxy)) = self.redeem(user, headers) else {
            return send.answer(StatusCode::FORBIDDEN).await;
        };
        send.send_head(StatusCode::OK, &accepted_headers()).await?;
        self.channel(&token, proxy, send, recv).await?;
        send.finish()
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
                let _attached = self.tap.attach(client, Arc::clone(&link));
                link.start(token.epoch());
                tracing::debug!("recovery for {client} is up");
                let inject = |packets| self.tap.inject(client, packets);
                let result = tokio::select! {
                    r = read_channel(&link, inject, recv) => r,
                    r = write_channel(&link, send) => r,
                    () = until(|| proxy.close_reason().is_some()) => Ok(()),
                    () = until(|| proxy.remote_address() != client) => Ok(()),
                };
                tracing::debug!("recovery for {client} is down: {:?}", link.stats());
                result
            }
            #[cfg(target_os = "linux")]
            Proxy::Front(client) => {
                let front = self.front.as_ref().context("no front")?;
                let _attached = front.attach(client, Arc::clone(&link));
                link.start(token.epoch());
                tracing::debug!("recovery for {client} behind the front is up");
                let inject = |packets| front.inject(client, packets);
                let result = tokio::select! {
                    r = read_channel(&link, inject, recv) => r,
                    r = write_channel(&link, send) => r,
                    () = until(|| front.is_quiet(client, GONE)) => Ok(()),
                };
                tracing::debug!("recovery for {client} is down: {:?}", link.stats());
                result
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Shared {
    /// A request for a TCP tunnel or for recovery, passed on by the front.
    async fn front_request(
        &self,
        request: http::Request<h2::RecvStream>,
        mut respond: h2::server::SendResponse<Bytes>,
    ) -> Result<()> {
        let (head, body) = request.into_parts();
        let headers = &head.headers;
        let mut refuse = |status| -> Result<()> {
            respond.send_response(plain::response(status, HeaderMap::new()), true)?;
            Ok(())
        };
        if head.method != Method::CONNECT || head.extensions.get::<h2::ext::Protocol>().is_some() {
            return refuse(StatusCode::NOT_IMPLEMENTED);
        }
        let Some(user) = self.authenticate(headers) else {
            return refuse(StatusCode::NOT_FOUND);
        };
        let Some(_permits) = self.admission.try_open(user) else {
            return refuse(StatusCode::TOO_MANY_REQUESTS);
        };
        let authority = head.uri.authority().map_or("", |a| a.as_str());
        let mut recv = FromFront::new(body);
        let mut send;
        let result = match authority {
            pairing::PAIR_AUTHORITY => {
                let client = value(headers, PEER_HEADER).and_then(|a| a.parse::<SocketAddr>().ok());
                let (Some(front), Some(client)) = (&self.front, client) else {
                    return refuse(StatusCode::NOT_IMPLEMENTED);
                };
                if !client.is_ipv4() {
                    return refuse(StatusCode::NOT_IMPLEMENTED);
                }
                let proxy = Proxy::Front(client);
                let Some(answer) = self.offer(proxy, front.flow(client), user)? else {
                    return refuse(StatusCode::NOT_IMPLEMENTED);
                };
                respond.send_response(plain::response(StatusCode::OK, answer), true)?;
                return Ok(());
            }
            pairing::JOIN_AUTHORITY => {
                let Some((token, proxy)) = self.redeem(user, headers) else {
                    return refuse(StatusCode::FORBIDDEN);
                };
                let answer = plain::response(StatusCode::OK, accepted_headers());
                send = ToFront(respond.send_response(answer, false)?);
                let result = self.channel(&token, proxy, &mut send, &mut recv).await;
                result.and_then(|()| send.end())
            }
            lan::LISTEN_AUTHORITY => {
                let listening = match self.gateways.listen(user, headers) {
                    Ok(listening) => listening,
                    Err(status) => return refuse(status),
                };
                let answer = plain::response(StatusCode::OK, accepted_headers());
                send = ToFront(respond.send_response(answer, false)?);
                listening.run(&mut send, &mut recv).await
            }
            lan::CALL_AUTHORITY | lan::ANSWER_AUTHORITY => {
                let stream = match self.gateways.stream(user, authority, headers).await {
                    Ok(stream) => stream,
                    Err(status) => return refuse(status),
                };
                let (answer, padded) = accept(headers)?;
                let answer = plain::response(StatusCode::OK, answer);
                send = ToFront(respond.send_response(answer, false)?);
                let (mut from, mut to) = tokio::io::split(stream);
                tunnel::copy(&mut send, &mut recv, &mut from, &mut to, padded).await
            }
            _ => {
                let Ok(target) = authority.parse::<Target>() else {
                    return refuse(StatusCode::BAD_REQUEST);
                };
                let tcp = match tunnel::connect(&target, &self.policy).await {
                    Ok(tcp) => tcp,
                    Err(e) => {
                        tracing::debug!("{target}: {e:#}");
                        return refuse(StatusCode::BAD_GATEWAY);
                    }
                };
                let (answer, padded) = accept(headers)?;
                send =
                    ToFront(respond.send_response(plain::response(StatusCode::OK, answer), false)?);
                tunnel::run(&mut send, &mut recv, tcp, padded).await
            }
        };
        if result.is_err() {
            send.abort();
        }
        result
    }
}

fn accepted_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(version::HEADER, HeaderValue::from_static(version::WIRE));
    headers
}

/// The answer to a client that gets its tunnel, and whether that is padded.
fn accept(headers: &HeaderMap) -> Result<(HeaderMap, bool)> {
    let padded = padding::choose(
        value(headers, padding::REQUEST_HEADER),
        headers.contains_key(padding::PADDING_HEADER),
    );
    let mut answer = accepted_headers();
    if padded {
        let padding = kanade_link::padding_header().try_into()?;
        answer.insert(HeaderName::from_static(padding::PADDING_HEADER), padding);
        let chosen = HeaderValue::from_static("1");
        answer.insert(HeaderName::from_static(padding::REPLY_HEADER), chosen);
    }
    Ok((answer, padded))
}

async fn read_channel(
    link: &Link,
    inject: impl Fn(Vec<Vec<u8>>),
    recv: &mut impl Source,
) -> Result<()> {
    while let Some(data) = recv.next().await? {
        inject(link.read(&data)?);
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
