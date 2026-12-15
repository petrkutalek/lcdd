//! Shared display state and the serial worker, the only thread that touches the port.

use std::collections::VecDeque;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::constants::{
    BITMAP_CHUNK, CMD_OVERHEAD_BYTES, DISPLAY, FLUSH_HISTORY, HELLO_ATTEMPTS, MAX_RECTS, ORIENTATION, POLL_INTERVAL,
    RESET_HANGUP_TIMEOUT, STALL_LIMIT,
};
use crate::diff::{diff, drawable};
use crate::fb::Framebuffer;
use crate::proto::{self, HEADER_LEN, Rect};
use crate::serial::Port;

/// Requested power state of the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Power {
    On,
    Off,
    /// Off until the first drawing request, then `On` (`--initial-power first-image`).
    OffUntilImage,
}

/// What one flush sent to the device.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct FlushReport {
    pub rects: usize,
    pub bytes: usize,
    /// Transfer duration in whole milliseconds, rounded to the nearest.
    pub ms: u64,
}

/// Counters since the daemon started.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Stats {
    pub flushes: u64,
    pub commands: u64,
    pub bytes: u64,
    pub connects: u64,
    /// RESET commands sent (`POST /reset`). Defaults to 0 when missing, so a newer
    /// `lcdd-mcp` reads the status of an older daemon.
    #[serde(default)]
    pub resets: u64,
    /// HELLOs that got no reply within 1 s at INIT (each is sent again, up to
    /// `HELLO_ATTEMPTS` times). Defaults to 0 when missing, like `resets`.
    #[serde(default)]
    pub hello_unanswered: u64,
    pub last_flush: FlushReport,
}

/// Whether the daemon is stopping (SIGTERM, SIGINT); see `Shared::stop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Running,
    /// The worker finishes the flush in progress, sends SCREEN_OFF if `screen_off`,
    /// closes the port and sends nothing more.
    Stopping {
        screen_off: bool,
    },
    /// The worker has finished; the port is closed.
    Stopped,
}

/// What the serial worker is doing; see `Shared::worker_status`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum Phase {
    /// Opening the port, or waiting to retry while the device is absent.
    #[default]
    Connect,
    /// Connected, waiting for work.
    Idle,
    /// Waiting for the reply to HELLO.
    Hello,
    /// Writing commands or pixel data.
    Write,
    /// Waiting until the driver has handed the data to the device (`tcdrain()`).
    Drain,
    /// Waiting for the device to leave USB after RESET.
    Reset,
    /// The worker has finished.
    Stopped,
}

impl Phase {
    const ALL: [Phase; 7] =
        [Phase::Connect, Phase::Idle, Phase::Hello, Phase::Write, Phase::Drain, Phase::Reset, Phase::Stopped];

    fn from_u8(v: u8) -> Phase {
        Phase::ALL.get(usize::from(v)).copied().unwrap_or_default()
    }

    /// The name used in `GET /status`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Phase::Connect => "connect",
            Phase::Idle => "idle",
            Phase::Hello => "hello",
            Phase::Write => "write",
            Phase::Drain => "drain",
            Phase::Reset => "reset",
            Phase::Stopped => "stopped",
        }
    }
}

/// Progress of the serial worker (docs/DESIGN.md §4.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerStatus {
    pub phase: Phase,
    /// Milliseconds since the worker last made progress. A connected, idle worker makes
    /// progress at least once per second.
    pub last_progress_ms: u64,
    /// No progress for `STALL_LIMIT` (10 s): the worker is blocked, typically in a write to
    /// a device that has stopped taking data. Only a re-enumeration of the device ends it.
    pub stalled: bool,
}

/// State shared by the service layer and the serial worker, behind `Shared::lock`.
pub struct State {
    /// Content clients want on the display.
    pub desired: Framebuffer,
    /// Incremented on every accepted change (pixels, power, brightness, refresh).
    pub write_gen: u64,
    /// Highest `write_gen` whose content has been handed to the device.
    pub flushed_gen: u64,
    pub power: Power,
    pub brightness: u8,
    /// Forget what the panel shows and send everything again.
    pub refresh: bool,
    /// Send RESET: the device leaves USB and enumerates again; the worker reconnects and
    /// redraws everything. Cleared without sending when the worker (re)connects anyway.
    pub reset: bool,
    pub connected: bool,
    pub sub_revision: Option<&'static str>,
    pub stats: Stats,
    pub lifecycle: Lifecycle,
}

impl State {
    /// Initial state: nothing flushed, not connected.
    pub fn new(desired: Framebuffer, power: Power, brightness: u8) -> State {
        State {
            desired,
            write_gen: 0,
            flushed_gen: 0,
            power,
            brightness,
            refresh: false,
            reset: false,
            connected: false,
            sub_revision: None,
            stats: Stats::default(),
            lifecycle: Lifecycle::Running,
        }
    }
}

/// A finished flush that carried the changes with generations `from + 1 ..= to`.
#[derive(Clone, Copy, Debug)]
struct FlushRecord {
    from: u64,
    to: u64,
    report: FlushReport,
}

/// The recent flushes, published by the worker for requests that wait for their change.
#[derive(Clone, Debug, Default)]
pub struct FlushLog {
    /// Highest generation handed to the device; equals `State::flushed_gen`.
    generation: u64,
    /// Newest last, at most `FLUSH_HISTORY` entries.
    recent: VecDeque<FlushRecord>,
}

impl FlushLog {
    /// Highest generation handed to the device.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Report of the flush that carried the change `generation`. If that flush is no longer
    /// in the history, the oldest one remembered is the closest.
    pub fn report_for(&self, generation: u64) -> FlushReport {
        self.recent
            .iter()
            .find(|r| r.from < generation && generation <= r.to)
            .or(self.recent.front())
            .map(|r| r.report)
            .unwrap_or_default()
    }

    fn record(&mut self, from: u64, to: u64, report: FlushReport) {
        if self.recent.len() == FLUSH_HISTORY {
            self.recent.pop_front();
        }
        self.recent.push_back(FlushRecord { from, to, report });
        self.generation = to;
    }
}

/// The state with the means to wake the worker and to wait for flushes.
pub struct Shared {
    state: Mutex<State>,
    /// Wakes the worker when there is new work.
    cv: Condvar,
    /// Finished flushes, for requests waiting for their change (async side).
    flushes: watch::Sender<FlushLog>,
    /// Reference point of `progress_ms`.
    epoch: Instant,
    /// Milliseconds after `epoch` when the worker last made progress (`Shared::beat`).
    /// Outside the lock, so that a worker blocked while holding it is still noticed.
    progress_ms: AtomicU64,
    /// `Phase` of the worker, as `u8`.
    phase: AtomicU8,
}

impl Shared {
    /// Wraps the initial state.
    pub fn new(state: State) -> Shared {
        Shared {
            state: Mutex::new(state),
            cv: Condvar::new(),
            flushes: watch::Sender::new(FlushLog::default()),
            epoch: Instant::now(),
            progress_ms: AtomicU64::new(0),
            phase: AtomicU8::new(Phase::Connect as u8),
        }
    }

    /// Locks the state. A panic in another thread does not make the state unusable:
    /// every update is complete before the lock is released.
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the worker after a change of the state.
    pub fn notify_worker(&self) {
        self.cv.notify_all();
    }

    /// Receiver of the flush log; see `FlushLog`.
    pub fn subscribe_flushes(&self) -> watch::Receiver<FlushLog> {
        self.flushes.subscribe()
    }

    /// Asks the worker to stop and waits up to `timeout` until it has. The worker completes
    /// the flush in progress, so no bitmap is cut off, then sends SCREEN_OFF if
    /// `screen_off` and the screen is on. Returns false if the worker did not finish in
    /// time, e.g. because a write to the device blocks.
    pub fn stop(&self, screen_off: bool, timeout: Duration) -> bool {
        let mut st = self.lock();
        if st.lifecycle == Lifecycle::Running {
            st.lifecycle = Lifecycle::Stopping { screen_off };
        }
        self.cv.notify_all();
        let (st, _) = self
            .cv
            .wait_timeout_while(st, timeout, |st| st.lifecycle != Lifecycle::Stopped)
            .unwrap_or_else(PoisonError::into_inner);
        st.lifecycle == Lifecycle::Stopped
    }

    /// Progress of the serial worker. Reads no locked state.
    pub fn worker_status(&self) -> WorkerStatus {
        let phase = Phase::from_u8(self.phase.load(Ordering::Acquire));
        let since = self.elapsed_ms().saturating_sub(self.progress_ms.load(Ordering::Acquire));
        let stalled = phase != Phase::Stopped && Duration::from_millis(since) >= STALL_LIMIT;
        WorkerStatus { phase, last_progress_ms: since, stalled }
    }

    /// Records progress of the worker, which is now in `phase`.
    fn beat(&self, phase: Phase) {
        self.phase.store(phase as u8, Ordering::Release);
        self.progress_ms.store(self.elapsed_ms(), Ordering::Release);
    }

    fn elapsed_ms(&self) -> u64 {
        // u128 -> u64: the daemon does not run for 584 million years
        self.epoch.elapsed().as_millis() as u64
    }

    /// Publishes a flush that carried the generations `from + 1 ..= to`.
    pub(crate) fn publish_flush(&self, from: u64, to: u64, report: FlushReport) {
        self.flushes.send_modify(|log| log.record(from, to, report));
    }
}

/// How often the worker checks for the hang-up after RESET.
const RESET_POLL: Duration = Duration::from_millis(20);

/// The serial worker's own state: the port and what it last sent to the device.
struct Worker {
    shared: Arc<Shared>,
    device: PathBuf,
    port: Option<Port>,
    /// What the panel shows; meaningful only when `panel_valid`.
    panel: Framebuffer,
    panel_valid: bool,
    /// Last power/brightness sent since (re)connect; `None` = unknown.
    applied_on: Option<bool>,
    applied_brightness: Option<u8>,
    last_open_error: Option<String>,
}

/// Starts the serial worker. It runs until `Shared::stop`; if it panics, the process
/// exits with status 1 (requests could not be served without it), so a service manager
/// can restart the daemon.
pub fn spawn(shared: Arc<Shared>, device: PathBuf) -> thread::JoinHandle<()> {
    let mut w = Worker {
        shared,
        device,
        port: None,
        panel: Framebuffer::new(DISPLAY.0, DISPLAY.1, 0),
        panel_valid: false,
        applied_on: None,
        applied_brightness: None,
        last_open_error: None,
    };
    thread::Builder::new()
        .name("serial".into())
        .spawn(move || {
            // the panic message has already been printed by the default hook
            let result = panic::catch_unwind(AssertUnwindSafe(|| while w.step() {}));
            if result.is_err() {
                eprintln!("lcdd: serial worker failed; exiting");
                process::exit(1);
            }
        })
        .expect("spawn serial worker")
}

impl Worker {
    /// One round of work. Returns false once the worker has stopped.
    fn step(&mut self) -> bool {
        let shared = Arc::clone(&self.shared);
        // copied out first: the lock must not be held while stopping
        let lifecycle = shared.lock().lifecycle;
        if let Lifecycle::Stopping { screen_off } = lifecycle {
            self.stop(screen_off);
            return false;
        }

        if self.port.is_none() && !self.connect() {
            // retry after POLL_INTERVAL; only a stop request ends the wait early
            let st = shared.lock();
            let _ = shared
                .cv
                .wait_timeout_while(st, POLL_INTERVAL, |st| st.lifecycle == Lifecycle::Running)
                .unwrap_or_else(PoisonError::into_inner);
            shared.beat(Phase::Connect);
            return true;
        }

        let mut st = shared.lock();
        shared.beat(Phase::Idle);
        while !self.has_work(&st) {
            let (guard, timeout) = shared.cv.wait_timeout(st, POLL_INTERVAL).unwrap_or_else(PoisonError::into_inner);
            st = guard;
            shared.beat(Phase::Idle);
            if timeout.timed_out() && !self.has_work(&st) {
                drop(st);
                if self.port.as_ref().is_some_and(Port::hung_up) {
                    self.disconnect("device hung up");
                }
                return true;
            }
        }
        if st.lifecycle != Lifecycle::Running {
            // handled at the start of the next step
            return true;
        }

        if st.reset {
            st.reset = false;
            drop(st);
            self.reset_device();
            return true;
        }

        // snapshot under the lock, send without it
        let generation = st.write_gen;
        let want_on = st.power == Power::On;
        let brightness = st.brightness;
        if st.refresh {
            st.refresh = false;
            self.panel_valid = false;
        }
        let rects = diff(&st.desired, self.panel_valid.then_some(&self.panel), CMD_OVERHEAD_BYTES, MAX_RECTS);
        // rectangles whose payload the device ignores are enlarged (DESIGN §3.3 item 10)
        let pieces: Vec<(Rect, Vec<u16>)> =
            rects.into_iter().map(|r| drawable(r, DISPLAY)).map(|r| (r, st.desired.read_rect(r))).collect();
        drop(st);

        let t0 = Instant::now();
        match self.send(want_on, brightness, &pieces) {
            Ok((commands, bytes)) => {
                for (r, px) in &pieces {
                    self.panel.write_rect(*r, px);
                }
                self.panel_valid = true;
                let report = FlushReport { rects: pieces.len(), bytes, ms: round_ms(t0.elapsed()) };
                let mut st = shared.lock();
                let previous = st.flushed_gen;
                st.flushed_gen = previous.max(generation);
                st.stats.flushes += 1;
                st.stats.commands += commands;
                st.stats.bytes += bytes as u64;
                st.stats.last_flush = report;
                drop(st);
                // a flush without new changes (e.g. the redraw after a reconnect) completes no request
                if generation > previous {
                    shared.publish_flush(previous, generation, report);
                }
            }
            Err(e) => self.disconnect(&format!("write failed: {e}")),
        }
        true
    }

    /// Final step: SCREEN_OFF if asked for and the screen is on, then close the port.
    /// Nothing is sent after SCREEN_OFF, so the screen goes off completely, backlight
    /// included (docs/DESIGN.md §3.3 item 7).
    fn stop(&mut self, screen_off: bool) {
        if let Some(port) = self.port.as_mut()
            && screen_off
            && self.applied_on != Some(false)
        {
            self.shared.beat(Phase::Write);
            match port.write_all(&proto::screen_off()).and_then(|()| port.drain()) {
                Ok(()) => eprintln!("lcdd: screen switched off"),
                Err(e) => eprintln!("lcdd: {}: cannot switch the screen off: {e}", self.device.display()),
            }
        }
        self.port = None;
        self.shared.beat(Phase::Stopped);
        let mut st = self.shared.lock();
        st.lifecycle = Lifecycle::Stopped;
        st.connected = false;
        drop(st);
        // wakes `Shared::stop`
        self.shared.cv.notify_all();
    }

    /// Sends RESET, waits until the device has left USB, and closes the port. The normal
    /// reconnect then runs INIT and redraws the full frame; the flush that does it carries
    /// the change that asked for the reset. A device that does not leave USB within
    /// `RESET_HANGUP_TIMEOUT` is reopened all the same.
    fn reset_device(&mut self) {
        let port = self.port.as_mut().expect("connected");
        self.shared.beat(Phase::Write);
        if let Err(e) = port.write_all(&proto::reset()).and_then(|()| {
            self.shared.beat(Phase::Drain);
            port.drain()
        }) {
            self.disconnect(&format!("write failed: {e}"));
            return;
        }
        let sent = Instant::now();
        // a stop request ends the wait: the daemon should not exceed STOP_TIMEOUT for it
        while !port.hung_up()
            && sent.elapsed() < RESET_HANGUP_TIMEOUT
            && self.shared.lock().lifecycle == Lifecycle::Running
        {
            self.shared.beat(Phase::Reset);
            thread::sleep(RESET_POLL);
        }
        let reason = if port.hung_up() {
            format!("reset sent, device left USB after {} ms", sent.elapsed().as_millis())
        } else {
            format!("reset sent, device still present after {} s", RESET_HANGUP_TIMEOUT.as_secs())
        };
        self.shared.lock().stats.resets += 1;
        self.disconnect(&reason);
    }

    /// Whether the state asks for something the device does not have yet.
    fn has_work(&self, st: &State) -> bool {
        st.lifecycle != Lifecycle::Running
            || st.write_gen != st.flushed_gen
            || st.refresh
            || st.reset
            // after (re)connect: draw the full frame, also while the screen is off
            || !self.panel_valid
            || self.applied_on != Some(st.power == Power::On)
            // brightness is sent only while the screen is on (see `send`)
            || (st.power == Power::On && self.applied_brightness != Some(st.brightness))
    }

    /// Order: screen off first, pixels while the screen state is unchanged, screen on,
    /// brightness last. The panel keeps pixels sent while it is off (verified with
    /// `lcdd probe`), so turning on never shows a partially drawn frame.
    ///
    /// SET_BRIGHTNESS is sent only while the screen is on: like SCREEN_ON, it switches the
    /// screen on (docs/DESIGN.md §3.3 item 7). A brightness change made while off is kept
    /// and sent right after SCREEN_ON.
    fn send(&mut self, want_on: bool, brightness: u8, pieces: &[(Rect, Vec<u16>)]) -> io::Result<(u64, usize)> {
        let port = self.port.as_mut().expect("connected");
        let shared = &self.shared;
        let mut commands = 0;
        let mut bytes = 0;

        shared.beat(Phase::Write);
        if !want_on && self.applied_on != Some(false) {
            port.write_all(&proto::screen_off())?;
            self.applied_on = Some(false);
            commands += 1;
            bytes += HEADER_LEN;
        }
        let mut payload = Vec::new();
        for (r, px) in pieces {
            payload.clear();
            for p in px {
                // no pixel byte may look like a command code (proto::wire_pixel, issue #9)
                payload.extend_from_slice(&proto::wire_pixel(*p));
            }
            // header in its own write(), payload in chunks, as the Python implementation does
            port.write_all(&r.bitmap_header())?;
            port.write_chunked(&payload, BITMAP_CHUNK)?;
            commands += 1;
            bytes += HEADER_LEN + payload.len();
        }
        shared.beat(Phase::Drain);
        port.drain()?;

        shared.beat(Phase::Write);
        if want_on && self.applied_on != Some(true) {
            port.write_all(&proto::screen_on())?;
            self.applied_on = Some(true);
            commands += 1;
            bytes += HEADER_LEN;
        }
        if want_on && self.applied_brightness != Some(brightness) {
            // the level is validated before it reaches the state
            port.write_all(&proto::brightness(brightness).expect("brightness 0..100"))?;
            self.applied_brightness = Some(brightness);
            commands += 1;
            bytes += HEADER_LEN;
        }
        shared.beat(Phase::Drain);
        port.drain()?;
        Ok((commands, bytes))
    }

    /// Opens the port and runs INIT. Returns false if either fails; the caller retries.
    fn connect(&mut self) -> bool {
        self.shared.beat(Phase::Connect);
        let mut port = match Port::open(&self.device) {
            Ok(p) => p,
            Err(e) => {
                let msg = e.to_string();
                if self.last_open_error.as_deref() != Some(&msg) {
                    eprintln!("lcdd: cannot open {}: {msg} (retrying)", self.device.display());
                    self.last_open_error = Some(msg);
                }
                return false;
            }
        };
        self.last_open_error = None;

        let hello = match init(&mut port, &self.shared) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("lcdd: {}: initialization failed: {e}", self.device.display());
                return false;
            }
        };
        let sub_revision = proto::sub_revision(&hello.reply);
        if hello.reply.is_empty() {
            eprintln!(
                "lcdd: {}: warning: no reply to HELLO after {HELLO_ATTEMPTS} attempts, assuming a 320x480 rev. A display",
                self.device.display()
            );
        } else if sub_revision.is_none() {
            eprintln!(
                "lcdd: {}: warning: unexpected HELLO reply ({} B: {}), assuming a 320x480 rev. A display",
                self.device.display(),
                hello.reply.len(),
                hex(&hello.reply)
            );
        } else if hello.unanswered > 0 {
            eprintln!(
                "lcdd: {}: HELLO answered at attempt {} of {HELLO_ATTEMPTS}",
                self.device.display(),
                hello.unanswered + 1
            );
        }

        self.port = Some(port);
        self.panel_valid = false;
        // init() switched the screen off; brightness is unknown until sent
        self.applied_on = Some(false);
        self.applied_brightness = None;

        let mut st = self.shared.lock();
        // INIT and the full redraw after this connect do what a reset would
        st.reset = false;
        st.connected = true;
        st.sub_revision = sub_revision;
        st.stats.connects += 1;
        st.stats.hello_unanswered += u64::from(hello.unanswered);
        drop(st);
        eprintln!("lcdd: connected to {} ({})", self.device.display(), sub_revision.unwrap_or("unknown"));
        true
    }

    /// Closes the port; what the panel shows, the power state and the brightness become unknown.
    fn disconnect(&mut self, reason: &str) {
        eprintln!("lcdd: {}: {reason}; reconnecting", self.device.display());
        self.port = None;
        self.panel_valid = false;
        self.applied_on = None;
        self.applied_brightness = None;
        self.shared.lock().connected = false;
    }
}

/// What the device answered to HELLO at INIT.
struct Hello {
    /// The reply, empty if no attempt got one.
    reply: Vec<u8>,
    /// Attempts that got no reply within the read timeout.
    unanswered: u32,
}

/// HELLO, mirror normal, orientation, screen off (hides the white power-up screen).
/// SCREEN_OFF comes last, so that only bitmaps follow it while the screen stays off.
/// HELLO is sent up to `HELLO_ATTEMPTS` times while it gets no reply at all; any reply
/// ends the attempts.
fn init(port: &mut Port, shared: &Shared) -> io::Result<Hello> {
    let mut reply = [0u8; HEADER_LEN];
    let mut n = 0;
    let mut unanswered = 0;
    while unanswered < HELLO_ATTEMPTS {
        shared.beat(Phase::Write);
        port.write_all(&proto::hello())?;
        shared.beat(Phase::Hello);
        n = port.read_timeout(&mut reply)?;
        if n > 0 {
            break;
        }
        unanswered += 1;
    }
    // also a late reply to an earlier attempt
    port.flush_input()?;

    shared.beat(Phase::Write);
    port.write_all(&proto::set_mirror_normal())?;
    port.write_all(&proto::set_orientation(ORIENTATION))?;
    port.write_all(&proto::screen_off())?;
    shared.beat(Phase::Drain);
    port.drain()?;
    Ok(Hello { reply: reply[..n].to_vec(), unanswered })
}

/// Bytes as space-separated hex pairs, e.g. `01 01 01`.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

/// Rounds a duration to the nearest whole millisecond.
fn round_ms(d: Duration) -> u64 {
    // u128 -> u64: a flush never takes 584 million years
    ((d.as_micros() + 500) / 1000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_ms_rounds_to_nearest() {
        assert_eq!(round_ms(Duration::from_micros(0)), 0);
        assert_eq!(round_ms(Duration::from_micros(120)), 0);
        assert_eq!(round_ms(Duration::from_micros(499)), 0);
        assert_eq!(round_ms(Duration::from_micros(500)), 1);
        assert_eq!(round_ms(Duration::from_micros(16_200)), 16);
        assert_eq!(round_ms(Duration::from_micros(9_800)), 10);
        assert_eq!(round_ms(Duration::from_millis(1_246)), 1_246);
    }

    fn report(rects: usize) -> FlushReport {
        FlushReport { rects, bytes: 0, ms: 0 }
    }

    #[test]
    fn flush_log_finds_the_flush_that_carried_a_change() {
        let mut log = FlushLog::default();
        log.record(0, 3, report(1));
        log.record(3, 4, report(2));
        log.record(4, 9, report(3));
        assert_eq!(log.generation(), 9);
        assert_eq!(log.report_for(1).rects, 1);
        assert_eq!(log.report_for(3).rects, 1);
        assert_eq!(log.report_for(4).rects, 2);
        assert_eq!(log.report_for(5).rects, 3);
        assert_eq!(log.report_for(9).rects, 3);
    }

    #[test]
    fn flush_log_is_bounded() {
        let mut log = FlushLog::default();
        for g in 0..(FLUSH_HISTORY as u64 + 10) {
            log.record(g, g + 1, report(g as usize + 1));
        }
        assert_eq!(log.recent.len(), FLUSH_HISTORY);
        // evicted: the oldest remembered flush is reported
        assert_eq!(log.report_for(1).rects, 11);
        assert_eq!(log.report_for(FLUSH_HISTORY as u64 + 10).rects, FLUSH_HISTORY + 10);
    }

    #[test]
    fn hex_pairs() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x01, 0xab, 0x00]), "01 ab 00");
    }

    #[test]
    fn phase_round_trip_and_names() {
        for p in Phase::ALL {
            assert_eq!(Phase::from_u8(p as u8), p);
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
    }

    #[test]
    fn worker_status_reports_a_stall() {
        let mut shared = Shared::new(State::new(Framebuffer::new(DISPLAY.0, DISPLAY.1, 0), Power::On, 50));
        // pretend the daemon started 2 * STALL_LIMIT ago
        shared.epoch = Instant::now().checked_sub(STALL_LIMIT * 2).expect("uptime");
        shared.beat(Phase::Drain);
        let ws = shared.worker_status();
        assert_eq!(ws.phase, Phase::Drain);
        assert!(!ws.stalled && ws.last_progress_ms < 1000, "{ws:?}");
        // last progress at the start, 2 * STALL_LIMIT ago
        shared.progress_ms.store(0, Ordering::Release);
        let ws = shared.worker_status();
        assert!(ws.stalled && ws.last_progress_ms >= 2 * STALL_LIMIT.as_millis() as u64, "{ws:?}");
        shared.phase.store(Phase::Stopped as u8, Ordering::Release);
        assert!(!shared.worker_status().stalled, "a stopped worker never stalls");
    }

    #[test]
    fn stop_without_device_returns_at_once() {
        let shared = Arc::new(Shared::new(State::new(Framebuffer::new(DISPLAY.0, DISPLAY.1, 0), Power::On, 50)));
        let worker = spawn(Arc::clone(&shared), PathBuf::from("/nonexistent/lcdd-test"));
        // the worker is waiting to retry the open; the stop request ends the wait
        thread::sleep(Duration::from_millis(50));
        let t0 = Instant::now();
        assert!(shared.stop(true, Duration::from_secs(5)));
        assert!(t0.elapsed() < POLL_INTERVAL / 2, "{:?}", t0.elapsed());
        assert_eq!(shared.lock().lifecycle, Lifecycle::Stopped);
        worker.join().expect("worker thread ends");
        // a second stop finds the worker stopped
        assert!(shared.stop(true, Duration::ZERO));
    }
}
