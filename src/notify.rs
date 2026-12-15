//! Notifications to the service manager (the `sd_notify` protocol of systemd) without
//! libsystemd: one datagram per message to the unix socket named by `$NOTIFY_SOCKET`.
//! std only, no unsafe code (docs/DESIGN.md §4.8).

use std::env;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::Path;
use std::process;
use std::time::Duration;

/// The daemon accepts requests (sent after the address is bound).
pub const READY: &str = "READY=1";

/// The daemon is stopping.
pub const STOPPING: &str = "STOPPING=1";

/// Keep-alive for the service manager's watchdog (`WatchdogSec=`).
pub const WATCHDOG: &str = "WATCHDOG=1";

/// A socket for messages to the service manager.
pub struct Notifier {
    socket: UnixDatagram,
    addr: SocketAddr,
}

impl Notifier {
    /// Notifier for `$NOTIFY_SOCKET`; `None` if the variable is not set or empty, i.e. the
    /// daemon was not started by systemd with `Type=notify`. An address that cannot be used
    /// or a socket that cannot be created (e.g. `RestrictAddressFamilies=` without
    /// `AF_UNIX`) is an error: the service manager would wait for `READY=1` in vain.
    pub fn from_env() -> io::Result<Option<Notifier>> {
        let Some(value) = env::var_os("NOTIFY_SOCKET").filter(|v| !v.is_empty()) else {
            return Ok(None);
        };
        let addr = address(&value).map_err(|e| io::Error::new(e.kind(), format!("NOTIFY_SOCKET={value:?}: {e}")))?;
        let socket = UnixDatagram::unbound().map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("cannot create a unix socket for systemd notifications: {e} (the unit must allow AF_UNIX)"),
            )
        })?;
        Ok(Some(Notifier { socket, addr }))
    }

    /// Sends one message, e.g. `READY` or `STATUS=...` (a single line).
    pub fn send(&self, msg: &str) -> io::Result<()> {
        let sent = self.socket.send_to_addr(msg.as_bytes(), &self.addr)?;
        if sent != msg.len() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "notification truncated"));
        }
        Ok(())
    }
}

/// Interval of the service manager's watchdog (`$WATCHDOG_USEC`), if it is meant for this
/// process (`$WATCHDOG_PID` unset or equal to its PID).
pub fn watchdog_interval() -> Option<Duration> {
    let usec = env::var("WATCHDOG_USEC").ok();
    let pid = env::var("WATCHDOG_PID").ok();
    parse_watchdog(usec.as_deref(), pid.as_deref(), process::id())
}

/// See `watchdog_interval`.
fn parse_watchdog(usec: Option<&str>, pid: Option<&str>, own_pid: u32) -> Option<Duration> {
    if let Some(pid) = pid
        && pid.parse::<u32>().ok()? != own_pid
    {
        return None;
    }
    let usec: u64 = usec?.parse().ok()?;
    (usec > 0).then(|| Duration::from_micros(usec))
}

/// A path (`/run/systemd/notify`) or an abstract name (`@name`). Other kinds, e.g. the
/// `vsock:` addresses of virtual machines, are not supported.
fn address(value: &OsStr) -> io::Result<SocketAddr> {
    let bytes = value.as_bytes();
    match bytes.first() {
        Some(b'/') => SocketAddr::from_pathname(Path::new(value)),
        Some(b'@') => abstract_address(&bytes[1..]),
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "unsupported address")),
    }
}

#[cfg(target_os = "linux")]
fn abstract_address(name: &[u8]) -> io::Result<SocketAddr> {
    use std::os::linux::net::SocketAddrExt;
    SocketAddr::from_abstract_name(name)
}

#[cfg(not(target_os = "linux"))]
fn abstract_address(_name: &[u8]) -> io::Result<SocketAddr> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "abstract socket addresses exist only on Linux"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn watchdog_interval_from_environment_values() {
        assert_eq!(parse_watchdog(Some("20000000"), None, 7), Some(Duration::from_secs(20)));
        assert_eq!(parse_watchdog(Some("20000000"), Some("7"), 7), Some(Duration::from_secs(20)));
        // meant for another process
        assert_eq!(parse_watchdog(Some("20000000"), Some("8"), 7), None);
        assert_eq!(parse_watchdog(Some("20000000"), Some("x"), 7), None);
        assert_eq!(parse_watchdog(None, None, 7), None);
        assert_eq!(parse_watchdog(Some("0"), None, 7), None);
        assert_eq!(parse_watchdog(Some("-1"), None, 7), None);
        assert_eq!(parse_watchdog(Some("20s"), None, 7), None);
    }

    #[test]
    fn address_kinds() {
        assert!(address(OsStr::new("/run/systemd/notify")).unwrap().as_pathname().is_some());
        assert!(address(OsStr::new("relative/path")).is_err());
        assert!(address(OsStr::new("vsock:2:1234")).is_err());
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;
            let a = address(OsStr::new("@lcdd/notify")).unwrap();
            assert_eq!(a.as_abstract_name(), Some(&b"lcdd/notify"[..]));
        }
    }

    fn receive(server: &UnixDatagram) -> String {
        let mut buf = [0u8; 256];
        let n = server.recv(&mut buf).expect("datagram");
        String::from_utf8(buf[..n].to_vec()).expect("utf-8")
    }

    #[test]
    fn sends_to_a_path() {
        let dir = env::temp_dir().join(format!("lcdd-notify-test-{}", process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notify");
        let _ = fs::remove_file(&path);
        let server = UnixDatagram::bind(&path).unwrap();
        let n = Notifier { socket: UnixDatagram::unbound().unwrap(), addr: address(path.as_os_str()).unwrap() };
        n.send(READY).unwrap();
        n.send("STATUS=connected").unwrap();
        assert_eq!(receive(&server), "READY=1");
        assert_eq!(receive(&server), "STATUS=connected");
        drop(server);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sends_to_an_abstract_name() {
        use std::os::linux::net::SocketAddrExt;
        let name = format!("lcdd-notify-test-{}", process::id());
        let server = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes()).unwrap()).unwrap();
        let value = format!("@{name}");
        let n = Notifier { socket: UnixDatagram::unbound().unwrap(), addr: address(OsStr::new(&value)).unwrap() };
        n.send(WATCHDOG).unwrap();
        assert_eq!(receive(&server), "WATCHDOG=1");
    }
}
