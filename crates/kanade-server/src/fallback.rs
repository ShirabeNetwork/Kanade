//! Everything that is not an authenticated tunnel: a plain reverse proxy.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use anyhow::{Context, Result};
use bytes::{Buf, Bytes};
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Channel, Either, Empty};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::tunnel::{RecvStream, SendStream};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Headers that belong to one connection (RFC 9110, section 7.6.1).
const HOP_BY_HOP: [HeaderName; 8] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

#[derive(Debug)]
struct Aborted;

impl fmt::Display for Aborted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the client aborted its request")
    }
}

impl std::error::Error for Aborted {}

/// A response without a body.
pub fn refusal(status: StatusCode) -> Response<()> {
    let mut response = Response::new(());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    if status == StatusCode::METHOD_NOT_ALLOWED {
        headers.insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
    }
    response
}

pub async fn refuse(send: &mut SendStream, status: StatusCode) -> Result<()> {
    send.send_response(refusal(status)).await?;
    send.finish().await?;
    Ok(())
}

/// Let `upstream` answer `request`.
pub async fn forward(
    upstream: &str,
    client: IpAddr,
    request: Request<()>,
    send: &mut SendStream,
    mut recv: RecvStream,
) -> Result<()> {
    // Aborted when this function returns.
    let mut tasks = JoinSet::new();
    // HTTP/1.1 announces a body in the headers, so find out if there is one.
    let first = recv.recv_data().await?;
    let body = match first {
        None => Either::Left(Empty::<Bytes>::new()),
        Some(first) => {
            let (mut sender, body) = Channel::<Bytes, Aborted>::new(1);
            let mut data = to_bytes(first);
            tasks.spawn(async move {
                while sender.send_data(data).await.is_ok() {
                    data = match recv.recv_data().await {
                        Ok(Some(more)) => to_bytes(more),
                        Ok(None) => return,
                        Err(_) => return sender.abort(Aborted),
                    };
                }
            });
            Either::Right(body)
        }
    };
    let mut response = match exchange(upstream, client, request, body, &mut tasks).await {
        Ok(response) => response,
        Err(e) => {
            tracing::warn!("fallback {upstream}: {e:#}");
            return refuse(send, StatusCode::BAD_GATEWAY).await;
        }
    };
    let mut head = Response::new(());
    *head.status_mut() = response.status();
    *head.headers_mut() = std::mem::take(response.headers_mut());
    end_to_end(head.headers_mut());
    send.send_response(head).await?;
    while let Some(frame) = response.body_mut().frame().await {
        if let Ok(data) = frame?.into_data() {
            send.send_data(data).await?;
        }
    }
    send.finish().await?;
    Ok(())
}

async fn exchange<B>(
    upstream: &str,
    client: IpAddr,
    request: Request<()>,
    body: B,
    tasks: &mut JoinSet<()>,
) -> Result<Response<Incoming>>
where
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(upstream))
        .await
        .context("timed out")??;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await?;
    tasks.spawn(async {
        // The exchange reports the same error.
        let _ = connection.await;
    });
    Ok(sender
        .send_request(to_http1(client, request)?.map(|()| body))
        .await?)
}

fn to_http1(client: IpAddr, request: Request<()>) -> Result<Request<()>> {
    let (mut head, ()) = request.into_parts();
    let host = head.uri.authority().map(|a| a.as_str().to_owned());
    let path = head.uri.path_and_query().map_or("/", |p| p.as_str());
    head.uri = path.parse::<Uri>()?;
    head.version = http::Version::HTTP_11;
    end_to_end(&mut head.headers);
    if let Some(host) = host {
        head.headers.insert(header::HOST, host.try_into()?);
    }
    let client = client.to_canonical().to_string().try_into()?;
    head.headers
        .insert(HeaderName::from_static("x-forwarded-for"), client);
    head.headers.insert(
        HeaderName::from_static("x-forwarded-proto"),
        HeaderValue::from_static("https"),
    );
    Ok(Request::from_parts(head, ()))
}

/// Remove the headers that must not travel past this hop.
fn end_to_end(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    for name in HOP_BY_HOP.iter().chain(&named) {
        headers.remove(name);
    }
}

fn to_bytes(mut data: impl Buf) -> Bytes {
    data.copy_to_bytes(data.remaining())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_become_http1() {
        let request = Request::get("https://example.org/a?b")
            .header("connection", "x-private, close")
            .header("x-private", "1")
            .header("proxy-authorization", "secret")
            .header("x-forwarded-for", "spoofed")
            .header("accept", "*/*")
            .body(())
            .unwrap();
        let client = "::ffff:192.0.2.1".parse().unwrap();
        let request = to_http1(client, request).unwrap();
        assert_eq!(request.uri(), "/a?b");
        assert_eq!(request.version(), http::Version::HTTP_11);
        let mut names: Vec<_> = request.headers().keys().map(|k| k.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["accept", "host", "x-forwarded-for", "x-forwarded-proto"]
        );
        assert_eq!(request.headers()["host"], "example.org");
        assert_eq!(request.headers()["x-forwarded-for"], "192.0.2.1");
    }
}
