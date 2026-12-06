//! lcdd: HTTP daemon for the Turing Smart Screen / UsbMonitor 3.5" (rev. A) USB LCD,
//! and the MCP bridge `lcdd-mcp`. Both binaries are built from this library.

pub mod base64;
#[cfg(feature = "hw-tests")]
pub mod bench;
pub mod cli;
pub mod client;
pub mod constants;
pub mod diff;
pub mod fb;
pub mod http;
pub mod mcp;
#[cfg(feature = "hw-tests")]
pub mod probe;
pub mod proto;
pub mod serial;
pub mod service;
pub mod signal;
pub mod worker;

/// Version for `--version`: the crate version and the short git commit hash of the build,
/// e.g. `2.0.0 (b293799)`; only the crate version when the hash is unknown (build.rs).
pub fn version() -> String {
    match env!("LCDD_GIT_HASH") {
        "" => env!("CARGO_PKG_VERSION").to_owned(),
        hash => format!("{} ({hash})", env!("CARGO_PKG_VERSION")),
    }
}
