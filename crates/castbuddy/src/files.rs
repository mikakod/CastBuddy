//! Files that hold secrets (stream keys, share links, password hashes):
//! replaced in one step and readable by this user only.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Replace `path` with `contents`. The new version is written next to the old
/// one and renamed over it, so neither a crash nor a reader in the middle of
/// the write (MediaMTX watches its config file) ever sees half a file.
pub fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    // Follow a symlinked config instead of replacing the link.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let tmp = tmp_name(&target);
    let _ = std::fs::remove_file(&tmp);
    let written = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, private_mode(&target));
        let mut file = opts.open(&tmp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &target)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        // A file mounted on its own (`-v ./castbuddy.toml:/data/castbuddy.toml`)
        // cannot be renamed over; writing into it is the only way.
        return match target.is_file() {
            true => std::fs::write(&target, contents).map_err(|_| e),
            false => Err(e),
        };
    }
    Ok(())
}

/// Name `write_private` uses while writing `path`.
pub fn tmp_name(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Permissions for a secret file: the ones it has, unless they let everybody
/// on the machine in.
#[cfg(unix)]
fn private_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o777)
        .ok()
        .filter(|mode| mode & 0o007 == 0)
        .unwrap_or(0o600)
}

/// Close an existing secret file to other users. True = it was open before.
pub fn make_private(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o007 != 0);
        open && std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// Create a directory only this user can look into (no-op if it exists).
pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    let created =
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(path);
    #[cfg(not(unix))]
    let created = std::fs::create_dir(path);
    match created {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("castbuddy-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replaces_content_and_leaves_no_temp_file() {
        let dir = scratch("replace");
        let file = dir.join("castbuddy.toml");
        write_private(&file, "one").unwrap();
        write_private(&file, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn secrets_are_never_world_readable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        let file = dir.join("castbuddy.toml");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let set = |m| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(m)).unwrap();

        write_private(&file, "new").unwrap();
        assert_eq!(mode(&file), 0o600);
        // Written by an older version: closed on start and on every save.
        set(0o644);
        assert!(make_private(&file) && !make_private(&file));
        assert_eq!(mode(&file), 0o600);
        set(0o644);
        write_private(&file, "saved").unwrap();
        assert_eq!(mode(&file), 0o600);
        // A group the operator let in on purpose stays in.
        set(0o640);
        write_private(&file, "saved again").unwrap();
        assert_eq!(mode(&file), 0o640);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_stays_a_symlink() {
        let dir = scratch("link");
        let (real, link) = (dir.join("real.toml"), dir.join("castbuddy.toml"));
        std::fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_private(&link, "new").unwrap();
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
