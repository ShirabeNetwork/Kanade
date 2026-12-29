//! Joins visitors to gateways, see [`kanade_proto::lan`].
//!
//! Every gateway has an ID. The configuration says which user may be the
//! gateway of that ID and which users may call it. The two ends do not rely
//! on this: they also know each other's keys.

use std::collections::{HashMap, HashSet, VecDeque};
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

use crate::config::User;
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

#[derive(Debug, Default)]
pub struct Gateways {
    /// For each user.
    rights: Vec<Rights>,
    listening: Mutex<Listeners>,
    calls: Mutex<HashMap<Token, Call>>,
}

/// IDs of gateways.
#[derive(Debug)]
struct Rights {
    /// That the user's clients may be.
    be: HashSet<String>,
    /// That they may call.
    call: HashSet<String>,
}

#[derive(Debug, Default)]
struct Listeners {
    next: u64,
    /// By ID.
    open: HashMap<String, Listener>,
}

#[derive(Debug, Clone)]
struct Listener {
    number: u64,
    user: usize,
    calls: mpsc::Sender<Token>,
}

/// One that no gateway has answered yet.
#[derive(Debug)]
struct Call {
    /// The gateway's.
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

/// The ID in the headers, if it is one of `allowed`.
fn id<'a>(headers: &'a HeaderMap, allowed: &HashSet<String>) -> Result<&'a str, StatusCode> {
    let id = header(headers, lan::GATEWAY_HEADER).filter(|id| lan::is_id(id));
    let id = id.ok_or(StatusCode::BAD_REQUEST)?;
    // Whether there is such a gateway is not this user's business.
    allowed
        .contains(id)
        .then_some(id)
        .ok_or(StatusCode::FORBIDDEN)
}

impl Gateways {
    pub fn new(users: &[User]) -> Self {
        let rights = users.iter().map(|user| Rights {
            be: user.gateways.iter().cloned().collect(),
            call: user.networks.iter().cloned().collect(),
        });
        Self {
            rights: rights.collect(),
            ..Self::default()
        }
    }

    /// Let the gateway that the headers name have its calls. It takes the
    /// place of an earlier one: that is usually the same device, whose old
    /// connection has not timed out yet.
    pub fn listen(&self, user: usize, headers: &HeaderMap) -> Result<Listening<'_>, StatusCode> {
        let id = id(headers, &self.rights[user].be)?;
        let (sender, calls) = mpsc::channel(MAX_WAITING);
        let mut listening = lock(&self.listening);
        let number = listening.next;
        listening.next += 1;
        let listener = Listener {
            number,
            user,
            calls: sender,
        };
        listening.open.insert(id.to_owned(), listener);
        Ok(Listening {
            gateways: self,
            id: id.to_owned(),
            number,
            calls,
        })
    }

    /// The gateway that `user` wants to call.
    fn listener(&self, user: usize, headers: &HeaderMap) -> Result<Listener, StatusCode> {
        let id = id(headers, &self.rights[user].call)?;
        let listening = lock(&self.listening);
        let listener = listening.open.get(id).cloned();
        listener.ok_or(StatusCode::BAD_GATEWAY)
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
        let gateway = self.listener(user, headers)?;
        let (near, far) = tokio::io::duplex(BUFFER);
        let (sender, answered) = oneshot::channel();
        let call = self
            .register(gateway.user, End::Stream(far, sender))
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        gateway
            .calls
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
    pub fn call_packets(
        &self,
        user: usize,
        headers: &HeaderMap,
    ) -> Result<(Registered<'_>, Peer), StatusCode> {
        let gateway = self.listener(user, headers)?;
        let (near, far) = Peer::pair();
        let call = self.register(gateway.user, End::Packets(far));
        Ok((call.ok_or(StatusCode::SERVICE_UNAVAILABLE)?, near))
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
    id: String,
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
            .get(&self.id)
            .is_some_and(|l| l.number == self.number)
        {
            listening.open.remove(&self.id);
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

    /// The user 0 is the gateway, 1 may call it, and 2 may do neither.
    fn gateways() -> Gateways {
        let user = |gateways: &[&str], networks: &[&str]| User {
            gateways: gateways.iter().map(ToString::to_string).collect(),
            networks: networks.iter().map(ToString::to_string).collect(),
            ..User::default()
        };
        Gateways::new(&[user(&["home"], &[]), user(&[], &["home"]), user(&[], &[])])
    }

    #[tokio::test]
    async fn only_listed_users_get_through() {
        let gateways = gateways();
        let home = headers(lan::GATEWAY_HEADER, "home");
        let call = |user| gateways.stream(user, lan::CALL_AUTHORITY, &home);
        assert_eq!(call(1).await.unwrap_err(), StatusCode::BAD_GATEWAY);
        for user in [1, 2] {
            let error = gateways.listen(user, &home).unwrap_err();
            assert_eq!(error, StatusCode::FORBIDDEN);
        }
        let mut listening = gateways.listen(0, &home).unwrap();
        for user in [0, 2] {
            assert_eq!(call(user).await.unwrap_err(), StatusCode::FORBIDDEN);
            let error = gateways.call_packets(user, &home).unwrap_err();
            assert_eq!(error, StatusCode::FORBIDDEN);
        }
        // The answer is the same if there is no such gateway.
        let office = headers(lan::GATEWAY_HEADER, "office");
        let error = gateways.call_packets(1, &office).unwrap_err();
        assert_eq!(error, StatusCode::FORBIDDEN);

        let answer = async {
            let token = listening.calls.recv().await.unwrap();
            let token = headers(lan::CALL_HEADER, &token.to_hex());
            let answer = |user| gateways.stream(user, lan::ANSWER_AUTHORITY, &token);
            for user in [1, 2] {
                assert!(answer(user).await.is_err(), "not this one's to answer");
            }
            let stream = answer(0).await;
            assert!(answer(0).await.is_err(), "answered twice");
            stream
        };
        let (called, answered) = tokio::join!(call(1), answer);
        assert!(called.is_ok() && answered.is_ok());
        assert!(lock(&gateways.calls).is_empty());

        let (registered, _near) = gateways.call_packets(1, &home).unwrap();
        let token = headers(lan::CALL_HEADER, &registered.token.to_hex());
        assert!(gateways.answer_packets(1, &token).is_none());
        assert!(gateways.answer_packets(0, &token).is_some());
    }

    #[tokio::test]
    async fn the_latest_gateway_has_the_id() {
        let gateways = gateways();
        let home = headers(lan::GATEWAY_HEADER, "home");
        let mut old = gateways.listen(0, &home).unwrap();
        let new = gateways.listen(0, &home).unwrap();
        assert_eq!(old.calls.recv().await, None);
        drop(old);
        assert_eq!(lock(&gateways.listening).open.len(), 1);
        drop(new);
        assert!(lock(&gateways.listening).open.is_empty());
        for bad in [headers(lan::GATEWAY_HEADER, "a b"), HeaderMap::new()] {
            let error = gateways.listen(0, &bad).unwrap_err();
            assert_eq!(error, StatusCode::BAD_REQUEST);
        }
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
