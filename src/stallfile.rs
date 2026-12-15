//! The stall file: the daemon creates it while its serial worker is stalled, and
//! `lcdd usb-reset --stall-file` takes the device path from it (docs/DESIGN.md §4.8).
//! systemd watches it with a path unit (contrib/lcdd-recover.path).
//!
//! The file holds the absolute device path and a newline. It appears by a rename, so a
//! reader never sees it half written.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Longest stall file that is read; a device path is far shorter.
const MAX_LEN: u64 = 4096;

/// Where the daemon writes the stall file and what it writes there.
#[derive(Debug)]
pub struct StallFile {
    path: PathBuf,
    device: PathBuf,
}

impl StallFile {
    /// Checks that the directory of `path` exists and removes a stall file left from an
    /// earlier run. `device` is made absolute.
    pub fn new(path: &Path, device: &Path) -> io::Result<StallFile> {
        let dir = parent(path);
        if !dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("--stall-file {}: directory {} does not exist", path.display(), dir.display()),
            ));
        }
        let file = StallFile { path: path.to_owned(), device: std::path::absolute(device)? };
        file.remove()?;
        Ok(file)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Creates the file: written under a temporary name, then renamed.
    pub fn create(&self) -> io::Result<()> {
        let mut name = self.path.file_name().unwrap_or_default().to_owned();
        name.push(".tmp");
        let tmp = parent(&self.path).join(name);
        let mut content = self.device.as_os_str().as_bytes().to_vec();
        content.push(b'\n');
        fs::write(&tmp, content)?;
        fs::rename(&tmp, &self.path)
    }

    /// Removes the file; a missing file is fine.
    pub fn remove(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// The directory of `path`; `.` for a bare file name.
fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Reads the device path from the stall file at `path` and removes the file, also when its
/// content is not valid. `None` if there is no stall file.
pub fn take(path: &Path) -> io::Result<Option<PathBuf>> {
    let mut content = Vec::new();
    match fs::File::open(path) {
        Ok(f) => {
            f.take(MAX_LEN + 1).read_to_end(&mut content)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    fs::remove_file(path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })?;
    parse(&content).map(Some)
}

/// The device path in the content of a stall file: one absolute path and a newline.
fn parse(content: &[u8]) -> io::Result<PathBuf> {
    let invalid = |why: &str| io::Error::new(io::ErrorKind::InvalidData, format!("invalid stall file: {why}"));
    if content.len() as u64 > MAX_LEN {
        return Err(invalid("too long"));
    }
    let line = content.strip_suffix(b"\n").unwrap_or(content);
    if line.contains(&b'\n') || line.contains(&0) {
        return Err(invalid("more than one line"));
    }
    let device = PathBuf::from(OsStr::from_bytes(line));
    if !device.is_absolute() {
        return Err(invalid("not an absolute path"));
    }
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn create_take_and_remove() {
        let dir = TempDir::new();
        let path = dir.path().join("stalled");
        fs::write(&path, "left over\n").unwrap();
        let f = StallFile::new(&path, Path::new("/dev/serial/by-path/x:1.0")).unwrap();
        assert!(!path.exists(), "a stale file is removed");
        f.create().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"/dev/serial/by-path/x:1.0\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary file left");
        f.create().unwrap();
        assert_eq!(take(&path).unwrap(), Some(PathBuf::from("/dev/serial/by-path/x:1.0")));
        assert!(!path.exists());
        assert_eq!(take(&path).unwrap(), None);
        f.remove().unwrap();
    }

    #[test]
    fn device_is_made_absolute() {
        let dir = TempDir::new();
        let f = StallFile::new(&dir.path().join("s"), Path::new("ttyACM0")).unwrap();
        assert!(f.device.is_absolute());
        assert!(f.device.ends_with("ttyACM0"));
    }

    #[test]
    fn missing_directory() {
        let e = StallFile::new(Path::new("/nonexistent/lcdd/stalled"), Path::new("/dev/x")).unwrap_err();
        assert!(e.to_string().contains("directory /nonexistent/lcdd does not exist"), "{e}");
    }

    #[test]
    fn invalid_content_is_removed_and_refused() {
        let dir = TempDir::new();
        let path = dir.path().join("stalled");
        for content in [&b"dev/x\n"[..], b"", b"/dev/x\n/dev/y\n", b"/dev/\0x", &[b'/'; 5000]] {
            fs::write(&path, content).unwrap();
            assert_eq!(take(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert!(!path.exists());
        }
        fs::write(&path, "/dev/x").unwrap();
        assert_eq!(take(&path).unwrap(), Some(PathBuf::from("/dev/x")));
    }
}
