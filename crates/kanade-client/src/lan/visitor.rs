//! Goes into the network behind a gateway.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kanade_proto::lan::{self, PublicKey, Reply, Request};
use kanade_proto::pairing::Token;
use kanade_proto::{datagram, target::Target};
use socket2::SockRef;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, copy_bidirectional_with_sizes};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::{BUFFER, Cipher, Device, HANDSHAKE_TIMEOUT, Session, nobody};
use crate::transport::Transport;
use crate::tunnel::{Client, Flow, Refused};

/// Longer than the gateway takes to connect.
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// A network that this device may visit.
pub struct Visitor {
    id: String,
    tls: TlsConnector,
}

impl std::fmt::Debug for Visitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Visitor")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A TCP connection in the other network.
#[derive(Debug)]
pub struct Visit(Box<TlsStream<DuplexStream>>);

impl Visitor {
    /// To the gateway with this ID and key.
    pub fn new(device: &Device, id: &str, gateway: PublicKey) -> Result<Self> {
        let config = device.client(gateway)?;
        Ok(Self {
            id: id.to_owned(),
            tls: Arc::new(config).into(),
        })
    }

    /// The ID of the gateway.
    pub fn id(&self) -> &str {
        &self.id
    }

    fn headers(&self) -> Vec<(&'static str, String)> {
        vec![(lan::GATEWAY_HEADER, self.id.clone())]
    }

    /// The server's refusals mean something else here than for a target.
    fn explain(&self, error: anyhow::Error) -> anyhow::Error {
        let why = match error.downcast_ref::<Refused>().map(|r| r.0) {
            // The front says the same to a wrong login.
            Some(403) => "is closed to this user, or the login is wrong",
            Some(502) => "is not there",
            Some(504) => "does not answer",
            _ => return error,
        };
        error.context(format!("gateway {} {why}", self.id))
    }

    async fn call<T: Transport>(
        &self,
        client: &Client<T>,
        request: Request,
    ) -> Result<TlsStream<DuplexStream>> {
        let tunnel = client.open_with(lan::CALL_AUTHORITY, self.headers()).await;
        let tunnel = tunnel.map_err(|e| self.explain(e))?;
        let tls = self.tls.connect(nobody(), tunnel.into_stream(client));
        let mut tls = timeout(HANDSHAKE_TIMEOUT, tls)
            .await
            .context("the gateway does not speak")?
            .context("no session with the gateway")?;
        tls.write_all(&request.to_bytes()).await?;
        tls.flush().await?;
        let reply = timeout(REPLY_TIMEOUT, tls.read_u8())
            .await
            .context("the gateway does not reply")??;
        match Reply::parse(reply)? {
            Reply::Open => Ok(tls),
            Reply::NotAllowed => bail!("gateway {} does not allow this", self.id),
            Reply::Unreachable => bail!("gateway {} cannot reach the target", self.id),
        }
    }

    pub async fn open<T: Transport>(&self, client: &Client<T>, target: &Target) -> Result<Visit> {
        let request = Request {
            target: lan::address(target).context("only IPv4 addresses behind a gateway")?,
            packets: None,
        };
        let call = self.call(client, request).await?;
        Ok(Visit(Box::new(call)))
    }

    /// A UDP flow, with the [`Session`] that its packets need.
    pub async fn open_udp<T: Transport>(
        &self,
        client: &Client<T>,
        target: &Target,
    ) -> Result<Flow<T::Stream, T::Datagrams>> {
        let address = lan::address(target).context("only IPv4 addresses behind a gateway")?;
        let path = datagram::path(&lan::CALL_AUTHORITY.parse()?);
        let flow = client.flow(&path, false, self.headers()).await;
        let (head, mut flow) = flow.map_err(|e| self.explain(e))?;
        let token = head.header(lan::CALL_HEADER).and_then(Token::parse);
        let request = Request {
            target: address,
            packets: Some(token.context("the server has no gateways")?),
        };
        let call = self.call(client, request).await?;
        let (_, connection) = call.get_ref();
        flow.session = Some(Session {
            cipher: Cipher::new(connection, true)?,
            _call: call,
        });
        Ok(flow)
    }
}

impl Visit {
    /// Copy both ways until both directions have ended or one has failed.
    /// `early` came from `local` before the connection was open.
    pub async fn run(mut self, mut local: TcpStream, early: Vec<u8>) -> Result<()> {
        let result = async {
            self.0.write_all(&early).await?;
            self.0.flush().await?;
            copy_bidirectional_with_sizes(&mut self.0, &mut local, BUFFER, BUFFER).await
        };
        if let Err(e) = result.await {
            // A plain close would tell the application that it has
            // everything.
            let _ = SockRef::from(&local).set_linger(Some(Duration::ZERO));
            return Err(e.into());
        }
        Ok(())
    }
}
