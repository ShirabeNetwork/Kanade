//! Everything that is not an authenticated tunnel: a plain reverse proxy.

use std::convert::Infallible;
use std::future::pending;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Channel, Either, Empty};
use hyper::body::{Frame, Incoming};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::envoy::request::Request;
use crate::http3::{RecvStream, SendStream, dated};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Let `upstream` answer `request`.
pub async fn forward(
    upstream: SocketAddr,
    client: IpAddr,
    request: Request,
    send: &mut SendStream,
    recv: &mut RecvStream,
) -> Result<()> {
    // Aborted when this function returns.
    let mut tasks = JoinSet::new();
    // HTTP/1.1 announces a body in the headers.
    let has_body = !recv.has_ended().await?;
    let is_head = request.method == Method::HEAD;
    let request = to_http1(client, request, has_body)?;
    let (mut sender, body) = Channel::<Bytes>::new(1);
    let body = if has_body {
        Either::Right(body)
    } else {
        Either::Left(Empty::new())
    };
    let upload = async move {
        while let Some(data) = recv.recv_data().await? {
            if sender.send_data(data).await.is_err() {
                break;
            }
        }
        drop(sender);
        // The answer decides when this is over.
        pending().await
    };
    let answer = async {
        match exchange(upstream, request.map(|()| body), &mut tasks).await {
            Ok(response) => pass_on(response, send).await,
            Err(e) => {
                tracing::warn!("fallback {upstream}: {e:#}");
                unavailable(&e, is_head, send).await
            }
        }
    };
    tokio::select! {
        // A body of the wrong length matters more than any answer.
        biased;
        r = upload => r,
        r = answer => r,
    }
}

type Body = Either<Empty<Bytes>, Channel<Bytes, Infallible>>;

async fn exchange(
    upstream: SocketAddr,
    request: http::Request<Body>,
    tasks: &mut JoinSet<()>,
) -> Result<Response<Incoming>> {
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(upstream)).await??;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await?;
    tasks.spawn(async {
        // The exchange reports the same error.
        let _ = connection.await;
    });
    Ok(sender.send_request(request).await?)
}

async fn pass_on(mut response: Response<Incoming>, send: &mut SendStream) -> Result<()> {
    let mut headers = std::mem::take(response.headers_mut());
    end_to_end(&mut headers);
    send.send_head(response.status(), &dated(headers)).await?;
    while let Some(frame) = response.body_mut().frame().await {
        match frame.map(Frame::into_data) {
            Ok(Ok(data)) => send.send_data(data).await?,
            // Trailers.
            Ok(Err(_)) => {}
            Err(e) => {
                send.flush().await;
                return Err(e.into());
            }
        }
    }
    send.finish()
}

/// Say that the site cannot be reached, in Envoy's words.
async fn unavailable(error: &anyhow::Error, is_head: bool, send: &mut SendStream) -> Result<()> {
    let (status, reason) = match error.downcast_ref::<hyper::Error>() {
        Some(e) if e.is_parse() => (StatusCode::BAD_GATEWAY, "protocol error"),
        Some(_) => (StatusCode::SERVICE_UNAVAILABLE, "connection termination"),
        None if error.is::<tokio::time::error::Elapsed>() => {
            (StatusCode::SERVICE_UNAVAILABLE, "connection timeout")
        }
        None => (StatusCode::SERVICE_UNAVAILABLE, "remote connection failure"),
    };
    let text = format!(
        "upstream connect error or disconnect/reset before headers. reset reason: {reason}"
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_LENGTH, text.len().into());
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    send.send_head(status, &dated(headers)).await?;
    if !is_head {
        send.send_data(text.into()).await?;
    }
    send.finish()
}

fn to_http1(client: IpAddr, request: Request, has_body: bool) -> Result<http::Request<()>> {
    let mut headers = request.headers;
    end_to_end(&mut headers);
    headers.insert(header::HOST, request.host.try_into()?);
    if has_body && request.content_length.is_none() {
        let chunked = HeaderValue::from_static("chunked");
        headers.insert(header::TRANSFER_ENCODING, chunked);
    }
    let client = client.to_canonical().to_string().try_into()?;
    headers.insert(HeaderName::from_static("x-forwarded-for"), client);
    headers.insert(
        HeaderName::from_static("x-forwarded-proto"),
        HeaderValue::from_static("https"),
    );
    let mut http1 = http::Request::new(());
    *http1.method_mut() = request.method;
    *http1.uri_mut() = uri(&request.path)?;
    *http1.headers_mut() = headers;
    Ok(http1)
}

/// `path` with what [`Uri`] does not allow in escaped form.
fn uri(path: &str) -> Result<Uri> {
    let mut escaped = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            '"' | '<' | '>' | '`' => escaped.push_str(&format!("%{:02X}", u32::from(c))),
            _ => escaped.push(c),
        }
    }
    Ok(escaped.parse()?)
}

/// Remove the headers that must not travel past this hop. The others keep
/// their order, which `HeaderMap::remove` would change.
fn end_to_end(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    let mut kept = HeaderMap::with_capacity(headers.len());
    for (name, value) in &*headers {
        if !HOP_BY_HOP.contains(name) && !named.contains(name) {
            kept.append(name, value.clone());
        }
    }
    *headers = kept;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_become_http1() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("te", "trailers"),
            ("proxy-authorization", "secret"),
            ("x-forwarded-for", "spoofed"),
            ("accept", "*/*"),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        let request = Request {
            method: Method::GET,
            protocol: None,
            authority: "example.org".into(),
            host: "example.org".into(),
            path: "/a?b=<\"{^}\">".into(),
            headers,
            content_length: None,
        };
        let client = "::ffff:192.0.2.1".parse().unwrap();
        let request = to_http1(client, request, true).unwrap();
        assert_eq!(request.uri(), "/a?b=%3C%22{^}%22%3E");
        let mut names: Vec<_> = request.headers().keys().map(|k| k.as_str()).collect();
        names.sort_unstable();
        let expected = [
            "accept",
            "host",
            "transfer-encoding",
            "x-forwarded-for",
            "x-forwarded-proto",
        ];
        assert_eq!(names, expected);
        assert_eq!(request.headers()["host"], "example.org");
        assert_eq!(request.headers()["x-forwarded-for"], "192.0.2.1");
    }

    #[test]
    fn headers_keep_their_order() {
        let mut headers = HeaderMap::new();
        for name in ["connection", "a", "x-hop", "b", "keep-alive", "c", "d"] {
            headers.insert(name, HeaderValue::from_static("x-hop"));
        }
        end_to_end(&mut headers);
        let names: Vec<_> = headers.keys().map(|k| k.as_str()).collect();
        assert_eq!(names, ["a", "b", "c", "d"]);
    }
}
