//! One-time carry-over from Termix, the name this app had up to 0.5.0.
//!
//! Files are copied, never moved, so the old installation keeps working.
//! Passwords in the OS keyring are handled by `vault::load_password`, which
//! falls back to the old service name.

use std::fs;
use std::path::Path;

/// Directory name used by Termix, next to ours in the OS config directory.
const OLD_DIR: &str = "termix";

/// Only files this app wrote itself. An unrelated project called Termix may
/// share the directory name, so nothing else in there is touched.
const FILES: [&str; 5] = [
    "sessions.json",
    "settings.json",
    "workspace.json",
    "known_hosts.json",
    "scrollback.json",
];

/// Copy the old data into `new_dir`. Does nothing when `new_dir` already has
/// a sessions file or there is no old one. Returns the number of files copied.
pub fn migrate_config_dir(new_dir: &Path) -> usize {
    let Some(old_dir) = new_dir.parent().map(|p| p.join(OLD_DIR)) else {
        return 0;
    };
    if new_dir.join("sessions.json").exists() || !old_dir.join("sessions.json").is_file() {
        return 0;
    }
    if fs::create_dir_all(new_dir).is_err() {
        return 0;
    }
    let mut copied = 0;
    for name in FILES {
        let (src, dst) = (old_dir.join(name), new_dir.join(name));
        if src.is_file() && !dst.exists() && fs::copy(&src, &dst).is_ok() {
            restrict(&dst);
            copied += 1;
        }
    }
    copied
}

/// Owner-only access. On Windows the per-user profile ACL already does this.
pub fn restrict(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_known_files_once_and_keeps_the_old_ones() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(OLD_DIR);
        let new = root.path().join("rusticterm");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("sessions.json"), "old").unwrap();
        fs::write(old.join("known_hosts.json"), "hosts").unwrap();
        fs::write(old.join("sessions.json.bak"), "secret").unwrap();

        assert_eq!(migrate_config_dir(&new), 2);
        assert_eq!(
            fs::read_to_string(new.join("sessions.json")).unwrap(),
            "old"
        );
        assert!(old.join("sessions.json").exists());
        assert!(!new.join("sessions.json.bak").exists());

        fs::write(new.join("sessions.json"), "new").unwrap();
        assert_eq!(migrate_config_dir(&new), 0);
        assert_eq!(
            fs::read_to_string(new.join("sessions.json")).unwrap(),
            "new"
        );
    }

    #[test]
    fn no_old_installation_is_a_noop() {
        let root = tempfile::tempdir().unwrap();
        let new = root.path().join("rusticterm");
        assert_eq!(migrate_config_dir(&new), 0);
        assert!(!new.exists());
    }

    #[cfg(unix)]
    #[test]
    fn copies_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(OLD_DIR);
        let new = root.path().join("rusticterm");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("sessions.json"), "x").unwrap();
        migrate_config_dir(&new);
        let mode = fs::metadata(new.join("sessions.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
