//! Connections and requests.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use http::header::{self, HeaderMap, HeaderName, HeaderValue, PROXY_AUTHORIZATION};
use http::{Method, StatusCode};
use kanade_link::{Link, random};
use kanade_proto::basic::Credentials;
use kanade_proto::pairing::{self, Flow, Token, Tokens};
use kanade_proto::recovery::Role;
use kanade_proto::{bound, datagram, padding, target::Target};
use quinn::congestion::{BbrConfig, ControllerFactory, CubicConfig};
use quinn::{
    Endpoint, IdleTimeout, MtuDiscoveryConfig, Runtime, TokioRuntime, TransportConfig, VarInt,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::config::{Config, Congestion, Tls};
use crate::envoy::request::Request;
use crate::envoy::{self, code, endpoint, tls};
use crate::http3::{self, RecvStream, SendStream, WrongLength, dated};
use crate::known::Known;
use crate::tap::Tap;
use crate::udp::{self, Bound, Flows, Sockets};
use crate::{fallback, tunnel};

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

struct Shared {
    users: Vec<Credentials>,
    fallback: Option<SocketAddr>,
    allow_private: bool,
    tap: Arc<Tap>,
    tokens: Mutex<Tokens<quinn::Connection>>,
    known: Known,
    /// For connections from known addresses.
    known_config: Mutex<Arc<quinn::ServerConfig>>,
}

/// A bound server.
pub struct Server {
    endpoint: Endpoint,
    shared: Arc<Shared>,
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
        server_configs(&config.tls, config.congestion).map(drop)
    }

    /// Load the certificate and bind the socket. Needs a tokio runtime.
    pub fn bind(config: Config) -> Result<Self> {
        let [server_config, known_config] = server_configs(&config.tls, config.congestion)?;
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
        let shared = Shared {
            users: config.credentials()?,
            fallback: config.fallback.address()?,
            allow_private: config.allow_private_targets,
            tap,
            tokens: Mutex::default(),
            known: Known::default(),
            known_config: Mutex::new(Arc::new(known_config)),
        };
        Ok(Self {
            endpoint,
            shared: Arc::new(shared),
            tls: config.tls,
            congestion: config.congestion,
        })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Read the certificate again, for connections from now on.
    pub fn reload_certificate(&self) -> Result<()> {
        let [config, known_config] = server_configs(&self.tls, self.congestion)?;
        self.endpoint.set_server_config(Some(config));
        *self.shared.known_config() = Arc::new(known_config);
        Ok(())
    }

    /// Serve until [`close`](Self::close).
    pub async fn run(&self) {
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

/// How to treat strangers, and how known addresses.
fn server_configs(tls: &Tls, congestion: Congestion) -> Result<[quinn::ServerConfig; 2]> {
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
    let mut known = config.clone();
    config.transport_config(Arc::new(transport(congestion, None)));
    let discovery = MtuDiscoveryConfig::default();
    known.transport_config(Arc::new(transport(congestion, Some(discovery))));
    Ok([config, known])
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
    let config = shared
        .known
        .contains(Instant::now(), incoming.remote_address().ip())
        .then(|| Arc::clone(&shared.known_config()));
    let mut connecting = endpoint::accept(incoming, config)?;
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

fn value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

impl Shared {
    fn known_config(&self) -> MutexGuard<'_, Arc<quinn::ServerConfig>> {
        let config = self.known_config.lock();
        config.unwrap_or_else(PoisonError::into_inner)
    }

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
        if request.method != Method::CONNECT {
            let client = quic.remote_address().ip();
            return match self.fallback {
                Some(upstream) => fallback::forward(upstream, client, request, send, recv).await,
                None => send.answer(StatusCode::NOT_FOUND).await,
            };
        }
        if request.is_misplaced_udp() {
            // Envoy announces a body and then forgets to send it.
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("37"));
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
            send.send_head(StatusCode::NOT_FOUND, &dated(headers))
                .await?;
            return Err(quic.closed().await.into());
        }
        let headers = &request.headers;
        let Some(user) = self.authenticate(headers) else {
            // Envoy refuses to proxy only where it has something to serve.
            let status = match (&request.protocol, &self.fallback) {
                (Some(_), Some(_)) => StatusCode::FORBIDDEN,
                _ => StatusCode::NOT_FOUND,
            };
            return send.answer(status).await;
        };
        self.known
            .insert(Instant::now(), quic.remote_address().ip());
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
                .udp(quic, flows, target.as_ref(), headers, send, recv)
                .await;
        }
        match request.authority.as_str() {
            pairing::PAIR_AUTHORITY => self.pair(quic, user, headers, send).await,
            pairing::JOIN_AUTHORITY => self.join(user, headers, send, recv).await,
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
        let tcp = match tunnel::connect(target, self.allow_private).await {
            Ok(tcp) => tcp,
            Err(e) => {
                tracing::debug!("{target}: {e:#}");
                return send.answer(StatusCode::BAD_GATEWAY).await;
            }
        };
        let padded = padding::choose(
            value(headers, padding::REQUEST_HEADER),
            headers.contains_key(padding::PADDING_HEADER),
        );
        let mut answer = HeaderMap::new();
        if padded {
            let padding = padding::header_value(random()).try_into()?;
            answer.insert(HeaderName::from_static(padding::PADDING_HEADER), padding);
            let chosen = HeaderValue::from_static("1");
            answer.insert(HeaderName::from_static(padding::REPLY_HEADER), chosen);
        }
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
        headers: &HeaderMap,
        send: &mut SendStream,
        recv: &mut RecvStream,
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
                return send.answer(StatusCode::BAD_GATEWAY).await;
            }
        };
        let parts = value(headers, datagram::PARTS_HEADER) == Some(datagram::PARTS_VERSION);
        let mut answer = HeaderMap::new();
        let mut add = |name, value| {
            answer.insert(HeaderName::from_static(name), value);
        };
        add(
            datagram::CAPSULE_HEADER,
            HeaderValue::from_static(datagram::CAPSULE_VALUE),
        );
        if parts {
            add(
                datagram::PARTS_HEADER,
                HeaderValue::from_static(datagram::PARTS_VERSION),
            );
        }
        if let Sockets::Any(any) = &sockets {
            add(
                bound::BIND_HEADER,
                HeaderValue::from_static(bound::BIND_VALUE),
            );
            add(bound::ADDRESS_HEADER, any.addresses().try_into()?);
        }
        let flow = flows.open(send.index(), sockets);
        send.send_head(StatusCode::OK, &answer).await?;
        flow.run(quic, send, recv, parts).await?;
        send.finish()
    }

    /// Offer recovery for the connection this request came on.
    async fn pair(
        &self,
        quic: &quinn::Connection,
        user: usize,
        headers: &HeaderMap,
        send: &mut SendStream,
    ) -> Result<()> {
        let flow = self.tap.flow(quic.remote_address());
        let (Some(pairing::VERSION), Some(flow)) = (value(headers, pairing::VERSION_HEADER), flow)
        else {
            return send.answer(StatusCode::NOT_IMPLEMENTED).await;
        };
        let token = Token::new(random());
        self.tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .issue(token, user, quic.clone(), Instant::now());
        let mut secret = HeaderValue::try_from(token.to_hex())?;
        secret.set_sensitive(true);
        let mut answer = HeaderMap::new();
        for (name, value) in [
            (
                pairing::VERSION_HEADER,
                HeaderValue::from_static(pairing::VERSION),
            ),
            (pairing::TOKEN_HEADER, secret),
            (pairing::FLOW_HEADER, flow.to_hex().try_into()?),
        ] {
            answer.insert(HeaderName::from_static(name), value);
        }
        send.send_head(StatusCode::OK, &answer).await?;
        send.finish()
    }

    /// Turn this stream into the recovery channel of another connection.
    async fn join(
        &self,
        user: usize,
        headers: &HeaderMap,
        send: &mut SendStream,
        recv: &mut RecvStream,
    ) -> Result<()> {
        let token = value(headers, pairing::TOKEN_HEADER).and_then(Token::parse);
        let proxy = token.and_then(|token| {
            let mut tokens = self.tokens.lock().unwrap_or_else(PoisonError::into_inner);
            Some((token, tokens.redeem(&token, user, Instant::now())?))
        });
        let Some((token, proxy)) = proxy else {
            return send.answer(StatusCode::FORBIDDEN).await;
        };
        let client = proxy.remote_address();
        let link = Arc::new(Link::new(Role::Server));
        let attached = self.tap.attach(client, Arc::clone(&link));
        link.start(token.epoch());
        send.send_head(StatusCode::OK, &HeaderMap::new()).await?;
        tracing::debug!("recovery for {client} is up");
        let result = tokio::select! {
            r = self.read_channel(&link, client, recv) => r,
            r = write_channel(&link, send) => r,
            () = until(|| proxy.close_reason().is_some()) => Ok(()),
            () = until(|| proxy.remote_address() != client) => Ok(()),
        };
        tracing::debug!("recovery for {client} is down: {:?}", link.stats());
        drop(attached);
        result?;
        send.finish()
    }

    async fn read_channel(
        &self,
        link: &Link,
        client: SocketAddr,
        recv: &mut RecvStream,
    ) -> Result<()> {
        while let Some(data) = recv.recv_data().await? {
            self.tap.inject(client, link.read(&data)?);
        }
        Ok(())
    }
}

async fn write_channel(link: &Link, send: &mut SendStream) -> Result<()> {
    loop {
        let records = link.next_write().await;
        send.send_data(records.into()).await?;
    }
}

/// Look every now and then.
async fn until(condition: impl Fn() -> bool) {
    while !condition() {
        tokio::time::sleep(ADDRESS_CHECK).await;
    }
}
