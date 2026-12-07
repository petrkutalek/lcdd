//! Raw serial port access (termios via rustix, no unsafe code).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::termios::{
    ControlModes, OptionalActions, QueueSelector, SpecialCodeIndex, ioctl_tiocexcl, ioctl_tiocnxcl, tcdrain, tcflush,
    tcgetattr, tcsetattr,
};

/// Nominal baud rate used by the Python implementation (irrelevant for CDC ACM throughput).
const BAUD: u32 = 115_200;
/// Read timeout in tenths of a second (termios VTIME).
const READ_TIMEOUT_DS: u8 = 10;

/// An open serial port in raw mode, used exclusively by this process.
pub struct Port {
    file: File,
}

impl Port {
    /// Opens `path` exclusively (`TIOCEXCL`) as a raw tty without flow control and
    /// discards pending input and output.
    pub fn open(path: &Path) -> io::Result<Port> {
        // O_NONBLOCK only for open(): without CLOCAL set yet, open() could wait for carrier
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags((OFlags::NOCTTY | OFlags::NONBLOCK).bits() as i32)
            .open(path)?;

        // refuse a second opener (other process using the same display)
        ioctl_tiocexcl(&file)?;

        let mut t = tcgetattr(&file)?;
        t.make_raw();
        t.control_modes |= ControlModes::CLOCAL | ControlModes::CREAD;
        // no hardware flow control; cleared explicitly, a previous user of the tty may have set it
        t.control_modes -= ControlModes::CRTSCTS;
        t.set_speed(BAUD)?;
        // read() returns after at least 1 byte or after the timeout
        t.special_codes[SpecialCodeIndex::VMIN] = 0;
        t.special_codes[SpecialCodeIndex::VTIME] = READ_TIMEOUT_DS;
        tcsetattr(&file, OptionalActions::Now, &t)?;

        // back to blocking I/O
        let flags = fcntl_getfl(&file)?;
        fcntl_setfl(&file, flags - OFlags::NONBLOCK)?;

        tcflush(&file, QueueSelector::IOFlush)?;
        Ok(Port { file })
    }

    /// Writes all of `data`.
    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.file.write_all(data)
    }

    /// Writes `data` in pieces of at most `chunk` bytes (one write() call each).
    pub fn write_chunked(&mut self, data: &[u8], chunk: usize) -> io::Result<()> {
        for piece in data.chunks(chunk) {
            self.file.write_all(piece)?;
        }
        Ok(())
    }

    /// Writes all of `data`, waits until the driver has handed it to the device, then
    /// pauses for `gap`, so the device sees a quiet line after every batch.
    pub fn send(&mut self, data: &[u8], gap: Duration) -> io::Result<()> {
        self.file.write_all(data)?;
        self.drain()?;
        thread::sleep(gap);
        Ok(())
    }

    /// As `send`, with `data` written in pieces of at most `chunk` bytes; the pause
    /// follows the last piece only.
    pub fn send_chunked(&mut self, data: &[u8], chunk: usize, gap: Duration) -> io::Result<()> {
        self.write_chunked(data, chunk)?;
        self.drain()?;
        thread::sleep(gap);
        Ok(())
    }

    /// Blocks until the driver has handed all written data to the device.
    pub fn drain(&self) -> io::Result<()> {
        tcdrain(&self.file)?;
        Ok(())
    }

    /// Reads up to `buf.len()` bytes; stops early on timeout. Returns the number of bytes read.
    pub fn read_timeout(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < buf.len() {
            let n = self.file.read(&mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        Ok(filled)
    }

    /// Discards data received but not read.
    pub fn flush_input(&self) -> io::Result<()> {
        tcflush(&self.file, QueueSelector::IFlush)?;
        Ok(())
    }

    /// True if the device has gone away (hang-up or error on the descriptor).
    /// Does not block and sends nothing to the device.
    pub fn hung_up(&self) -> bool {
        let mut fds = [PollFd::new(&self.file, PollFlags::empty())];
        let zero = Timespec { tv_sec: 0, tv_nsec: 0 };
        match poll(&mut fds, Some(&zero)) {
            Ok(_) => fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL),
            Err(_) => true,
        }
    }
}

impl Drop for Port {
    /// Releases the exclusive mode before the descriptor is closed. The flag belongs to the
    /// tty, not to the descriptor: where the tty outlives the close (a pty whose master
    /// stays open, a device that does not leave USB), a later open() by the same
    /// unprivileged daemon would otherwise fail with EBUSY.
    fn drop(&mut self) {
        // fails only if the device is already gone, and then there is nothing to release
        let _ = ioctl_tiocnxcl(&self.file);
    }
}
