//! A Linux backend for the HTTP/3 Envoy front.
//!
//! Authenticated TCP tunnels and recovery requests arrive over a private
//! HTTP/2 socket. Loopback HTTP/3 carries CONNECT-UDP. Envoy serves the site.
//!
//! - [`config`]: the TOML file;
//! - [`link`]: `kanade://` links for its users;
//! - [`Server`]: the running server.

mod admission;
pub mod config;
mod envoy;
#[cfg(target_os = "linux")]
mod front;
mod gateways;
mod http3;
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

#[cfg(test)]
mod tests;
