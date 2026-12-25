//! Shared parts of the network test extensions (apitest, websocket, sockets): TLS
//! client setup (system verification, or none for testing against self-signed
//! servers), byte formats (escapes, hex), a message log view and the page around it.

pub mod bytes;
pub mod log;
pub mod page;
pub mod testing;
pub mod tls;

pub use log::{Dir, Log};

/// Local wall-clock time for log lines: "14:03:07.123".
pub fn now() -> String {
    chrono::Local::now().format("%H:%M:%S%.3f").to_string()
}
