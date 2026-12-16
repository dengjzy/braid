use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
};

#[cfg(windows)]
mod windows;

const BEGIN: &[u8] = b"# BEGIN BRAID MANAGED";
const END: &[u8] = b"# END BRAID MANAGED";

/// Removes the managed entries when the running daemon stops.
pub struct HostsSync {
    path: Option<PathBuf>,
}

impl HostsSync {
    pub fn install<'a>(
        path: impl AsRef<Path>,
        entries: impl IntoIterator<Item = (&'a str, Ipv4Addr)>,
    ) -> io::Result<Self> {
        let path = fs::canonicalize(path)?;
        update_managed_hosts(&path, entries)?;
        Ok(Self { path: Some(path) })
    }

    pub fn remove(&mut self) -> io::Result<()> {
        if let Some(path) = &self.path {
            remove_managed_hosts(path)?;
            self.path = None;
        }
        Ok(())
    }
}

impl Drop for HostsSync {
    fn drop(&mut self) {
        if let Err(error) = self.remove() {
            tracing::warn!(%error, "failed to remove managed hosts entries");
        }
    }
}

pub fn update_managed_hosts<'a>(
    path: impl AsRef<Path>,
    entries: impl IntoIterator<Item = (&'a str, Ipv4Addr)>,
) -> io::Result<()> {
    let entries = entries.into_iter().collect::<BTreeMap<_, _>>();
    let mut block = Vec::new();
    if !entries.is_empty() {
        block.extend_from_slice(BEGIN);
        block.push(b'\n');
        for (name, ip) in entries {
            if !valid_host_label(name) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid hosts entry name {name:?}"),
                ));
            }
            writeln!(block, "{ip}\t{name}.braid.internal {name}")?;
        }
        block.extend_from_slice(END);
        block.push(b'\n');
    }
    replace_managed_block(path.as_ref(), &block)
}

/// Remove Braid's hosts entries during daemon shutdown or uninstall.
pub fn remove_managed_hosts(path: impl AsRef<Path>) -> io::Result<()> {
    match replace_managed_block(path.as_ref(), &[]) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn replace_managed_block(path: &Path, block: &[u8]) -> io::Result<()> {
    // Replace the file behind symlinks such as macOS /etc/hosts.
    let path = fs::canonicalize(path).map_err(|error| stage_error("locate hosts file", error))?;
    let original = fs::read(&path).map_err(|error| stage_error("read hosts file", error))?;
    let mut replacement = without_block(&original)?;
    if !block.is_empty() {
        if replacement.is_empty() || replacement.ends_with(b"\n") {
            replacement.extend_from_slice(block);
        } else {
            // Prepend if the original has no final newline so removal restores it byte for byte.
            let mut prefixed = block.to_vec();
            prefixed.extend_from_slice(&replacement);
            replacement = prefixed;
        }
    }
    if original != replacement {
        atomic_replace(&path, &replacement)?;
    }
    Ok(())
}

fn without_block(original: &[u8]) -> io::Result<Vec<u8>> {
    let mut unmanaged = Vec::with_capacity(original.len());
    let mut in_block = false;
    for line in original.split_inclusive(|&byte| byte == b'\n') {
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        let content = content.strip_suffix(b"\r").unwrap_or(content);
        match content {
            BEGIN if !in_block => in_block = true,
            END if in_block => in_block = false,
            BEGIN | END => return Err(invalid_markers()),
            _ if !in_block => unmanaged.extend_from_slice(line),
            _ => {}
        }
    }
    if in_block {
        return Err(invalid_markers());
    }
    Ok(unmanaged)
}

fn valid_host_label(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn invalid_markers() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "unbalanced Braid hosts block markers",
    )
}

fn atomic_replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "hosts file has no parent directory",
        )
    })?;
    let original = fs::metadata(path).map_err(|error| stage_error("read hosts metadata", error))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| stage_error("create staged hosts file", error))?;
    temp.write_all(bytes)
        .map_err(|error| stage_error("write staged hosts file", error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{fchown, MetadataExt};
        let created = temp.as_file().metadata()?;
        if original.uid() != created.uid() || original.gid() != created.gid() {
            fchown(temp.as_file(), Some(original.uid()), Some(original.gid()))?;
        }
    }
    temp.as_file()
        .set_permissions(original.permissions())
        .map_err(|error| stage_error("set staged hosts file permissions", error))?;
    temp.as_file()
        .sync_all()
        .map_err(|error| stage_error("flush staged hosts file", error))?;
    #[cfg(unix)]
    {
        temp.persist(path).map(|_| ()).map_err(|error| error.error)
    }
    #[cfg(windows)]
    windows::replace(path, temp)
}

fn stage_error(stage: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{stage}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_idempotently_and_removes_on_stop() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hosts");
        let original = b"127.0.0.1 localhost\n# user comment\n";
        fs::write(&path, original).unwrap();

        let nas = Ipv4Addr::new(10, 173, 0, 10);
        let mut hosts = HostsSync::install(&path, [("nas", nas)]).unwrap();
        let expected = [
            original.as_slice(),
            b"# BEGIN BRAID MANAGED\n10.173.0.10\tnas.braid.internal nas\n# END BRAID MANAGED\n",
        ]
        .concat();
        assert_eq!(fs::read(&path).unwrap(), expected);
        update_managed_hosts(&path, [("nas", nas)]).unwrap();
        assert_eq!(fs::read(&path).unwrap(), expected);
        update_managed_hosts(&path, [("laptop", Ipv4Addr::new(10, 173, 0, 20))]).unwrap();
        let current = fs::read_to_string(&path).unwrap();
        assert!(current.contains("laptop.braid.internal laptop"));
        assert!(!current.contains("nas.braid.internal"));
        hosts.remove().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn drop_restores_unterminated_and_non_utf8_hosts_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hosts");
        let original = b"# \xff\r\n127.0.0.1 localhost";
        fs::write(&path, original).unwrap();
        let hosts = HostsSync::install(&path, [("nas", Ipv4Addr::LOCALHOST)]).unwrap();
        drop(hosts);
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn unmatched_markers_do_not_delete_unmanaged_entries() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hosts");
        let original = b"# BEGIN BRAID MANAGED\n127.0.0.1 localhost\n";
        fs::write(&path, original).unwrap();
        assert_eq!(
            remove_managed_hosts(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}
