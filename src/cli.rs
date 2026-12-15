//! Command line parsing (std only). All configuration comes from here.

use std::net::SocketAddr;
use std::path::PathBuf;

use crate::service::parse_rgb;
use crate::usbreset::Method;

pub const USAGE: &str = "\
usage: lcdd [OPTIONS] <DEVICE>
       lcdd usb-reset [--method port|authorized] <DEVICE | --stall-file PATH>
       lcdd bench [--brightness 0..100] <DEVICE>
       lcdd probe [--brightness 0..100] <DEVICE>

options:
  --listen ADDR:PORT     HTTP listen address              (default 127.0.0.1:8523)
  --brightness 0..100    brightness after start           (default 50)
  --background RRGGBB    initial framebuffer color        (default 000000)
  --initial-power MODE   display power after start        (default splash)
                           off          off until POST /power {\"on\": true}
                           on           on at once, showing the background
                           first-image  off until the first /image or /fill is drawn
                           splash       on with the built-in splash screen
  --on-exit MODE         display power when the daemon stops (default off)
                           off          switch the screen off on SIGTERM or SIGINT
                           keep         leave the last content on
  --stall-file PATH      create PATH, holding the device path, while the serial
                         worker is stalled (for lcdd usb-reset --stall-file)
  --help                 show this help
  --version              show the version

usb-reset: re-enumerate the display's USB device through sysfs (as root), for a display
that has stopped taking data; the running daemon reconnects by itself
  --method port          disable and enable the USB port (default)
  --method authorized    deauthorize and authorize the USB device
  --stall-file PATH      take DEVICE from the daemon's stall file and remove the file;
                         without the file there is nothing to do

subcommands (only in builds with the cargo feature hw-tests):
  bench   measure throughput and per-command overhead
  probe   interactive checks of power-off and brightness behavior";

/// Display power state the daemon establishes after start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitialPower {
    Off,
    On,
    FirstImage,
    Splash,
}

/// What the daemon does with the display when it stops (SIGTERM, SIGINT).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnExit {
    Off,
    Keep,
}

/// Arguments of the daemon.
#[derive(Debug, PartialEq, Eq)]
pub struct DaemonArgs {
    pub device: PathBuf,
    pub listen: SocketAddr,
    pub brightness: u8,
    pub background: (u8, u8, u8),
    pub initial_power: InitialPower,
    pub on_exit: OnExit,
    pub stall_file: Option<PathBuf>,
}

/// Arguments of the hardware tools (`bench`, `probe`).
#[derive(Debug, PartialEq, Eq)]
pub struct ToolArgs {
    pub device: PathBuf,
    pub brightness: u8,
}

/// The display `usb-reset` acts on.
#[derive(Debug, PartialEq, Eq)]
pub enum ResetTarget {
    /// The device path given on the command line.
    Device(PathBuf),
    /// The device path in the daemon's stall file.
    StallFile(PathBuf),
}

/// Arguments of `usb-reset`.
#[derive(Debug, PartialEq, Eq)]
pub struct UsbResetArgs {
    pub target: ResetTarget,
    pub method: Method,
}

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Daemon(DaemonArgs),
    UsbReset(UsbResetArgs),
    Bench(ToolArgs),
    Probe(ToolArgs),
    Help,
    Version,
}

/// The subcommand, selected by the first argument.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sub {
    Daemon,
    UsbReset,
    Bench,
    Probe,
}

/// Parses the arguments after the program name. The error is a message for the user.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Command, String> {
    let mut it = args.into_iter().peekable();
    let sub = match it.peek().map(String::as_str) {
        Some("usb-reset") => Sub::UsbReset,
        Some("bench") => Sub::Bench,
        Some("probe") => Sub::Probe,
        _ => Sub::Daemon,
    };
    if sub != Sub::Daemon {
        it.next();
    }
    let daemon = sub == Sub::Daemon;
    let tool = matches!(sub, Sub::Bench | Sub::Probe);

    let mut device: Option<PathBuf> = None;
    let mut listen: Option<SocketAddr> = None;
    let mut brightness: Option<u8> = None;
    let mut background: Option<(u8, u8, u8)> = None;
    let mut initial_power: Option<InitialPower> = None;
    let mut on_exit: Option<OnExit> = None;
    let mut method: Option<Method> = None;
    let mut stall_file: Option<PathBuf> = None;

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--version" | "-V" => return Ok(Command::Version),
            "--brightness" if daemon || tool => set(&mut brightness, &arg, parse_brightness(&value(&mut it, &arg)?)?)?,
            "--listen" if daemon => {
                let v = value(&mut it, &arg)?;
                let addr = v.parse().map_err(|_| format!("--listen: invalid address '{v}'"))?;
                set(&mut listen, &arg, addr)?;
            }
            "--background" if daemon => set(&mut background, &arg, parse_color(&value(&mut it, &arg)?)?)?,
            "--initial-power" if daemon => {
                let v = value(&mut it, &arg)?;
                let mode = match v.as_str() {
                    "off" => InitialPower::Off,
                    "on" => InitialPower::On,
                    "first-image" => InitialPower::FirstImage,
                    "splash" => InitialPower::Splash,
                    _ => return Err(format!("--initial-power: expected off|on|first-image|splash, got '{v}'")),
                };
                set(&mut initial_power, &arg, mode)?;
            }
            "--on-exit" if daemon => {
                let v = value(&mut it, &arg)?;
                let mode = match v.as_str() {
                    "off" => OnExit::Off,
                    "keep" => OnExit::Keep,
                    _ => return Err(format!("--on-exit: expected off|keep, got '{v}'")),
                };
                set(&mut on_exit, &arg, mode)?;
            }
            "--method" if sub == Sub::UsbReset => {
                let v = value(&mut it, &arg)?;
                let m = match v.as_str() {
                    "port" => Method::Port,
                    "authorized" => Method::Authorized,
                    _ => return Err(format!("--method: expected port|authorized, got '{v}'")),
                };
                set(&mut method, &arg, m)?;
            }
            "--stall-file" if daemon || sub == Sub::UsbReset => {
                set(&mut stall_file, &arg, PathBuf::from(value(&mut it, &arg)?))?;
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => {
                if device.is_some() {
                    return Err(format!("unexpected argument '{arg}'"));
                }
                device = Some(PathBuf::from(arg));
            }
        }
    }

    let brightness = brightness.unwrap_or(50);
    let missing = || "missing <DEVICE>".to_owned();
    Ok(match sub {
        Sub::UsbReset => {
            let target = match (device, stall_file) {
                (Some(_), Some(_)) => return Err("give either <DEVICE> or --stall-file, not both".into()),
                (Some(d), None) => ResetTarget::Device(d),
                (None, Some(f)) => ResetTarget::StallFile(f),
                (None, None) => return Err(missing()),
            };
            Command::UsbReset(UsbResetArgs { target, method: method.unwrap_or(Method::Port) })
        }
        Sub::Bench => Command::Bench(ToolArgs { device: device.ok_or_else(missing)?, brightness }),
        Sub::Probe => Command::Probe(ToolArgs { device: device.ok_or_else(missing)?, brightness }),
        Sub::Daemon => Command::Daemon(DaemonArgs {
            device: device.ok_or_else(missing)?,
            listen: listen.unwrap_or(SocketAddr::from(([127, 0, 0, 1], 8523))),
            brightness,
            background: background.unwrap_or((0, 0, 0)),
            initial_power: initial_power.unwrap_or(InitialPower::Splash),
            on_exit: on_exit.unwrap_or(OnExit::Off),
            stall_file,
        }),
    })
}

/// The value that follows the option `opt`.
fn value<I: Iterator<Item = String>>(it: &mut I, opt: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("{opt}: missing value"))
}

/// Stores the value of `opt`; an option given twice is an error.
fn set<T>(slot: &mut Option<T>, opt: &str, v: T) -> Result<(), String> {
    if slot.replace(v).is_some() {
        return Err(format!("{opt}: given more than once"));
    }
    Ok(())
}

/// Value of `--brightness`: 0..=100.
fn parse_brightness(v: &str) -> Result<u8, String> {
    v.parse::<u8>().ok().filter(|&b| b <= 100).ok_or_else(|| format!("--brightness: expected 0..100, got '{v}'"))
}

/// Value of `--background`: `RRGGBB`.
fn parse_color(v: &str) -> Result<(u8, u8, u8), String> {
    parse_rgb(v).ok_or_else(|| format!("--background: expected RRGGBB, got '{v}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(|&s| s.to_owned()))
    }

    #[test]
    fn help_and_version() {
        assert_eq!(p(&["--help"]).unwrap(), Command::Help);
        assert_eq!(p(&["--version"]).unwrap(), Command::Version);
        assert_eq!(p(&["-V"]).unwrap(), Command::Version);
    }

    #[test]
    fn defaults() {
        assert_eq!(
            p(&["/dev/ttyACM0"]).unwrap(),
            Command::Daemon(DaemonArgs {
                device: "/dev/ttyACM0".into(),
                listen: "127.0.0.1:8523".parse().unwrap(),
                brightness: 50,
                background: (0, 0, 0),
                initial_power: InitialPower::Splash,
                on_exit: OnExit::Off,
                stall_file: None,
            })
        );
    }

    #[test]
    fn all_options() {
        let c = p(&[
            "--listen",
            "0.0.0.0:9000",
            "--brightness",
            "100",
            "--background",
            "ff8000",
            "--initial-power",
            "off",
            "--on-exit",
            "keep",
            "--stall-file",
            "/run/lcdd/stalled",
            "/dev/x",
        ])
        .unwrap();
        let Command::Daemon(d) = c else { panic!() };
        assert_eq!(d.listen, "0.0.0.0:9000".parse().unwrap());
        assert_eq!(d.brightness, 100);
        assert_eq!(d.background, (255, 128, 0));
        assert_eq!(d.initial_power, InitialPower::Off);
        assert_eq!(d.on_exit, OnExit::Keep);
        assert_eq!(d.stall_file, Some("/run/lcdd/stalled".into()));
    }

    #[test]
    fn initial_power_values() {
        for (v, want) in [
            ("off", InitialPower::Off),
            ("on", InitialPower::On),
            ("first-image", InitialPower::FirstImage),
            ("splash", InitialPower::Splash),
        ] {
            let Command::Daemon(d) = p(&["--initial-power", v, "/a"]).unwrap() else { panic!() };
            assert_eq!(d.initial_power, want);
        }
        assert!(p(&["--initial-power", "maybe", "/a"]).is_err());
    }

    #[test]
    fn on_exit_values() {
        for (v, want) in [("off", OnExit::Off), ("keep", OnExit::Keep)] {
            let Command::Daemon(d) = p(&["--on-exit", v, "/a"]).unwrap() else { panic!() };
            assert_eq!(d.on_exit, want);
        }
        assert!(p(&["--on-exit", "on", "/a"]).is_err());
        assert!(p(&["--on-exit", "off", "--on-exit", "keep", "/a"]).is_err());
        assert!(p(&["bench", "--on-exit", "off", "/dev/x"]).is_err());
    }

    #[test]
    fn tools() {
        assert_eq!(
            p(&["bench", "--brightness", "10", "/dev/x"]).unwrap(),
            Command::Bench(ToolArgs { device: "/dev/x".into(), brightness: 10 })
        );
        assert_eq!(
            p(&["probe", "/dev/x"]).unwrap(),
            Command::Probe(ToolArgs { device: "/dev/x".into(), brightness: 50 })
        );
        assert!(p(&["bench", "--listen", "127.0.0.1:1", "/dev/x"]).is_err());
        assert!(p(&["probe", "--initial-power", "on", "/dev/x"]).is_err());
    }

    #[test]
    fn usb_reset() {
        assert_eq!(
            p(&["usb-reset", "/dev/x"]).unwrap(),
            Command::UsbReset(UsbResetArgs { target: ResetTarget::Device("/dev/x".into()), method: Method::Port })
        );
        assert_eq!(
            p(&["usb-reset", "--method", "authorized", "/dev/x"]).unwrap(),
            Command::UsbReset(UsbResetArgs {
                target: ResetTarget::Device("/dev/x".into()),
                method: Method::Authorized
            })
        );
        assert_eq!(
            p(&["usb-reset", "--stall-file", "/run/lcdd/stalled"]).unwrap(),
            Command::UsbReset(UsbResetArgs {
                target: ResetTarget::StallFile("/run/lcdd/stalled".into()),
                method: Method::Port
            })
        );
        assert!(p(&["usb-reset", "--stall-file", "/s", "/dev/x"]).is_err());
        assert!(p(&["usb-reset", "--stall-file", "/s", "--stall-file", "/s"]).is_err());
        assert!(p(&["bench", "--stall-file", "/s", "/dev/x"]).is_err());
        assert!(p(&["usb-reset", "--method", "power", "/dev/x"]).is_err());
        assert!(p(&["usb-reset", "--method", "port", "--method", "port", "/dev/x"]).is_err());
        assert!(p(&["usb-reset", "--brightness", "10", "/dev/x"]).is_err());
        assert!(p(&["usb-reset", "--listen", "127.0.0.1:1", "/dev/x"]).is_err());
        assert!(p(&["usb-reset"]).is_err());
        assert!(p(&["--method", "port", "/dev/x"]).is_err());
        assert!(p(&["bench", "--method", "port", "/dev/x"]).is_err());
    }

    #[test]
    fn errors() {
        assert!(p(&[]).is_err());
        assert!(p(&["/a", "/b"]).is_err());
        assert!(p(&["--brightness", "101", "/a"]).is_err());
        assert!(p(&["--brightness", "5", "--brightness", "6", "/a"]).is_err());
        assert!(p(&["--background", "12345", "/a"]).is_err());
        assert!(p(&["--background", "+12345", "/a"]).is_err());
        assert!(p(&["--max-body", "4096", "/a"]).is_err());
        assert!(p(&["--listen"]).is_err());
        assert!(p(&["--foo", "/a"]).is_err());
    }

    /// Options named in a usage text, e.g. `--listen`.
    fn usage_options(usage: &str) -> Vec<&str> {
        let mut v: Vec<&str> = usage
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|w| w.starts_with("--") && w.len() > 2)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    // the man page and the bash completion follow USAGE and the crate version
    #[test]
    fn man_page_and_completion() {
        let man = include_str!("../contrib/man/lcdd.8");
        let completion = include_str!("../contrib/bash-completion/lcdd");
        let th = man.lines().find(|l| l.starts_with(".TH ")).expect(".TH line");
        assert!(th.contains(&format!("\"lcdd {}\"", env!("CARGO_PKG_VERSION"))), "{th}");
        let opts = usage_options(USAGE);
        assert!(opts.contains(&"--initial-power"));
        for opt in opts {
            assert!(man.contains(&opt.replace('-', "\\-")), "{opt} not in lcdd.8");
            assert!(completion.contains(opt), "{opt} not in the bash completion");
        }
        for mode in ["off", "on", "first-image", "splash"] {
            assert!(man.contains(&format!(".B {}\n", mode.replace('-', "\\-"))), "{mode} not in lcdd.8");
        }
        assert!(completion.contains("'off on first-image splash'"), "power modes in the bash completion");
        // "off" is checked with the power modes above
        assert!(man.contains(".B keep\n"), "keep not in lcdd.8");
        assert!(completion.contains("'off keep'"), "exit modes in the bash completion");
        for sub in ["bench", "probe", "usb-reset"] {
            assert!(man.contains(&format!(".B {}\n", sub.replace('-', "\\-"))), "{sub} not in lcdd.8");
            assert!(completion.contains(sub), "{sub} not in the bash completion");
        }
        for m in ["port", "authorized"] {
            assert!(man.contains(&format!(".B \\-\\-method {m}\n")), "--method {m} not in lcdd.8");
        }
        assert!(completion.contains("'port authorized'"), "methods in the bash completion");
    }
}
