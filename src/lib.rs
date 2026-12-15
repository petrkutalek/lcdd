//! lcdd: HTTP daemon for the Turing Smart Screen / UsbMonitor 3.5" (rev. A) USB LCD.
//! Library shared by the `lcdd` binary and the MCP bridge `lcdd-mcp`; the bridge's own
//! modules live in `src/bin/lcdd-mcp/`.

#[cfg(feature = "hw-tests")]
pub mod bench;
pub mod cli;
pub mod constants;
pub mod diff;
pub mod fb;
pub mod http;
pub mod notify;
#[cfg(feature = "hw-tests")]
pub mod probe;
pub mod proto;
pub mod serial;
pub mod service;
pub mod signal;
pub mod stallfile;
#[cfg(test)]
mod testutil;
pub mod usbreset;
pub mod watchdog;
pub mod worker;

/// Version for `--version`: the crate version and the short git commit hash of the build,
/// e.g. `2.1.0 (b293799)`; only the crate version when the hash is unknown (build.rs).
pub fn version() -> String {
    match env!("LCDD_GIT_HASH") {
        "" => env!("CARGO_PKG_VERSION").to_owned(),
        hash => format!("{} ({hash})", env!("CARGO_PKG_VERSION")),
    }
}
