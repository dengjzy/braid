//! A best-effort socket binding hint, never evidence of network membership.
use rand::{rngs::OsRng, RngCore};
use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

const FILE: &str = "udp.port";
const TAG: &[u8; 3] = b"ZP\x01";

fn path(dir: &Path) -> Option<PathBuf> {
    if !dir.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let path = dir.join(FILE);
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    return None;
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        _ => return None,
    }
    Some(path)
}

pub(super) fn read(dir: &Path) -> Option<u16> {
    let mut options = OpenOptions::new();
    options.read(true);
    // O_NOFOLLOW | O_NONBLOCK on supported Unix targets. A replaced
    // entry must not redirect the read or block startup on a FIFO.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let nofollow = if cfg!(any(target_arch = "arm", target_arch = "aarch64")) {
            0x8000
        } else {
            0x20000
        };
        options.custom_flags(nofollow | 0x800);
    }
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x100 | 0x4);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut file = options.open(path(dir)?).ok()?;
    let meta = file.metadata().ok()?;
    let mut bytes = [0; 5];
    if !meta.is_file() || meta.len() != bytes.len() as u64 {
        return None;
    }
    file.read_exact(&mut bytes).ok()?;
    let port = u16::from_be_bytes([bytes[3], bytes[4]]);
    (&bytes[..3] == TAG && port >= 1024).then_some(port)
}

pub(super) fn save(dir: &Path, port: u16) {
    if port < 1024 {
        return;
    }
    let Some(dest) = path(dir) else { return };
    let mut nonce = [0; 12];
    if OsRng.try_fill_bytes(&mut nonce).is_err() {
        return;
    }
    let temp = dir.join(format!(".{FILE}.{}.tmp", hex::encode(nonce)));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let Ok(mut file) = options.open(&temp) else {
        return;
    };
    let written = file
        .write_all(TAG)
        .and_then(|_| file.write_all(&port.to_be_bytes()));
    drop(file);
    if written.is_err() || fs::rename(&temp, dest).is_err() {
        let _ = fs::remove_file(temp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_only_contains_the_last_nonprivileged_port() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        assert_eq!(read(dir), None);
        save(dir, 1024);
        assert_eq!(read(dir), Some(1024));
        save(dir, 65535);
        save(dir, 0);
        save(dir, 1023);
        assert_eq!(read(dir), Some(65535));
        assert_eq!(fs::read(dir.join(FILE)).unwrap(), b"ZP\x01\xff\xff");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = dir.join(FILE).metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn invalid_or_unavailable_hints_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let hint = dir.path().join(FILE);
        for bytes in [
            b"ZP\x01".as_slice(),
            b"ZP\x01\x03\xff",
            b"ZP\x02\x04\x00",
            b"ZP\x01\x04\x00x",
        ] {
            fs::write(&hint, bytes).unwrap();
            assert_eq!(read(dir.path()), None);
        }
        fs::remove_file(&hint).unwrap();
        fs::create_dir(&hint).unwrap();
        save(dir.path(), 12345);
        assert_eq!(read(dir.path()), None);
        assert!(hint.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn links_do_not_redirect_reads_or_writes() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        save(target.path(), 12345);
        let hint = dir.path().join(FILE);
        symlink(target.path().join(FILE), &hint).unwrap();
        let alias = dir.path().join("alias");
        symlink(target.path(), &alias).unwrap();
        for path in [dir.path(), alias.as_path()] {
            assert_eq!(read(path), None);
            save(path, 54321);
        }
        assert!(hint.is_symlink());
        assert_eq!(read(target.path()), Some(12345));
    }
}
