//! Files that hold secrets (stream keys, share links, password hashes):
//! replaced in one step and readable by this user only.

use std::io::{Read, Seek, Write};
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
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut file = opts.open(&tmp)?;
        #[cfg(unix)]
        inherit_access(&file, &target)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &target)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        // A file mounted on its own (`-v ./castbuddy.toml:/data/castbuddy.toml`)
        // cannot be renamed over, and on a full disk there is no room for a
        // second one. Writing into it is the only way then.
        return match target.is_file() {
            true => overwrite(&target, contents.as_bytes()),
            false => Err(e),
        };
    }
    Ok(())
}

/// Write into the file itself. If the disk is full half way through, the old
/// contents come back - there is room for them, they were there before.
fn overwrite(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let mut old = Vec::new();
    file.read_to_end(&mut old)?;
    let mut put = |contents: &[u8]| {
        file.rewind()?;
        file.write_all(contents)?;
        file.set_len(contents.len() as u64)?;
        file.sync_all()
    };
    put(contents).inspect_err(|_| {
        let _ = put(&old);
    })
}

/// Name `write_private` uses while writing `path`.
pub fn tmp_name(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Hand a new secret file to the owner and group of the one it replaces, and
/// let the same people in - unless that was everybody on the machine. Where
/// the system does not allow it, the file stays readable by this user only.
#[cfg(unix)]
fn inherit_access(new: &std::fs::File, old: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{fchown, MetadataExt, PermissionsExt};
    let Ok(was) = std::fs::metadata(old) else {
        return Ok(()); // there is none yet
    };
    let _ = fchown(new, None, Some(was.gid()));
    let _ = fchown(new, Some(was.uid()), None);
    let mode = was.mode() & 0o777;
    if mode & 0o007 == 0 && new.metadata()?.gid() == was.gid() {
        new.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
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

    #[test]
    fn a_file_that_cannot_be_replaced_is_written_into() {
        let dir = scratch("in-place");
        let file = dir.join("castbuddy.toml");
        std::fs::write(&file, "old").unwrap();
        // In the way of the new version.
        std::fs::create_dir(tmp_name(&file)).unwrap();
        for contents in ["a longer text", "short"] {
            write_private(&file, contents).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), contents);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_full_disk_does_not_cost_the_old_version() {
        const FILE: &str = "CASTBUDDY_TEST_FULL_DISK";
        if let Some(file) = std::env::var_os(FILE) {
            // The part below started this one.
            assert!(write_private(file.as_ref(), &"new ".repeat(1000)).is_err());
            write_private(file.as_ref(), "a small change").unwrap();
            assert!(write_private(file.as_ref(), &"new ".repeat(1000)).is_err());
            return;
        }
        let dir = scratch("full");
        let file = dir.join("castbuddy.toml");
        std::fs::write(&file, "old").unwrap();
        // Files that cannot grow beyond a few hundred bytes are as good as a
        // full disk: part of the new version gets written, then it fails.
        let child = std::process::Command::new("sh")
            .args(["-c", "trap '' XFSZ; ulimit -f 1; exec \"$0\" \"$@\""])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "files::tests::a_full_disk_does_not_cost_the_old_version",
            ])
            .env(FILE, &file)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && said.contains("1 passed"),
            "{said}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a small change");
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
        // ... and it stays that group, also if root is the one who saves.
        use std::os::unix::fs::{chown, MetadataExt};
        if chown(&file, Some(4321), Some(1234)).is_ok() {
            write_private(&file, "saved by root").unwrap();
            let meta = std::fs::metadata(&file).unwrap();
            assert_eq!((meta.uid(), meta.gid(), mode(&file)), (4321, 1234, 0o640));
        }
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
