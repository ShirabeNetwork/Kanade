//! HTTP/3 on the streams of a QUIC connection.
//!
//! What the bytes mean is [`envoy`](crate::envoy)'s business.

use std::fmt;
use std::time::SystemTime;

use anyhow::{Context, Result};
use bytes::Bytes;
use http::StatusCode;
use http::header::{self, HeaderMap, HeaderValue};
use quinn::{Connection, VarInt};
use tokio::task::JoinSet;

use crate::envoy::frames::{self, ControlFrames, Part, RequestFrames};
use crate::envoy::qpack::{self, Instructions, Side};
use crate::envoy::request::{Refusal, Request};
use crate::envoy::{Fault, code, date};

/// As much as is read at once.
const READ_SIZE: usize = 64 * 1024;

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
    stream: quinn::RecvStream,
    quic: Connection,
    frames: RequestFrames,
    /// What has been received but not looked at.
    unread: Bytes,
    /// The next part, if it had to be known early.
    peeked: Option<Option<Bytes>>,
    /// What is missing of a body whose length the client has announced.
    missing: Option<u64>,
}

impl Drop for RecvStream {
    fn drop(&mut self) {
        // Has no effect if the client is done.
        self.stop(code::NO_ERROR);
    }
}

impl RecvStream {
    pub fn new(stream: quinn::RecvStream, quic: Connection) -> Self {
        Self {
            stream,
            quic,
            frames: RequestFrames::default(),
            unread: Bytes::new(),
            peeked: None,
            missing: None,
        }
    }

    /// The request at the start of the stream. If it is not valid, it is
    /// refused on `send`.
    pub async fn request(&mut self, send: &mut SendStream) -> Result<Option<Request>> {
        let request = match self.part().await? {
            Some(Part::Fields(block)) => Request::new(&self.decode(&block)?),
            // There is no body before that.
            _ => Err(Refusal::Reset(code::EXCESSIVE_LOAD)),
        };
        match request {
            Ok(request) => {
                self.missing = request.content_length;
                return Ok(Some(request));
            }
            Err(Refusal::Close(fault)) => return Err(close(&self.quic, fault)),
            Err(Refusal::Reset(code)) => {
                send.reset(code);
                self.stop(code);
            }
            Err(Refusal::Answer(status)) => send.answer(status).await?,
        }
        Ok(None)
    }

    fn decode(&self, block: &[u8]) -> Result<Vec<h3::qpack::HeaderField>> {
        qpack::decode(block).map_err(|text| {
            let id = u64::from(self.stream.id());
            close(&self.quic, Fault::undecodable(id, text))
        })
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
        let ended = matches!(self.peeked, Some(None));
        if ended && self.missing.is_some_and(|n| n > 0) {
            return Err(WrongLength.into());
        }
        Ok(ended)
    }

    /// Tell the client that nobody reads what it sends.
    pub fn stop(&mut self, code: u64) {
        let _ = self.stream.stop(varint(code));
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
            if let Some(chunk) = self.stream.read_chunk(READ_SIZE, true).await? {
                self.unread = chunk.bytes;
                continue;
            }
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
pub async fn control(quic: Connection) -> Result<()> {
    let mut control = quic.open_uni().await?;
    control.write_all(&frames::control_stream()).await?;
    let mut streams = JoinSet::new();
    let mut seen = [false; 3];
    let fault = loop {
        tokio::select! {
            stream = quic.accept_uni() => {
                streams.spawn(start(stream?));
            }
            Some(done) = streams.join_next() => {
                // Every stream that is of use is read until it ends.
                let fault = match done.context("a stream's task")? {
                    Ok(Some((kind, stream))) => match begin(kind, &mut seen) {
                        Ok(()) => {
                            streams.spawn(read(kind, stream));
                            continue;
                        }
                        Err(fault) => fault,
                    },
                    Ok(None) => continue,
                    Err(fault) => fault,
                };
                break fault;
            }
        }
    };
    Err(close(&quic, fault))
}

/// Types of unidirectional streams. The one in between is for pushes.
const CONTROL: u64 = 0;
const ENCODER: u64 = 2;
const DECODER: u64 = 3;

type Unidirectional = (u64, quinn::RecvStream);

/// The type of a stream, if it is of use.
async fn start(mut stream: quinn::RecvStream) -> Result<Option<Unidirectional>, Fault> {
    let mut kind = Vec::new();
    let mut byte = [0];
    let kind = loop {
        match stream.read(&mut byte).await {
            Ok(Some(_)) => kind.push(byte[0]),
            // Nobody has to say what a stream was for.
            _ => return Ok(None),
        }
        if let Some((kind, _)) = kanade_proto::datagram::take_varint(&kind) {
            break kind;
        }
    };
    if kind <= DECODER {
        return Ok(Some((kind, stream)));
    }
    let _ = stream.stop(varint(code::STREAM_CREATION_ERROR));
    Ok(None)
}

fn begin(kind: u64, seen: &mut [bool; 3]) -> Result<(), Fault> {
    let (seen, name) = match kind {
        CONTROL => (&mut seen[0], "Control"),
        ENCODER => (&mut seen[1], "QPACK encoder"),
        DECODER => (&mut seen[2], "QPACK decoder"),
        _ => return Err(Fault::push_stream()),
    };
    if std::mem::replace(seen, true) {
        return Err(Fault::second_stream(name));
    }
    Ok(())
}

async fn read(kind: u64, mut stream: quinn::RecvStream) -> Result<Option<Unidirectional>, Fault> {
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
            // RFC 9114 says that this is an error too, but Envoy does not.
            Ok(None) | Err(_) => return Ok(None),
        }
    }
}
