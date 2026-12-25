//! A minimal kanade server.
//!
//! It accepts HTTP/3, forwards authenticated CONNECT requests to TCP and UDP
//! targets and answers everything else like the website it is put in front of. It
//! does not obtain certificates, serve files or listen on TCP.
//!
//! - [`config`]: the TOML file;
//! - [`link`]: `kanade://` links for its users;
//! - [`Server`]: the running server.

pub mod config;
mod fallback;
#[cfg(target_os = "linux")]
mod front;
pub mod link;
#[cfg(target_os = "linux")]
mod plain;
mod reach;
mod serve;
mod tap;
mod tunnel;
mod udp;

pub use serve::Server;
