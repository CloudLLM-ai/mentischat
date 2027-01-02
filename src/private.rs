//! Owner-only storage: the checks the daemon makes before it trusts a path
//! under its data folder.
//!
//! The operator's seed is the daemon's identity and administrator authority,
//! so reading it from a folder or file another account could have written or
//! read would hand that authority to anyone who can reach the folder. Every
//! function here is a precondition the daemon establishes *before* it reads
//! or creates a secret: the folder is a real directory (not a link) owned by
//! the daemon's own user and mode `0700`; a secret file is a regular file
//! owned by that user with no group or other access; a file is written
//! through a temporary file made exclusively with mode `0600`, never through
//! a leftover one that may be permissive or a link.
//!
//! The daemon's own user id is learnt without `unsafe` or a platform call, by
//! asking the kernel who owns a file it just created: that is the effective
//! user id, which is the one that matters for what the process can read and
//! write. It does not change while the process runs, so it is learnt once.
//!
//! # Limits
//!
//! The checks cover the data folder and the files in it. They do not pin the
//! folders *above* it: a parent another account can rename or replace can
//! swap the whole data folder for another one between two steps. Keep the
//! data folder under a parent only you (and root) can write to; the default,
//! under your home folder, is. Files are opened and then checked on the open
//! handle (`open_secret`), so a link swapped in after the check is not read.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// The user id of this process, once a probe has learnt it.
static OWN_UID: OnceLock<u32> = OnceLock::new();

/// The user id of this process, probing in `dir` only if none has yet.
///
/// # Errors
///
/// As [`probe_uid`].
fn own_uid(dir: &Path) -> io::Result<u32> {
    match OWN_UID.get() {
        Some(&uid) => Ok(uid),
        None => probe_uid(dir),
    }
}

/// The owner of a file this process has just created in `dir`. Every probe has
/// its own name, so threads probing one folder leave each other's alone.
///
/// # Errors
///
/// The error from creating the probe file in `dir`, which is also the answer
/// to "may this user write here at all".
fn probe_uid(dir: &Path) -> io::Result<u32> {
    static PROBES: AtomicU64 = AtomicU64::new(0);
    let probe = dir.join(format!(
        ".mentischat-owner-probe-{}-{}",
        std::process::id(),
        PROBES.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_file(&probe);
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&probe)?;
    let uid = file.metadata()?.uid();
    drop(file);
    let _ = fs::remove_file(&probe);
    // Only the first is kept, for `own_uid`: a volume may map owners its own
    // way, so the caller gets what this folder showed.
    let _ = OWN_UID.set(uid);
    Ok(uid)
}

fn unsafe_path(path: &Path, why: &str, fix: &str) -> io::Error {
    // `{:?}` escapes control characters, so a path cannot rewrite the line.
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{path:?}: {why}; {fix}"),
    )
}

/// `path` single-quoted for a POSIX shell, for a command the error text
/// suggests the user paste.
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// Make `dir` the private folder the daemon keeps its secrets in: created
/// (with its parents) mode `0700` when missing, and when it exists a real
/// directory, not a symbolic link, owned by this process's user, whose mode is
/// then set to `0700`. Call this before reading anything from the folder.
///
/// # Errors
///
/// [`io::ErrorKind::PermissionDenied`] naming the path and the fix when the
/// path is a link, is not a directory, or belongs to another user; any other
/// I/O error from creating or changing it.
///
/// # Examples
///
/// ```
/// use std::os::unix::fs::PermissionsExt;
/// let dir = std::env::temp_dir().join(format!("mentischat_private_doc_{}", std::process::id()));
/// std::fs::create_dir_all(&dir).unwrap();
/// std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
/// mentischat::private::ensure_private_dir(&dir).unwrap();
/// let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
/// assert_eq!(mode & 0o777, 0o700);
/// std::fs::remove_dir(&dir).unwrap();
/// ```
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    // `link/` resolves through the link, which would defeat the link check.
    let text = dir.as_os_str().as_encoded_bytes();
    if text.len() > 1 && text.ends_with(b"/") {
        return Err(unsafe_path(
            dir,
            "the data folder is written with a trailing slash",
            "remove the trailing slash from MENTISCHAT_DIR",
        ));
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(unsafe_path(
                dir,
                "the data folder is a symbolic link",
                "point MENTISCHAT_DIR at the real folder",
            ))
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(unsafe_path(
                dir,
                "the data folder is not a directory",
                "remove it or point MENTISCHAT_DIR elsewhere",
            ))
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        Err(e) => return Err(e),
    }
    let meta = fs::symlink_metadata(dir)?;
    // Probed every time: a folder that cannot be written is refused.
    if meta.uid() != probe_uid(dir)? {
        return Err(unsafe_path(
            dir,
            "the data folder belongs to another user",
            "the daemon keeps its keys there: use a folder you own (chown it, or set MENTISCHAT_DIR)",
        ));
    }
    if meta.permissions().mode() & 0o777 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Refuse the secret file at `path` unless it is a regular file (not a link)
/// owned by this process's user with no group or other access. A missing file
/// is fine: the caller creates it. The error says how to fix it.
///
/// # Errors
///
/// [`io::ErrorKind::PermissionDenied`] when the file is a link, is not a
/// regular file, belongs to another user, or is readable or writable by
/// others (`chmod 600` it, or replace it as the README describes).
///
/// # Examples
///
/// ```
/// use std::os::unix::fs::PermissionsExt;
/// let dir = std::env::temp_dir().join(format!("mentischat_secret_doc_{}", std::process::id()));
/// mentischat::private::ensure_private_dir(&dir).unwrap();
/// let file = dir.join("seed");
/// std::fs::write(&file, "x").unwrap();
/// std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
/// assert!(mentischat::private::check_secret_file(&file).is_err());
/// std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
/// assert!(mentischat::private::check_secret_file(&file).is_ok());
/// std::fs::remove_dir_all(&dir).unwrap();
/// ```
pub fn check_secret_file(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    check_secret_meta(path, &meta)
}

/// The file checks of [`check_secret_file`] on metadata already read.
fn check_secret_meta(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    if !meta.file_type().is_file() {
        return Err(unsafe_path(
            path,
            "it is not a regular file (a link or a special file)",
            "replace it with a regular file",
        ));
    }
    let own = match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => own_uid(parent)?,
        None => own_uid(Path::new("."))?,
    };
    if meta.uid() != own {
        return Err(unsafe_path(
            path,
            "it belongs to another user",
            "the daemon keys must be owned by the user that runs it",
        ));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(unsafe_path(
            path,
            &format!(
                "its mode is {:o}, so other accounts could read or change it",
                meta.permissions().mode() & 0o777
            ),
            &format!("run `chmod 600 {}` and start again", shell_quote(path)),
        ));
    }
    Ok(())
}

/// Open the secret file at `path` for reading and check the file that was
/// opened, not the name: `Ok(None)` when it is missing; an error when it is a
/// link (not followed), not a regular file, owned by another user, or open to
/// group or other. The check runs on the open handle, so the file cannot be
/// swapped for a link between the check and the read.
///
/// # Errors
///
/// As [`check_secret_file`].
///
/// # Examples
///
/// ```
/// use std::io::Read;
/// use std::os::unix::fs::PermissionsExt;
/// let dir = std::env::temp_dir().join(format!("mentischat_open_doc_{}", std::process::id()));
/// mentischat::private::ensure_private_dir(&dir).unwrap();
/// let file = dir.join("seed");
/// std::fs::write(&file, "x").unwrap();
/// std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
/// let mut text = String::new();
/// mentischat::private::open_secret(&file).unwrap().unwrap().read_to_string(&mut text).unwrap();
/// assert_eq!(text, "x");
/// assert!(mentischat::private::open_secret(&dir.join("absent")).unwrap().is_none());
/// std::fs::remove_dir_all(&dir).unwrap();
/// ```
pub fn open_secret(path: &Path) -> io::Result<Option<fs::File>> {
    // Refuse a link before opening (std cannot ask the kernel not to follow
    // one without a platform constant), then check the handle's own identity
    // against what the name was a moment ago.
    let named = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    check_secret_meta(path, &named)?;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let opened = file.metadata()?;
    if (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
        return Err(unsafe_path(
            path,
            "the file changed while it was being opened",
            "stop whatever is replacing it and start again",
        ));
    }
    check_secret_meta(path, &opened)?;
    Ok(Some(file))
}

/// Create `tmp` as a new file with mode `0600` that nothing else has open: a
/// leftover with that name (permissive, or a link) is removed first and never
/// written through, and the creation fails rather than reuse anything that
/// appears in between.
///
/// # Errors
///
/// The I/O error from removing the leftover or creating the file.
///
/// # Examples
///
/// ```
/// use std::os::unix::fs::PermissionsExt;
/// let dir = std::env::temp_dir().join(format!("mentischat_tmp_doc_{}", std::process::id()));
/// mentischat::private::ensure_private_dir(&dir).unwrap();
/// let tmp = dir.join("seed.tmp");
/// std::fs::write(&tmp, "stale").unwrap();
/// std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o666)).unwrap();
/// let file = mentischat::private::create_private_tmp(&tmp).unwrap();
/// assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
/// assert_eq!(std::fs::read(&tmp).unwrap(), b"");
/// std::fs::remove_dir_all(&dir).unwrap();
/// ```
pub fn create_private_tmp(tmp: &Path) -> io::Result<fs::File> {
    match fs::remove_file(tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)
}

/// Write `bytes` to `path` through [`create_private_tmp`], sync, and rename
/// over `path`: the file is mode `0600` from its first byte.
///
/// # Errors
///
/// The I/O error from any step; `path` is unchanged then.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (tmp, mut file) = create_unique_tmp(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    let done = written.and_then(|()| fs::rename(&tmp, path));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// A new, exclusively created `0600` temporary file beside `path`, under a
/// name no other process or earlier attempt shares (`.<file>.tmp.<pid>.<n>`),
/// so nothing planted under a predictable name is reused or written through.
/// Returns its path and the open file.
///
/// # Errors
///
/// The I/O error from creating it; a name that already exists is skipped.
pub fn create_unique_tmp(path: &Path) -> io::Result<(std::path::PathBuf, fs::File)> {
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut last = io::Error::other("no temporary name was free");
    for attempt in 0u32..16 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = path.with_file_name(format!(
            ".{file_name}.tmp.{}.{nanos}.{attempt}",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}
