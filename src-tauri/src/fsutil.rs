//! Shared filesystem helpers for the app's private config storage.
//!
//! Everything under the config dir can hold secrets (session passwords in
//! legacy files and backups) or terminal output (scrollback), so on unix:
//!
//! - every file the app writes is created with mode 0600 FROM THE START
//!   (OpenOptions mode; a stale temp file is removed first so the mode can
//!   never be inherited) — never chmod-after-write;
//! - private copies (backups) get 0600 regardless of the source's mode;
//! - the config dir itself is created 0700;
//! - `repair_private_perms` runs at startup and tightens the permissions
//!   of the files the app knows about (including *.bak and logs) without
//!   following symlinks and without touching unknown files.
//!
//! Windows behaviour is unchanged (no POSIX permission model there).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

/// Owner-read/write-only file mode (unix).
#[cfg(unix)]
pub const PRIVATE_FILE_MODE: u32 = 0o600;

/// Owner-only directory mode for the app config dir (unix).
#[cfg(unix)]
pub const PRIVATE_DIR_MODE: u32 = 0o700;

/// Sibling temp path: the full file name with ".tmp" appended (so
/// `sessions.json.bak` can never collide with `sessions.json`'s temp file).
fn tmp_path_for(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".tmp");
    PathBuf::from(s)
}

/// Open `path` for writing, creating it with mode 0600 FROM THE START
/// (unix). OpenOptions' mode only applies at creation, and a temp file
/// left by a crashed run would keep its old mode through truncate — so a
/// stale temp file is removed first and `create_new` guarantees the file
/// is always born private. (Single app instance + 0700 config dir make
/// the remove/create window safe.)
fn open_write_private(path: &Path) -> io::Result<fs::File> {
    let _ = fs::remove_file(path);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(PRIVATE_FILE_MODE);
    }
    opts.open(path)
}

/// Create `dir` (recursively) with mode 0700 on unix. An existing dir is
/// left as-is — `repair_private_perms` tightens it at startup.
pub fn ensure_dir_private(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        builder.mode(PRIVATE_DIR_MODE);
        builder.create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn ensure_parent_private(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) => ensure_dir_private(parent),
        None => Ok(()),
    }
}

/// Atomic write: temp file + rename (unchanged contract), but on unix the
/// temp file is born 0600 — private data is never world-readable, not even
/// for the instant between write and rename.
pub fn atomic_write_str(path: &Path, text: &str) -> io::Result<()> {
    ensure_parent_private(path)?;
    let tmp = tmp_path_for(path);
    {
        let mut f = open_write_private(&tmp)?;
        f.write_all(text.as_bytes())?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Private copy: `dst` receives the bytes of `src` born 0600 (unix),
/// regardless of the source file's permissions. Windows: plain fs::copy
/// (unchanged behaviour).
pub fn copy_private(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        ensure_parent_private(dst)?;
        let data = fs::read(src)?;
        let tmp = tmp_path_for(dst);
        {
            let mut f = open_write_private(&tmp)?;
            f.write_all(&data)?;
        }
        fs::rename(&tmp, dst)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::copy(src, dst).map(|_| ())
    }
}

/// Corrupt-file preservation copies: `sessions.json.corrupt-<unix>`. The
/// app creates them (sessions.rs, before a corrupt sessions.json is
/// replaced) and both startup repair and the backup cleanup (vault.rs)
/// recognise them, so one constant serves all three.
pub const CORRUPT_BAK_PREFIX: &str = "sessions.json.corrupt-";

/// Create `path` with `bytes`, born 0600 on unix, WITHOUT ever overwriting:
/// `create_new` fails when the path already exists — including as a symlink,
/// so a link is never followed and its target never written through. Used to
/// preserve corrupt config files before they are replaced; a failed write
/// removes the half-made file (created by this call, so only its own bytes)
/// and lets a retry start fresh.
pub fn write_private_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    ensure_parent_private(path)?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(PRIVATE_FILE_MODE);
    }
    let mut f = opts.open(path)?;
    if let Err(e) = f.write_all(bytes) {
        drop(f);
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Files the app owns in its config dir — the ONLY files startup repair
/// touches.
#[cfg(unix)]
const KNOWN_FILES: [&str; 8] = [
    "sessions.json",
    "settings.json",
    "workspace.json",
    "scrollback.json",
    "known_hosts.json",
    "sessions.json.bak",
    "rusticterm.log",
    "termix.log", // legacy log name, migrated from ~/.config/termix
];

/// Import backups: `sessions.import-bak-<unix>.json`.
#[cfg(unix)]
const IMPORT_BAK_PREFIX: &str = "sessions.import-bak-";
#[cfg(unix)]
const IMPORT_BAK_SUFFIX: &str = ".json";

#[cfg(unix)]
fn is_known_file(name: &str) -> bool {
    KNOWN_FILES.contains(&name)
        || (name.starts_with(IMPORT_BAK_PREFIX) && name.ends_with(IMPORT_BAK_SUFFIX))
        || name.starts_with(CORRUPT_BAK_PREFIX)
}

/// Startup repair: tighten the config dir to 0700 and
/// every file the app knows about to 0600 — including backups and logs.
/// Symlinks are never followed (`symlink_metadata` reports links as
/// neither dir nor file, so they are skipped entirely — neither the link
/// nor its target is chmod'd) and unknown files are never touched.
/// Best-effort: errors are ignored so a read-only dir can never brick
/// startup.
pub fn repair_private_perms(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(md) = fs::symlink_metadata(dir) {
            if md.is_dir() {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(PRIVATE_DIR_MODE));
            }
        }
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_known_file(name) {
                continue;
            }
            if let Ok(md) = fs::symlink_metadata(&path) {
                if md.is_file() {
                    let _ =
                        fs::set_permissions(&path, fs::Permissions::from_mode(PRIVATE_FILE_MODE));
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

// --- test helpers (unix only) -------------------------------------------

/// Test-only: the permission bits of `path` (follows symlinks — call it on
/// the real file, never on a link).
#[cfg(all(test, unix))]
pub(crate) fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Test-only: force `path` to `mode` (simulates legacy/script-seeded files).
#[cfg(all(test, unix))]
pub(crate) fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn atomic_write_gives_every_file_0600_from_the_start() {
        // The shared writer must make EVERY config file 0600
        // on unix — not just the three names the old per-module helper
        // chmod'd after the fact. "custom.json" stands in for any file the
        // app writes through the shared path.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("custom.json");
        atomic_write_str(&path, "{\"a\":1}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\":1}");
        #[cfg(unix)]
        assert_eq!(file_mode(&path), 0o600, "file must be born 0600");
    }

    #[test]
    fn atomic_write_does_not_inherit_stale_tmp_mode() {
        // A temp file left by a crashed run keeps its old mode through
        // truncate+write; the writer must remove it first so the file is
        // ALWAYS born 0600 (OpenOptions mode only applies at creation).
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("custom.json");
        let tmp = dir.path().join("custom.json.tmp");
        fs::write(&tmp, "stale").unwrap();
        #[cfg(unix)]
        set_mode(&tmp, 0o644);
        atomic_write_str(&path, "fresh").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "fresh");
        #[cfg(unix)]
        assert_eq!(file_mode(&path), 0o600);
    }

    #[test]
    fn copy_private_ignores_source_permissions() {
        // Backups are 0600 no matter what the source is.
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("sessions.json");
        let dst = dir.path().join("sessions.json.bak");
        fs::write(&src, b"secret").unwrap();
        #[cfg(unix)]
        set_mode(&src, 0o644);
        copy_private(&src, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"secret");
        #[cfg(unix)]
        assert_eq!(file_mode(&dst), 0o600);
    }

    #[test]
    fn ensure_dir_private_creates_0700() {
        // The app config dir is owner-only from creation.
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("rusticterm");
        ensure_dir_private(&sub).unwrap();
        assert!(sub.is_dir());
        #[cfg(unix)]
        assert_eq!(file_mode(&sub), 0o700);
    }

    #[test]
    #[cfg(unix)]
    fn repair_fixes_known_files_and_dir() {
        // An existing install (dir 0755, files 0644 — the
        // observed state on this host) is tightened at startup, including
        // backups and logs.
        let dir = TempDir::new().unwrap();
        let base = dir.path();
        set_mode(base, 0o755);
        let names = [
            "sessions.json",
            "settings.json",
            "workspace.json",
            "scrollback.json",
            "known_hosts.json",
            "sessions.json.bak",
            "sessions.import-bak-131415.json",
            "rusticterm.log",
            "termix.log",
        ];
        for n in names {
            fs::write(base.join(n), b"x").unwrap();
            set_mode(&base.join(n), 0o644);
        }
        repair_private_perms(base);
        assert_eq!(file_mode(base), 0o700, "config dir must be 0700");
        for n in names {
            assert_eq!(file_mode(&base.join(n)), 0o600, "{n} must be 0600");
        }
    }

    #[test]
    #[cfg(unix)]
    fn repair_never_follows_symlinks() {
        // A symlink named like a known file must be skipped entirely:
        // neither the link nor its target is chmod'd.
        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("secret.json");
        fs::write(&target, b"keep").unwrap();
        set_mode(&target, 0o644);
        let link = dir.path().join("sessions.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        repair_private_perms(dir.path());

        assert!(
            link.symlink_metadata().unwrap().file_type().is_symlink(),
            "the link itself must survive"
        );
        assert_eq!(
            file_mode(&target),
            0o644,
            "symlink target must not be touched"
        );
    }

    #[test]
    #[cfg(unix)]
    fn repair_leaves_unknown_files_alone() {
        // Only the known
        // names (and the import-bak pattern) are tightened.
        let dir = TempDir::new().unwrap();
        let unknown = [
            "other.txt",
            "notes.log",
            "sessions.json.old",
            "sessions.import-bak-x.txt",
        ];
        for n in unknown {
            fs::write(dir.path().join(n), b"x").unwrap();
            set_mode(&dir.path().join(n), 0o644);
        }
        repair_private_perms(dir.path());
        for n in unknown {
            assert_eq!(
                file_mode(&dir.path().join(n)),
                0o644,
                "{n} must stay untouched"
            );
        }
    }

    #[test]
    fn write_private_new_never_overwrites() {
        // The preservation copy must never clobber an
        // existing file — create_new fails and the bytes stay untouched.
        let dir = TempDir::new().unwrap();
        let dst = dir.path().join("sessions.json.corrupt-1");
        fs::write(&dst, b"existing").unwrap();
        assert!(write_private_new(&dst, b"fresh").is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"existing");
    }

    #[test]
    #[cfg(unix)]
    fn write_private_new_never_follows_symlinks() {
        // A symlink at the target name must fail the create (O_EXCL sees
        // the link itself) — the link survives and its target is untouched.
        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("secret");
        fs::write(&target, b"keep").unwrap();
        let link = dir.path().join("sessions.json.corrupt-2");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(write_private_new(&link, b"fresh").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    }

    #[test]
    fn write_private_new_is_private_from_creation() {
        let dir = TempDir::new().unwrap();
        let dst = dir.path().join("sessions.json.corrupt-3");
        write_private_new(&dst, b"bytes").unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"bytes");
        #[cfg(unix)]
        assert_eq!(file_mode(&dst), 0o600, "the copy must be born 0600");
    }

    #[test]
    #[cfg(unix)]
    fn repair_tightens_corrupt_copy_files() {
        // Sessions.json.corrupt-* (the preserved corrupt
        // sessions.json) joins the known-file list so startup repair
        // tightens them like every other app file; look-alikes that do not
        // match the pattern stay unknown and untouched.
        let dir = TempDir::new().unwrap();
        let base = dir.path();
        let known = [
            "sessions.json.corrupt-131415",
            "sessions.json.corrupt-9999999999",
        ];
        let unknown = ["sessions.json.corruptx", "sessions.json.old"];
        for n in known.iter().chain(unknown.iter()) {
            fs::write(base.join(n), b"x").unwrap();
            set_mode(&base.join(n), 0o644);
        }
        repair_private_perms(base);
        for n in known {
            assert_eq!(file_mode(&base.join(n)), 0o600, "{n} must be 0600");
        }
        for n in unknown {
            assert_eq!(file_mode(&base.join(n)), 0o644, "{n} must stay untouched");
        }
    }
}
