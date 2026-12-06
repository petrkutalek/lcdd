//! SIGTERM and SIGINT as a future (tokio::signal, no unsafe code).

use std::io;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

/// Completes with the name of the first SIGTERM or SIGINT received. Must run inside the
/// tokio runtime. From the first poll on, these signals no longer end the process
/// directly; the caller decides how to stop.
pub async fn stop_requested() -> io::Result<&'static str> {
    let (tx, mut rx) = mpsc::channel(2);
    for (kind, name) in [(SignalKind::terminate(), "SIGTERM"), (SignalKind::interrupt(), "SIGINT")] {
        let mut stream = signal(kind)?;
        let tx = tx.clone();
        tokio::spawn(async move {
            if stream.recv().await.is_some() {
                let _ = tx.send(name).await;
            }
        });
    }
    drop(tx);
    rx.recv().await.ok_or_else(|| io::Error::other("signal handling ended"))
}
