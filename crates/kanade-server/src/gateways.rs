//! Joins visitors to gateways, see [`kanade_proto::lan`].
//!
//! Only within one user: the gateways of others look like none. This is not
//! what protects the gateway's network. That is up to the two ends, which
//! know each other's keys.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Result;
use http::{HeaderMap, StatusCode};
use kanade_link::random;
use kanade_proto::lan::{self, Notice};
use kanade_proto::pairing::Token;
use tokio::io::DuplexStream;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{sleep, timeout};

use crate::tunnel::{Sink, Source};

/// How often a gateway hears that the server is still there.
const ALIVE: Duration = Duration::from_secs(25);
/// How long a gateway may take to answer a call.
const RING: Duration = Duration::from_secs(10);
/// Calls that a gateway has not read yet.
const MAX_WAITING: usize = 64;
/// Calls without an answer, for all gateways together.
const MAX_CALLS: usize = 1024;
/// Data between the two streams of a call, each way.
const BUFFER: usize = 256 * 1024;
/// Packets between the two flows of a call, each way.
const MAX_PACKETS: usize = 512;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The user and the name.
type Key = (usize, String);

#[derive(Debug, Default)]
pub struct Gateways {
    listening: Mutex<Listeners>,
    calls: Mutex<HashMap<Token, Call>>,
}

#[derive(Debug, Default)]
struct Listeners {
    next: u64,
    open: HashMap<Key, (u64, mpsc::Sender<Token>)>,
}

/// One that no gateway has answered yet.
#[derive(Debug)]
struct Call {
    user: usize,
    end: End,
}

/// What the gateway gets.
#[derive(Debug)]
enum End {
    Stream(DuplexStream, oneshot::Sender<()>),
    Packets(Peer),
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn key(user: usize, headers: &HeaderMap) -> Option<Key> {
    let name = header(headers, lan::GATEWAY_HEADER)?;
    lan::is_name(name).then(|| (user, name.to_owned()))
}

impl Gateways {
    /// Let the gateway that the headers name have its calls. It takes the
    /// place of an earlier one: that is usually the same device, whose old
    /// connection has not timed out yet.
    pub fn listen(&self, user: usize, headers: &HeaderMap) -> Option<Listening<'_>> {
        let key = key(user, headers)?;
        let (sender, calls) = mpsc::channel(MAX_WAITING);
        let mut listening = lock(&self.listening);
        let number = listening.next;
        listening.next += 1;
        listening.open.insert(key.clone(), (number, sender));
        Some(Listening {
            gateways: self,
            key,
            number,
            calls,
        })
    }

    /// Remember a call until the guard is dropped.
    fn register(&self, user: usize, end: End) -> Option<Registered<'_>> {
        let mut calls = lock(&self.calls);
        if calls.len() >= MAX_CALLS {
            return None;
        }
        let token = Token::new(random());
        calls.insert(token, Call { user, end });
        Some(Registered {
            gateways: self,
            token,
        })
    }

    /// The server's end of the stream that a request to call or to answer
    /// gets joined to.
    pub async fn stream(
        &self,
        user: usize,
        authority: &str,
        headers: &HeaderMap,
    ) -> Result<DuplexStream, StatusCode> {
        if authority == lan::CALL_AUTHORITY {
            self.call(user, headers).await
        } else {
            let Some(End::Stream(stream, answered)) = self.answer(user, headers) else {
                return Err(StatusCode::BAD_GATEWAY);
            };
            // Fails if the visitor has just given up.
            let told = answered.send(());
            told.map(|()| stream).map_err(|()| StatusCode::BAD_GATEWAY)
        }
    }

    async fn call(&self, user: usize, headers: &HeaderMap) -> Result<DuplexStream, StatusCode> {
        let key = key(user, headers).ok_or(StatusCode::BAD_REQUEST)?;
        let gateway = {
            let listening = lock(&self.listening);
            let (_, gateway) = listening.open.get(&key).ok_or(StatusCode::BAD_GATEWAY)?;
            gateway.clone()
        };
        let (near, far) = tokio::io::duplex(BUFFER);
        let (sender, answered) = oneshot::channel();
        let call = self
            .register(user, End::Stream(far, sender))
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        gateway
            .try_send(call.token)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        match timeout(RING, answered).await {
            Ok(Ok(())) => Ok(near),
            _ => Err(StatusCode::GATEWAY_TIMEOUT),
        }
    }

    fn answer(&self, user: usize, headers: &HeaderMap) -> Option<End> {
        let token = header(headers, lan::CALL_HEADER).and_then(Token::parse)?;
        let mut calls = lock(&self.calls);
        // A wrong guess does not take the call from its owner.
        if calls.get(&token)?.user != user {
            return None;
        }
        Some(calls.remove(&token)?.end)
    }

    /// The visitor's end of a call for packets. It tells the gateway itself.
    pub fn call_packets(&self, user: usize, headers: &HeaderMap) -> Option<(Registered<'_>, Peer)> {
        let key = key(user, headers)?;
        if !lock(&self.listening).open.contains_key(&key) {
            return None;
        }
        let (near, far) = Peer::pair();
        Some((self.register(user, End::Packets(far))?, near))
    }

    /// The gateway's end of a call for packets.
    pub fn answer_packets(&self, user: usize, headers: &HeaderMap) -> Option<Peer> {
        match self.answer(user, headers)? {
            End::Packets(peer) => Some(peer),
            End::Stream(..) => None,
        }
    }
}

/// Forgets the call when dropped.
#[derive(Debug)]
pub struct Registered<'a> {
    gateways: &'a Gateways,
    pub token: Token,
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        lock(&self.gateways.calls).remove(&self.token);
    }
}

/// A gateway that waits for calls until this is dropped.
#[derive(Debug)]
pub struct Listening<'a> {
    gateways: &'a Gateways,
    key: Key,
    number: u64,
    calls: mpsc::Receiver<Token>,
}

impl Listening<'_> {
    /// Pass calls on until the gateway leaves or another takes its place.
    pub async fn run(mut self, send: &mut impl Sink, recv: &mut impl Source) -> Result<()> {
        let left = async { while let Ok(Some(_)) = recv.next().await {} };
        let notices = async {
            loop {
                let notice = tokio::select! {
                    call = self.calls.recv() => call.map_or(Notice::Replaced, Notice::Call),
                    () = sleep(ALIVE) => Notice::Alive,
                };
                send.data(notice.to_bytes().into()).await?;
                if notice == Notice::Replaced {
                    return send.end();
                }
            }
        };
        tokio::select! {
            r = notices => r,
            () = left => Ok(()),
        }
    }
}

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        let mut listening = lock(&self.gateways.listening);
        if listening
            .open
            .get(&self.key)
            .is_some_and(|(n, _)| *n == self.number)
        {
            listening.open.remove(&self.key);
        }
    }
}

/// One end of a pipe for packets, which takes the place of a socket.
#[derive(Debug)]
pub struct Peer {
    out: Arc<Queue>,
    into: Arc<Queue>,
}

#[derive(Debug, Default)]
struct Queue {
    /// `None` when one end is gone.
    packets: Mutex<Option<VecDeque<Vec<u8>>>>,
    changed: Notify,
}

impl Peer {
    pub fn pair() -> (Self, Self) {
        let queue = || {
            Arc::new(Queue {
                packets: Mutex::new(Some(VecDeque::new())),
                changed: Notify::new(),
            })
        };
        let (a, b) = (queue(), queue());
        let near = Self {
            out: Arc::clone(&a),
            into: Arc::clone(&b),
        };
        (near, Self { out: b, into: a })
    }

    /// Never waits. When there are too many, the oldest is lost.
    pub fn send(&self, packet: &[u8]) -> io::Result<()> {
        let mut packets = lock(&self.out.packets);
        let packets = packets.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        if packets.len() >= MAX_PACKETS {
            packets.pop_front();
        }
        packets.push_back(packet.to_vec());
        self.out.changed.notify_one();
        Ok(())
    }

    /// Wait for a packet, or fail when the other end is gone.
    pub async fn readable(&self) -> io::Result<()> {
        loop {
            match &*lock(&self.into.packets) {
                None => return Err(io::ErrorKind::BrokenPipe.into()),
                Some(packets) if !packets.is_empty() => return Ok(()),
                Some(_) => {}
            }
            // Remembers what has happened since the look above.
            self.into.changed.notified().await;
        }
    }

    pub fn try_recv(&self) -> io::Result<Vec<u8>> {
        let mut packets = lock(&self.into.packets);
        let packets = packets.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        Ok(packets.pop_front().ok_or(io::ErrorKind::WouldBlock)?)
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        for queue in [&self.out, &self.into] {
            *lock(&queue.packets) = None;
            queue.changed.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    fn headers(name: &'static str, value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(name, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[tokio::test]
    async fn calls_reach_only_the_users_own_gateway() {
        let gateways = Gateways::default();
        let home = headers(lan::GATEWAY_HEADER, "home");
        let call = |user| gateways.stream(user, lan::CALL_AUTHORITY, &home);
        assert_eq!(call(0).await.unwrap_err(), StatusCode::BAD_GATEWAY);
        let mut listening = gateways.listen(0, &home).unwrap();
        assert_eq!(call(1).await.unwrap_err(), StatusCode::BAD_GATEWAY);

        let answer = async {
            let token = listening.calls.recv().await.unwrap();
            let token = headers(lan::CALL_HEADER, &token.to_hex());
            let answer = |user| gateways.stream(user, lan::ANSWER_AUTHORITY, &token);
            assert!(answer(1).await.is_err(), "somebody else's call");
            let stream = answer(0).await;
            assert!(answer(0).await.is_err(), "answered twice");
            stream
        };
        let (called, answered) = tokio::join!(call(0), answer);
        assert!(called.is_ok() && answered.is_ok());
        assert!(lock(&gateways.calls).is_empty());
    }

    #[tokio::test]
    async fn the_latest_gateway_has_the_name() {
        let gateways = Gateways::default();
        let home = headers(lan::GATEWAY_HEADER, "home");
        let mut old = gateways.listen(0, &home).unwrap();
        let new = gateways.listen(0, &home).unwrap();
        assert_eq!(old.calls.recv().await, None);
        drop(old);
        assert_eq!(lock(&gateways.listening).open.len(), 1);
        drop(new);
        assert!(lock(&gateways.listening).open.is_empty());
        assert!(
            gateways
                .listen(0, &headers(lan::GATEWAY_HEADER, "a b"))
                .is_none()
        );
        assert!(gateways.listen(0, &HeaderMap::new()).is_none());
    }

    #[tokio::test]
    async fn packets_both_ways_until_one_end_is_gone() {
        let (a, b) = Peer::pair();
        a.send(b"1").unwrap();
        a.send(b"2").unwrap();
        b.readable().await.unwrap();
        assert_eq!(b.try_recv().unwrap(), b"1");
        b.readable().await.unwrap();
        assert_eq!(b.try_recv().unwrap(), b"2");
        assert_eq!(b.try_recv().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        for n in 0..=MAX_PACKETS {
            b.send(&n.to_be_bytes()).unwrap();
        }
        assert_eq!(a.try_recv().unwrap(), 1usize.to_be_bytes());
        let waiting = async { b.readable().await.unwrap_err().kind() };
        let gone = async { drop(a) };
        let (error, ()) = tokio::join!(waiting, gone);
        assert_eq!(error, io::ErrorKind::BrokenPipe);
        assert!(b.send(b"3").is_err());
    }
}
