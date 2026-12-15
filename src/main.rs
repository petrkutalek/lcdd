use std::io;
use std::process::ExitCode;
use std::sync::Arc;

use lcdd::cli::{self, Command, DaemonArgs, InitialPower, OnExit, ResetTarget};
use lcdd::constants::{DISPLAY, SPLASH_PNG, STOP_TIMEOUT};
use lcdd::fb::Framebuffer;
use lcdd::notify::{self, Notifier};
use lcdd::proto::Rect;
use lcdd::stallfile::StallFile;
use lcdd::worker::{self, Power, Shared, State};
#[cfg(feature = "hw-tests")]
use lcdd::{bench, probe};
use lcdd::{http, proto, service, signal, usbreset, watchdog};

fn main() -> ExitCode {
    let cmd = match cli::parse(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("lcdd: {e}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };

    let result = match cmd {
        Command::Help => {
            println!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Command::Version => {
            println!("lcdd {}", lcdd::version());
            return ExitCode::SUCCESS;
        }
        #[cfg(feature = "hw-tests")]
        Command::Bench(a) => bench::run(&a.device, a.brightness).map_err(|e| with_device(&a.device, e)),
        #[cfg(feature = "hw-tests")]
        Command::Probe(a) => probe::run(&a.device, a.brightness).map_err(|e| with_device(&a.device, e)),
        #[cfg(not(feature = "hw-tests"))]
        Command::Bench(_) | Command::Probe(_) => {
            eprintln!(
                "lcdd: bench and probe are not in this build; rebuild with: cargo build --release --features hw-tests"
            );
            return ExitCode::from(2);
        }
        Command::Daemon(a) => daemon(a),
        Command::UsbReset(a) => match &a.target {
            ResetTarget::Device(d) => usbreset::run(d, a.method),
            ResetTarget::StallFile(f) => usbreset::run_stall_file(f, a.method),
        }
        .map_err(|e| {
            let (ResetTarget::Device(p) | ResetTarget::StallFile(p)) = &a.target;
            io::Error::new(e.kind(), format!("usb-reset: {}: {e}", p.display()))
        }),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lcdd: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Prefixes the error of a hardware tool with the device path.
#[cfg(feature = "hw-tests")]
fn with_device(device: &std::path::Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", device.display()))
}

/// Runs the daemon until SIGTERM or SIGINT.
fn daemon(a: DaemonArgs) -> io::Result<()> {
    let (r, g, b) = a.background;
    let mut desired = Framebuffer::new(DISPLAY.0, DISPLAY.1, proto::rgb565(r, g, b));
    if a.initial_power == InitialPower::Splash {
        // part of the initial content, so the first flush already carries the splash
        let rgba = service::decode(SPLASH_PNG, DISPLAY.0, DISPLAY.1)
            .map_err(|e| io::Error::other(format!("built-in splash screen: {e}")))?;
        let full = Rect::new(0, 0, DISPLAY.0, DISPLAY.1, DISPLAY).expect("full-screen rectangle");
        desired.blend_rgba(full, &rgba);
    }
    let power = match a.initial_power {
        InitialPower::On | InitialPower::Splash => Power::On,
        InitialPower::Off => Power::Off,
        InitialPower::FirstImage => Power::OffUntilImage,
    };
    // created while the serial worker is stalled, for lcdd usb-reset --stall-file
    let stall_file = a.stall_file.as_deref().map(|p| StallFile::new(p, &a.device)).transpose()?.map(Arc::new);
    let shared = Arc::new(Shared::new(State::new(desired, power, a.brightness)));
    let service = Arc::new(service::Service::new(Arc::clone(&shared)));

    // started by systemd with Type=notify: report readiness, status and the watchdog keep-alive
    let notifier = Notifier::from_env()?.map(Arc::new);
    let watchdog_interval = notifier.as_ref().and(notify::watchdog_interval());

    let _worker = worker::spawn(Arc::clone(&shared), a.device.clone());
    let ready = || {
        if let Some(n) = &notifier {
            n.send(notify::READY).map_err(|e| io::Error::new(e.kind(), format!("cannot notify systemd: {e}")))?;
        }
        if let Some(w) = watchdog_interval {
            eprintln!("lcdd: systemd watchdog interval {} ms", w.as_millis());
        }
        tokio::spawn(watchdog::run(Arc::clone(&shared), notifier.clone(), watchdog_interval, stall_file.clone()));
        Ok(())
    };
    let name = http::serve(service, a.listen, signal::stop_requested(), ready)?;

    // HTTP has stopped, so nothing changes the state any more
    eprintln!("lcdd: {name} received; stopping");
    if let Some(n) = &notifier {
        // the keep-alives ended with the runtime; the worker may take up to STOP_TIMEOUT
        let _ = n.send(notify::STOPPING);
    }
    if !shared.stop(a.on_exit == OnExit::Off, STOP_TIMEOUT) {
        eprintln!("lcdd: serial worker did not finish within {} s; exiting", STOP_TIMEOUT.as_secs());
    }
    if let Some(f) = &stall_file
        && let Err(e) = f.remove()
    {
        eprintln!("lcdd: cannot remove the stall file {}: {e}", f.path().display());
    }
    Ok(())
}
