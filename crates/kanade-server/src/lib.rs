//! A minimal kanade server.
//!
//! It accepts HTTP/3, forwards authenticated CONNECT requests to TCP targets
//! and answers everything else like the website it is put in front of. It
//! does not obtain certificates, serve files or listen on TCP.
//!
//! - [`config`]: the TOML file;
//! - [`Server`]: the running server.

pub mod config;
mod fallback;
mod serve;
mod tap;
mod tunnel;

pub use serve::Server;
