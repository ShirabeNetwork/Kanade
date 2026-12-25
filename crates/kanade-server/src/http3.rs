//! HTTP/3 on the streams of a QUIC connection.
//!
//! What the bytes mean is [`envoy`](crate::envoy)'s business.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use bytes::Bytes;
use http::StatusCode;
use http::header::{self, HeaderMap, HeaderValue};
use kanade_proto::datagram::take_varint;
use quinn::{Connection, VarInt};
use tokio::time::sleep;

use crate::envoy::frames::{self, ControlFrames, Part, RequestFrames};
use crate::envoy::qpack::{self, Instructions, Side};
use crate::envoy::request::{Refusal, Request};
use crate::envoy::{Fault, code, date};

/// As much as is read at once.
const READ_SIZE: usize = 64 * 1024;
/// `quinn` sends frames about streams before the data of streams, and what
/// is waiting when a stream is reset it does not send at all. After this
/// time, everything has left that could.
const FLUSH_TIME: Duration = Duration::from_millis(2);

fn varint(code: u64) -> VarInt {
    VarInt::from_u64(code).unwrap_or(VarInt::MAX)
}

/// End the connection.
fn close(quic: &Connection, fault: Fault) -> anyhow::Error {
    quic.close(varint(fault.code), fault.reason.as_bytes());
    fault.into()
}

/// The body does not have the length that the client has announced.
#[derive(Debug)]
pub struct WrongLength;

impl fmt::Display for WrongLength {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the body is not as long as announced")
    }
}

impl std::error::Error for WrongLength {}

/// The server's half of a request stream.
#[derive(Debug)]
pub struct SendStream(quinn::SendStream);

impl SendStream {
    pub fn new(stream: quinn::SendStream) -> Self {
        Self(stream)
    }

    /// The number of the request.
    pub fn index(&self) -> u64 {
        self.0.id().index()
    }

    /// Send the start of a response.
    pub async fn send_head(&mut self, status: StatusCode, headers: &HeaderMap) -> Result<()> {
        let frame = frames::headers(&qpack::encode(status, headers));
        self.0.write_chunk(frame.into()).await?;
        Ok(())
    }

    /// Send all of a response that has no body.
    pub async fn answer(&mut self, status: StatusCode) -> Result<()> {
        self.send_head(status, &dated(HeaderMap::new())).await?;
        self.finish()
    }

    pub async fn send_data(&mut self, data: Bytes) -> Result<()> {
        if !data.is_empty() {
            let header = frames::data_header(data.len());
            self.0.write_all_chunks(&mut [header.into(), data]).await?;
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Result<()> {
        Ok(self.0.finish()?)
    }

    /// Give what has been sent time to leave.
    pub async fn flush(&self) {
        sleep(FLUSH_TIME).await;
    }

    /// The client's code when it no longer wants what is sent here.
    pub fn stopped(&self) -> impl Future<Output = Option<u64>> + use<> {
        let stopped = self.0.stopped();
        async { stopped.await.ok().flatten().map(VarInt::into_inner) }
    }

    /// Break off. Without this, dropping the stream is a normal end.
    pub fn reset(&mut self, code: u64) {
        // It may have ended already.
        let _ = self.0.reset(varint(code));
    }
}

/// `headers` with the time, unless they have it.
pub fn dated(mut headers: HeaderMap) -> HeaderMap {
    if let Ok(now) = HeaderValue::try_from(date(SystemTime::now())) {
        headers.entry(header::DATE).or_insert(now);
    }
    headers
}

/// The client's half of a request stream.
#[derive(Debug)]
pub struct RecvStream {
    /// There until this is dropped or stopped.
    stream: Option<quinn::RecvStream>,
    /// Its number.
    id: u64,
    quic: Connection,
    frames: RequestFrames,
    /// What has been received but not looked at.
    unread: Bytes,
    /// The next part, if it had to be known early.
    peeked: Option<Option<Bytes>>,
    /// What is missing of a body whose length the client has announced.
    missing: Option<u64>,
    /// The client has ended the stream.
    done: bool,
}

impl Drop for RecvStream {
    /// Tell the client, unless it is done, that nobody reads the rest. The
    /// answer goes first.
    fn drop(&mut self) {
        if let Some(mut stream) = self.stream.take()
            && !self.done
        {
            tokio::spawn(async move {
                sleep(FLUSH_TIME).await;
                let _ = stream.stop(varint(code::NO_ERROR));
            });
        }
    }
}

impl RecvStream {
    pub fn new(stream: quinn::RecvStream, quic: Connection) -> Self {
        Self {
            id: stream.id().into(),
            stream: Some(stream),
            quic,
            frames: RequestFrames::default(),
            unread: Bytes::new(),
            peeked: None,
            missing: None,
            done: false,
        }
    }

    /// The request at the start of the stream. If it is not valid, it is
    /// refused on `send`.
    pub async fn request(&mut self, send: &mut SendStream) -> Result<Option<Request>> {
        let request = match self.part().await? {
            Some(Part::Fields(block)) => Request::new(&self.decode(&block)?),
            // There is no body before that.
            _ => Err(Refusal::TooLarge),
        };
        match request {
            Ok(request) => {
                self.missing = request.content_length;
                return Ok(Some(request));
            }
            Err(Refusal::Close(fault)) => return Err(close(&self.quic, fault)),
            Err(Refusal::Reset(code)) => self.refuse(send, code).await,
            Err(Refusal::TooLarge) => {
                self.refuse(send, code::EXCESSIVE_LOAD).await;
                if self.done {
                    send.flush().await;
                    return Err(close(&self.quic, Fault::no_headers()));
                }
            }
            Err(Refusal::Answer(status)) => send.answer(status).await?,
        }
        Ok(None)
    }

    /// Break off both directions, unless the client's has ended.
    async fn refuse(&mut self, send: &mut SendStream, code: u64) {
        if let Some(stream) = &mut self.stream
            && self.unread.is_empty()
        {
            self.done = tokio::select! {
                biased;
                chunk = stream.read_chunk(1, true) => matches!(chunk, Ok(None)),
                () = std::future::ready(()) => false,
            };
        }
        if !self.done {
            self.stop(code);
            send.flush().await;
        }
        send.reset(code);
    }

    fn decode(&self, block: &[u8]) -> Result<Vec<h3::qpack::HeaderField>> {
        qpack::decode(block).map_err(|text| close(&self.quic, Fault::undecodable(self.id, text)))
    }

    /// The next piece of the body. Can be cancelled.
    pub async fn recv_data(&mut self) -> Result<Option<Bytes>> {
        let data = match self.peeked.take() {
            Some(data) => data,
            None => self.data().await?,
        };
        let len = data.as_ref().map_or(0, Bytes::len) as u64;
        if let Some(missing) = &mut self.missing {
            *missing = missing.checked_sub(len).ok_or(WrongLength)?;
            if data.is_none() && *missing > 0 {
                return Err(WrongLength.into());
            }
        }
        Ok(data)
    }

    /// Whether it is known by now that nothing follows.
    pub async fn has_ended(&mut self) -> Result<bool> {
        if self.peeked.is_none() {
            self.peeked = tokio::select! {
                biased;
                data = self.data() => Some(data?),
                () = std::future::ready(()) => None,
            };
        }
        let missing = self.missing;
        match &self.peeked {
            Some(None) if missing.is_some_and(|n| n > 0) => Err(WrongLength.into()),
            Some(Some(data)) if missing.is_some_and(|n| n < data.len() as u64) => {
                Err(WrongLength.into())
            }
            peeked => Ok(matches!(peeked, Some(None))),
        }
    }

    /// Read to the end, for nobody.
    pub async fn drain(&mut self) -> Result<()> {
        let stream = self.stream.as_mut().context("no stream")?;
        while stream.read_chunk(READ_SIZE, true).await?.is_some() {}
        self.done = true;
        Ok(())
    }

    /// Tell the client that nobody reads what it sends.
    pub fn stop(&mut self, code: u64) {
        if let Some(mut stream) = self.stream.take() {
            let _ = stream.stop(varint(code));
        }
    }

    async fn data(&mut self) -> Result<Option<Bytes>> {
        loop {
            match self.part().await? {
                Some(Part::Data(data)) => return Ok(Some(data)),
                // Nobody asks for the trailers.
                Some(Part::Fields(block)) => {
                    let trailers = self.decode(&block)?;
                    if trailers.iter().any(|f| f.name.starts_with(b":")) {
                        return Err(close(&self.quic, Fault::malformed_trailers()));
                    }
                }
                Some(Part::TooLarge) => anyhow::bail!("the trailers are too large"),
                None => return Ok(None),
            }
        }
    }

    async fn part(&mut self) -> Result<Option<Part>> {
        loop {
            let part = self.frames.read(&mut self.unread);
            if let Some(part) = part.map_err(|fault| close(&self.quic, fault))? {
                return Ok(Some(part));
            }
            let stream = self.stream.as_mut().context("no stream")?;
            if let Some(chunk) = stream.read_chunk(READ_SIZE, true).await? {
                self.unread = chunk.bytes;
                continue;
            }
            self.done = true;
            let complete = self.frames.end();
            if complete.map_err(|fault| close(&self.quic, fault))? {
                return Ok(None);
            }
            return Err(self.quic.closed().await.into());
        }
    }
}

/// Open the server's control stream and watch the client's streams that are
/// no requests, until the connection ends.
pub async fn control(quic: &Connection) -> Result<()> {
    let mut control = quic.open_uni().await?;
    control.write_all(&frames::control_stream()).await?;
    let seen = Arc::new(AtomicU8::new(0));
    loop {
        let mut stream = quic.accept_uni().await?;
        let (quic, seen) = (quic.clone(), Arc::clone(&seen));
        tokio::spawn(async move {
            if let Err(fault) = read_unidirectional(&mut stream, &seen).await {
                tracing::debug!("connection from {}: {fault}", quic.remote_address());
                // While the stream is there: dropping it would tell the
                // client something else first.
                close(&quic, fault);
            }
        });
    }
}

/// Types of unidirectional streams (RFC 9114, section 6.2).
const CONTROL: u64 = 0;
const PUSH: u64 = 1;
const ENCODER: u64 = 2;
const DECODER: u64 = 3;

/// Read a stream to its end. `seen` has a bit for each type that the client
/// has opened.
async fn read_unidirectional(stream: &mut quinn::RecvStream, seen: &AtomicU8) -> Result<(), Fault> {
    let mut start = Vec::new();
    let kind = loop {
        let mut byte = [0];
        match stream.read(&mut byte).await {
            Ok(Some(_)) => start.push(byte[0]),
            // Nobody has to say what a stream was for.
            _ => return Ok(()),
        }
        if let Some((kind, _)) = take_varint(&start) {
            break kind;
        }
    };
    let name = match kind {
        CONTROL => "Control",
        PUSH => return Err(Fault::push_stream()),
        ENCODER => "QPACK encoder",
        DECODER => "QPACK decoder",
        _ => {
            let _ = stream.stop(varint(code::STREAM_CREATION_ERROR));
            return Ok(());
        }
    };
    let bit = 1 << kind;
    if seen.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
        return Err(Fault::second_stream(name));
    }
    let mut control = ControlFrames::default();
    let mut instructions = Instructions::new(match kind {
        ENCODER => Side::Encoder,
        _ => Side::Decoder,
    });
    loop {
        match stream.read_chunk(READ_SIZE, true).await {
            Ok(Some(chunk)) if kind == CONTROL => control.read(&chunk.bytes)?,
            Ok(Some(chunk)) => instructions.read(&chunk.bytes)?,
            Err(quinn::ReadError::Reset(_)) => return Err(Fault::critical_reset(kind == CONTROL)),
            // RFC 9114 says that the end is an error too. Envoy does not.
            Ok(None) | Err(_) => return Ok(()),
        }
    }
}
