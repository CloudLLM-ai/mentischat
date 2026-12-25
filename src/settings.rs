//! Daemon settings. Only the synchronous binary entry point loads these,
//! before Tokio starts threads or any daemon options are evaluated.

use mentischat::private::{ensure_private_dir, open_secret};
use std::cell::Cell;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Read only the data directory's optional settings file. A project in the
/// working directory must never supply daemon settings or redirect storage.
/// The caller must exit on error because earlier assignments may have applied.
pub(super) fn load(dir: &Path) -> Result<Option<PathBuf>, String> {
    let path = dir.join(".env");
    let fail = |e: io::Error| {
        format!(
            "cannot load {path:?}: {e}. Use a regular file owned by the daemon user (chmod 600)."
        )
    };
    // Avoid creating a directory on a check-config run with no settings.
    if let Err(e) = path.symlink_metadata() {
        if e.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(fail(e));
    }
    ensure_private_dir(dir).map_err(fail)?;
    let Some(mut file) = open_secret(&path).map_err(fail)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(fail)?;
    let body = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let start = Cell::new(0);
    let reader = Lines {
        lines: body.split_inclusive(|&b| b == b'\n').enumerate(),
        pending: &[],
        start: &start,
    };
    for item in dotenvy::from_read_iter(reader) {
        // dotenvy's error includes the source text, which can contain a PIN.
        let invalid = || format!("invalid settings in {path:?} at line {}", start.get());
        let (key, value) = item.map_err(|_| invalid())?;
        if value.contains('\0') {
            return Err(invalid());
        }
        // The restart marker comes from the parent process only: a settings
        // file cannot unset the process settings that win over it.
        if key != "MENTISCHAT_DIR"
            && key != "MENTISCHAT_CLEARED_KEYS"
            && std::env::var_os(&key).is_none()
        {
            std::env::set_var(key, value);
        }
        start.set(0);
    }
    Ok(Some(path))
}

/// Give dotenvy's buffered reader at most one physical line per read so
/// read-ahead cannot advance the error location. Let dotenvy itself decide
/// when a quoted multiline assignment ends.
struct Lines<'a, I> {
    lines: I,
    pending: &'a [u8],
    start: &'a Cell<usize>,
}

impl<'a, I: Iterator<Item = (usize, &'a [u8])>> Read for Lines<'a, I> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            let Some((index, line)) = self.lines.next() else {
                return Ok(0);
            };
            if self.start.get() == 0 {
                let trimmed = line.trim_ascii_start();
                if !trimmed.is_empty() && !trimmed.starts_with(b"#") {
                    self.start.set(index + 1);
                }
            }
            self.pending = line;
        }
        self.pending.read(buf)
    }
}
