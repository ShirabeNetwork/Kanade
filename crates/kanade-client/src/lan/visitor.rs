//! Goes into the network behind a gateway.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kanade_proto::lan::{self, PublicKey, Reply, Request};
use kanade_proto::pairing::Token;
use kanade_proto::{datagram, target::Target};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::{Cipher, Device, HANDSHAKE_TIMEOUT, Session, nobody};
use crate::meter::{Connection, Data, Meter};
use crate::transport::Transport;
use crate::tunnel::{Client, Flow, Refused, cut, download, upload};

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
pub struct Visit {
    stream: Box<TlsStream<DuplexStream>>,
    meter: Arc<Meter>,
}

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
        Ok(Visit {
            stream: Box::new(call),
            meter: Arc::clone(client.meter()),
        })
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
    pub async fn run(self, local: TcpStream, early: Vec<u8>) -> Result<()> {
        self.carry(local, early, None).await
    }

    pub(crate) async fn carry(
        self,
        mut local: TcpStream,
        early: Vec<u8>,
        connection: Option<&Connection>,
    ) -> Result<()> {
        cut(&local, true);
        let (mut from_app, mut to_app) = local.split();
        let (mut from_gateway, mut to_gateway) = tokio::io::split(self.stream);
        let early = Data::new(early, &self.meter);
        let late = Data::new(Vec::new(), &self.meter);
        tokio::try_join!(
            upload(early, &mut from_app, &mut to_gateway, None, connection),
            download(late, &mut from_gateway, &mut to_app, None, connection),
        )?;
        cut(&local, false);
        Ok(())
    }
}
