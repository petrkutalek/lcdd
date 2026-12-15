//! `lcdd usb-reset`: re-enumerates the display's USB device through sysfs, for a display
//! whose firmware has stopped taking data while it stays on USB (docs/DESIGN.md §4.8,
//! §10.8). std only, no unsafe code; needs root, because the sysfs attributes belong to it.
//!
//! - `port` (default): disables the USB port of the device and enables it again, on the
//!   USB 2 port and on its USB 3 peer (the same connector). The device disconnects and
//!   enumerates again; the port's power is cut only on hubs that switch it.
//! - `authorized`: deconfigures the device and configures it again
//!   (`authorized` 0, then 1), without a reset of the port.
//!
//! The running daemon notices the hang-up and reconnects by itself.
//!
//! With `--stall-file` the device path comes from the daemon's stall file
//! (crate::stallfile), for the automatic recovery by contrib/lcdd-recover.path.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::stallfile;

/// Where sysfs is mounted.
const SYS: &str = "/sys";

/// USB vendor and product ID of the display; any other device is refused.
const DISPLAY_ID: (&str, &str) = ("1a86", "5722");

/// How long the port stays disabled, or the device deauthorized.
const OFF_TIME: Duration = Duration::from_secs(2);

/// How long to wait for the device to appear again (measured: 3–4 s, DESIGN §10.8).
const REAPPEAR_TIMEOUT: Duration = Duration::from_secs(15);

/// How often to check whether the device has appeared again.
const REAPPEAR_POLL: Duration = Duration::from_millis(100);

/// How the device is re-enumerated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Disable and enable the USB port (and its USB 3 peer).
    Port,
    /// `authorized` 0, then 1.
    Authorized,
}

/// The display's USB device in sysfs.
#[derive(Debug, PartialEq, Eq)]
struct UsbDevice {
    /// e.g. `/sys/devices/pci0000:00/0000:00:14.0/usb2/2-4`
    dir: PathBuf,
}

impl UsbDevice {
    /// The USB device of the tty `tty` (e.g. `ttyACM0`): the parent of the interface that
    /// `class/tty/<tty>/device` points to.
    fn of_tty(sys: &Path, tty: &str) -> io::Result<UsbDevice> {
        let link = sys.join("class/tty").join(tty).join("device");
        let interface = fs::canonicalize(&link)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e} (not a USB serial device?)", link.display())))?;
        let dir = interface
            .parent()
            .filter(|d| d.join("idVendor").exists())
            .ok_or_else(|| io::Error::other(format!("{}: not a USB interface", interface.display())))?
            .to_path_buf();
        Ok(UsbDevice { dir })
    }

    /// Name in sysfs, e.g. `2-4`.
    fn name(&self) -> String {
        self.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Refuses any device but the display.
    fn check_id(&self) -> io::Result<()> {
        let vendor = read_attr(&self.dir.join("idVendor"))?;
        let product = read_attr(&self.dir.join("idProduct"))?;
        if (vendor.as_str(), product.as_str()) != DISPLAY_ID {
            return Err(io::Error::other(format!(
                "{}: USB ID {vendor}:{product} is not the display ({}:{}); refusing",
                self.name(),
                DISPLAY_ID.0,
                DISPLAY_ID.1
            )));
        }
        Ok(())
    }

    /// The device's port and, if there is one, its USB 3 peer; each with a `disable`
    /// attribute.
    fn ports(&self) -> io::Result<Vec<PathBuf>> {
        let port = fs::canonicalize(self.dir.join("port"))
            .map_err(|e| io::Error::new(e.kind(), format!("{}: no port link: {e}", self.name())))?;
        let mut ports = vec![port.clone()];
        if let Ok(peer) = fs::canonicalize(port.join("peer")) {
            ports.push(peer);
        }
        for p in &ports {
            if !p.join("disable").exists() {
                return Err(io::Error::other(format!("{}: no 'disable' attribute (older kernel)", p.display())));
            }
        }
        Ok(ports)
    }
}

/// Takes the device path from the daemon's stall file at `path`, removes the file and
/// re-enumerates the device. Without the file there is nothing to do: the stall has ended.
pub fn run_stall_file(path: &Path, method: Method) -> io::Result<()> {
    let Some(device) = stallfile::take(path)? else {
        eprintln!("lcdd: usb-reset: no stall file {}; nothing to do", path.display());
        return Ok(());
    };
    eprintln!("lcdd: usb-reset: stall file {} names {}", path.display(), device.display());
    run(&device, method).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", device.display())))
}

/// Re-enumerates the USB device of `device` (a tty path, e.g. its `/dev/serial/by-path/`
/// name) and waits until `device` exists again.
pub fn run(device: &Path, method: Method) -> io::Result<()> {
    let tty = fs::canonicalize(device)?;
    let tty_name = tty.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let usb = UsbDevice::of_tty(Path::new(SYS), &tty_name)?;
    usb.check_id()?;
    let t0 = Instant::now();
    let pause = || {
        thread::sleep(OFF_TIME);
        if device.exists() {
            eprintln!("lcdd: usb-reset: warning: {} is still present while the device is off", device.display());
        }
    };
    match method {
        Method::Port => {
            let ports = usb.ports()?;
            let names: Vec<String> = ports.iter().map(|p| p.display().to_string()).collect();
            eprintln!(
                "lcdd: usb-reset: {}: disabling {} for {} s",
                usb.name(),
                names.join(" and "),
                OFF_TIME.as_secs()
            );
            cycle_ports(&ports, write_attr, pause)?;
        }
        Method::Authorized => {
            eprintln!("lcdd: usb-reset: {}: deauthorizing for {} s", usb.name(), OFF_TIME.as_secs());
            cycle_authorized(&usb, write_attr, pause)?;
        }
    }
    let deadline = Instant::now() + REAPPEAR_TIMEOUT;
    while !device.exists() {
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "did not appear again within {} s after the re-enumeration",
                REAPPEAR_TIMEOUT.as_secs()
            )));
        }
        thread::sleep(REAPPEAR_POLL);
    }
    let now = fs::canonicalize(device).map(|p| p.display().to_string()).unwrap_or_default();
    eprintln!("lcdd: usb-reset: {} is back as {now} after {} ms", usb.name(), t0.elapsed().as_millis());
    Ok(())
}

/// Disables the ports (the USB 3 peer first), waits with `pause`, then enables them
/// (the USB 2 port first), as uhubctl does. If enabling fails, the other ports are still
/// enabled; the first error is returned.
fn cycle_ports(
    ports: &[PathBuf],
    mut write: impl FnMut(&Path, &str) -> io::Result<()>,
    pause: impl FnOnce(),
) -> io::Result<()> {
    for (i, p) in ports.iter().enumerate().rev() {
        if let Err(e) = write(&p.join("disable"), "1") {
            // re-enable those already disabled
            for q in &ports[i + 1..] {
                let _ = write(&q.join("disable"), "0");
            }
            return Err(e);
        }
    }
    pause();
    let mut result = Ok(());
    for p in ports {
        if let Err(e) = write(&p.join("disable"), "0")
            && result.is_ok()
        {
            result = Err(e);
        }
    }
    result
}

/// `authorized` 0, `pause`, then 1.
fn cycle_authorized(
    usb: &UsbDevice,
    mut write: impl FnMut(&Path, &str) -> io::Result<()>,
    pause: impl FnOnce(),
) -> io::Result<()> {
    let attr = usb.dir.join("authorized");
    write(&attr, "0")?;
    pause();
    write(&attr, "1")
}

/// Contents of a sysfs attribute without the trailing newline.
fn read_attr(path: &Path) -> io::Result<String> {
    fs::read_to_string(path)
        .map(|s| s.trim_end().to_owned())
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// Writes a sysfs attribute; a refused write names the cause.
fn write_attr(path: &Path, value: &str) -> io::Result<()> {
    fs::write(path, value).map_err(|e| {
        let hint = if e.kind() == io::ErrorKind::PermissionDenied { " (run as root)" } else { "" };
        io::Error::new(e.kind(), format!("{}: {e}{hint}", path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::os::unix::fs::symlink;

    /// A sysfs tree as on the tested machine: ttyACM0 on 2-4, port usb2-port4 with the
    /// USB 3 peer usb3-port4 (if `peer`).
    fn fake_sysfs(sys: &Path, id: (&str, &str), peer: bool) -> PathBuf {
        let pci = sys.join("devices/pci0000:00/0000:00:14.0");
        let usb = pci.join("usb2/2-4");
        let interface = usb.join("2-4:1.0");
        let port = pci.join("usb2/2-0:1.0/usb2-port4");
        let peer_port = pci.join("usb3/3-0:1.0/usb3-port4");
        for d in [&interface, &port, &peer_port, &sys.join("class/tty/ttyACM0")] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(usb.join("idVendor"), format!("{}\n", id.0)).unwrap();
        fs::write(usb.join("idProduct"), format!("{}\n", id.1)).unwrap();
        fs::write(usb.join("authorized"), "1\n").unwrap();
        fs::write(port.join("disable"), "0\n").unwrap();
        fs::write(peer_port.join("disable"), "0\n").unwrap();
        symlink(&port, usb.join("port")).unwrap();
        if peer {
            symlink(&peer_port, port.join("peer")).unwrap();
        }
        symlink(&interface, sys.join("class/tty/ttyACM0/device")).unwrap();
        usb
    }

    #[test]
    fn finds_the_usb_device_and_its_ports() {
        let t = TempDir::new();
        let usb_dir = fake_sysfs(t.path(), DISPLAY_ID, true);
        let usb = UsbDevice::of_tty(t.path(), "ttyACM0").unwrap();
        assert_eq!(usb.dir, fs::canonicalize(&usb_dir).unwrap());
        assert_eq!(usb.name(), "2-4");
        usb.check_id().unwrap();
        let ports = usb.ports().unwrap();
        let names: Vec<_> = ports.iter().map(|p| p.file_name().unwrap().to_str().unwrap().to_owned()).collect();
        assert_eq!(names, ["usb2-port4", "usb3-port4"]);
    }

    #[test]
    fn port_without_peer() {
        let t = TempDir::new();
        fake_sysfs(t.path(), DISPLAY_ID, false);
        let ports = UsbDevice::of_tty(t.path(), "ttyACM0").unwrap().ports().unwrap();
        assert_eq!(ports.len(), 1);
    }

    #[test]
    fn refuses_other_devices() {
        let t = TempDir::new();
        fake_sysfs(t.path(), ("0403", "6001"), true);
        let e = UsbDevice::of_tty(t.path(), "ttyACM0").unwrap().check_id().unwrap_err();
        assert!(e.to_string().contains("0403:6001 is not the display"), "{e}");
    }

    #[test]
    fn unknown_tty() {
        let t = TempDir::new();
        fake_sysfs(t.path(), DISPLAY_ID, true);
        assert!(UsbDevice::of_tty(t.path(), "ttyS0").is_err());
    }

    #[test]
    fn port_cycle_order() {
        let ports = [PathBuf::from("/p2"), PathBuf::from("/p3")];
        let mut log = Vec::new();
        let paused = std::cell::Cell::new(false);
        cycle_ports(
            &ports,
            |p, v| {
                log.push(format!("{}={v}{}", p.display(), if paused.get() { " after" } else { "" }));
                Ok(())
            },
            || paused.set(true),
        )
        .unwrap();
        assert_eq!(log, ["/p3/disable=1", "/p2/disable=1", "/p2/disable=0 after", "/p3/disable=0 after"]);
    }

    #[test]
    fn port_cycle_enables_again_after_a_failed_disable() {
        let ports = [PathBuf::from("/p2"), PathBuf::from("/p3")];
        let mut log = Vec::new();
        let e = cycle_ports(
            &ports,
            |p, v| {
                log.push(format!("{}={v}", p.display()));
                if p.starts_with("/p2") && v == "1" { Err(io::Error::other("refused")) } else { Ok(()) }
            },
            || panic!("no pause after a failed disable"),
        )
        .unwrap_err();
        assert_eq!(e.to_string(), "refused");
        assert_eq!(log, ["/p3/disable=1", "/p2/disable=1", "/p3/disable=0"]);
    }

    #[test]
    fn authorized_cycle_on_files() {
        let t = TempDir::new();
        fake_sysfs(t.path(), DISPLAY_ID, true);
        let usb = UsbDevice::of_tty(t.path(), "ttyACM0").unwrap();
        let attr = usb.dir.join("authorized");
        cycle_authorized(&usb, write_attr, || assert_eq!(read_attr(&attr).unwrap(), "0")).unwrap();
        assert_eq!(read_attr(&attr).unwrap(), "1");
    }
}
