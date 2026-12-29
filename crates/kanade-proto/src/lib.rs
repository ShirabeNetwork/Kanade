//! The protocol core of kanade, sans-IO.
//!
//! kanade is an HTTP/3 CONNECT proxy. This crate holds everything about it
//! that is protocol rather than plumbing:
//!
//! - [`recovery`]: random linear coding over QUIC datagrams, which rebuilds
//!   lost packets from a second connection;
//! - [`pairing`]: how a client ties that second connection to the first;
//! - [`padding`]: the NaiveProxy tunnel padding and its negotiation;
//! - [`datagram`]: UDP in HTTP datagrams;
//! - [`bound`]: UDP flows for all targets at once;
//! - [`lan`]: reaching a private network through one of its devices;
//! - [`basic`]: HTTP Basic credentials;
//! - [`target`]: `host:port` authorities;
//! - [`uri`]: `kanade://` links;
//! - [`socks5`]: the server half of a SOCKS5 handshake;
//! - [`aged`]: the bounded map behind all of the above.
//!
//! Nothing here opens a socket, reads a clock or draws a random number. Every
//! function takes the current time and its entropy as arguments, so the whole
//! protocol runs in unit tests without a network, and the client and the
//! server cannot disagree about it.
#![forbid(unsafe_code)]

pub mod aged;
pub mod basic;
pub mod bound;
pub mod datagram;
mod gf256;
pub mod lan;
pub mod padding;
pub mod pairing;
pub mod recovery;
pub mod socks5;
pub mod target;
pub mod uri;
pub mod version;
