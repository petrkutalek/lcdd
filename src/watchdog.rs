//! Health monitor: watches the progress of the serial worker, logs when it stalls and
//! reports to systemd (`STATUS=`, `WATCHDOG=1`), docs/DESIGN.md §4.8.
//!
//! The monitor runs as a task of the HTTP runtime, so its keep-alive messages also show
//! that the runtime runs. It reads the worker's progress without the state lock, but
//! takes the lock for the connection state: a deadlock there stops the keep-alives too.
//!
//! With a stall file it creates the file when the worker stalls and removes it when the
//! worker makes progress again (crate::stallfile).

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{self, MissedTickBehavior};

use crate::constants::MONITOR_TICK;
use crate::notify::{self, Notifier};
use crate::stallfile::StallFile;
use crate::worker::{Shared, WorkerStatus};

/// Shortest monitor tick, for very short watchdog intervals.
const MIN_TICK: Duration = Duration::from_millis(10);

/// Runs until the runtime shuts down. With `watchdog` (the interval of systemd's
/// watchdog) it sends `WATCHDOG=1` on every tick while the worker is not stalled, at
/// least four times per interval. Without a notifier it only logs.
pub async fn run(
    shared: Arc<Shared>,
    notifier: Option<Arc<Notifier>>,
    watchdog: Option<Duration>,
    stall_file: Option<Arc<StallFile>>,
) {
    let tick = watchdog.map_or(MONITOR_TICK, |w| (w / 4).clamp(MIN_TICK, MONITOR_TICK));
    let mut interval = time::interval(tick);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut tracker = Tracker::default();
    let mut send_failed = false;
    loop {
        interval.tick().await;
        let (connected, sub_revision) = {
            let st = shared.lock();
            (st.connected, st.sub_revision)
        };
        let update = tracker.update(shared.worker_status(), connected, sub_revision);
        if let Some(line) = &update.log {
            eprintln!("lcdd: {line}");
        }
        if let (Some(f), Some(stalled)) = (&stall_file, update.stall) {
            let (what, result) = if stalled { ("create", f.create()) } else { ("remove", f.remove()) };
            if let Err(e) = result {
                eprintln!("lcdd: cannot {what} the stall file {}: {e}", f.path().display());
            }
        }
        let Some(n) = &notifier else { continue };
        let mut messages = Vec::with_capacity(2);
        if let Some(status) = update.status {
            messages.push(format!("STATUS={status}"));
        }
        if watchdog.is_some() && update.alive {
            messages.push(notify::WATCHDOG.to_owned());
        }
        for msg in messages {
            match n.send(&msg) {
                Ok(()) => send_failed = false,
                Err(e) if !send_failed => {
                    eprintln!("lcdd: cannot notify systemd: {e}");
                    send_failed = true;
                }
                Err(_) => {}
            }
        }
    }
}

/// What one monitor tick reports.
#[derive(Debug, Default, PartialEq, Eq)]
struct Update {
    /// A line for the log, without the `lcdd: ` prefix.
    log: Option<String>,
    /// New text for `STATUS=`, if it changed.
    status: Option<String>,
    /// The worker makes progress: send the watchdog keep-alive.
    alive: bool,
    /// A stall began (`true`) or ended (`false`).
    stall: Option<bool>,
}

/// State of the monitor between ticks.
#[derive(Debug, Default)]
struct Tracker {
    /// A stall has been logged and has not ended.
    stalled: bool,
    /// The last `STATUS=` text.
    status: Option<String>,
}

impl Tracker {
    fn update(&mut self, worker: WorkerStatus, connected: bool, sub_revision: Option<&str>) -> Update {
        let stall = (self.stalled != worker.stalled).then_some(worker.stalled);
        let log = match (self.stalled, worker.stalled) {
            (false, true) => Some(format!(
                "serial worker stalled: no progress for {} s in phase {}; the device does not take data, \
                 only a re-enumeration ends this: re-plug it, or run 'lcdd usb-reset DEVICE' as root",
                worker.last_progress_ms / 1000,
                worker.phase.as_str()
            )),
            (true, false) => Some("serial worker resumed".to_owned()),
            _ => None,
        };
        self.stalled = worker.stalled;

        let status = if worker.stalled {
            format!("serial worker stalled in phase {}: the device does not take data", worker.phase.as_str())
        } else if connected {
            format!("connected ({})", sub_revision.unwrap_or("unknown device"))
        } else {
            "waiting for the device".to_owned()
        };
        let status = (self.status.as_deref() != Some(&status)).then(|| {
            self.status = Some(status.clone());
            status
        });
        Update { log, status, alive: !worker.stalled, stall }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Phase;

    fn worker(phase: Phase, ms: u64, stalled: bool) -> WorkerStatus {
        WorkerStatus { phase, last_progress_ms: ms, stalled }
    }

    #[test]
    fn reports_status_changes_once() {
        let mut t = Tracker::default();
        let u = t.update(worker(Phase::Connect, 0, false), false, None);
        assert_eq!(u, Update { log: None, status: Some("waiting for the device".into()), alive: true, stall: None });
        let u = t.update(worker(Phase::Connect, 900, false), false, None);
        assert_eq!(u, Update { log: None, status: None, alive: true, stall: None });
        let u = t.update(worker(Phase::Idle, 10, false), true, Some("USBMONITOR_3_5"));
        assert_eq!(u.status.as_deref(), Some("connected (USBMONITOR_3_5)"));
        let u = t.update(worker(Phase::Write, 10, false), true, None);
        assert_eq!(u.status.as_deref(), Some("connected (unknown device)"));
    }

    #[test]
    fn stall_stops_the_keep_alive_and_is_logged_once() {
        let mut t = Tracker::default();
        t.update(worker(Phase::Idle, 0, false), true, Some("USBMONITOR_3_5"));
        let u = t.update(worker(Phase::Drain, 10_400, true), true, Some("USBMONITOR_3_5"));
        assert!(!u.alive);
        assert_eq!(u.stall, Some(true));
        let log = u.log.expect("logged");
        assert!(log.contains("no progress for 10 s in phase drain"), "{log}");
        assert_eq!(u.status.as_deref(), Some("serial worker stalled in phase drain: the device does not take data"));
        let u = t.update(worker(Phase::Drain, 11_400, true), true, Some("USBMONITOR_3_5"));
        assert_eq!(u, Update { log: None, status: None, alive: false, stall: None });
        let u = t.update(worker(Phase::Idle, 5, false), true, Some("USBMONITOR_3_5"));
        assert_eq!(u.log.as_deref(), Some("serial worker resumed"));
        assert_eq!(u.status.as_deref(), Some("connected (USBMONITOR_3_5)"));
        assert!(u.alive);
        assert_eq!(u.stall, Some(false));
    }
}
