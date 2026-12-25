//! A minimal kanade server.
//!
//! It accepts HTTP/3, forwards authenticated CONNECT requests to TCP and UDP
//! targets and answers everything else like the website it is put in front of. It
//! does not obtain certificates or serve files.
//!
//! An Envoy can stand in front of it, on Linux. Then it gets only the users'
//! requests: tunnels over HTTP/2 on TCP, UDP over HTTP/3.
//!
//! - [`config`]: the TOML file;
//! - [`link`]: `kanade://` links for its users;
//! - [`Server`]: the running server.

mod admission;
pub mod config;
mod envoy;
mod fallback;
#[cfg(target_os = "linux")]
mod front;
mod http3;
mod known;
pub mod link;
#[cfg(target_os = "linux")]
mod plain;
mod reach;
mod render;
mod serve;
mod tap;
mod tunnel;
mod udp;

pub use serve::Server;
