//! Each adapter serves a single private local directory. Never replace a
//! directory or delete an operator's files, even after interrupted setup.
use super::*;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use tokio::time::sleep;

pub(super) fn init(dir: &Path) -> io::Result<()> {
    let mut key = [0u8; 32];
    aws_lc_rs::rand::fill(&mut key).map_err(|_| io::Error::other("randomness unavailable"))?;
    let owner: String = key.iter().map(|b| format!("{b:02x}")).collect();
    fs::DirBuilder::new().mode(0o700).create(dir)?;
    invite::write(dir, "owner", owner.as_bytes())?;
    let parent = dir.parent().filter(|p| !p.as_os_str().is_empty());
    fs::File::open(parent.unwrap_or(Path::new(".")))?.sync_all()
}

fn unused_marker(dir: &Path) -> bool {
    matches!(fs::symlink_metadata(dir.join("retired")), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

pub(super) struct Lease {
    path: PathBuf,
    directory: fs::File,
}

impl Lease {
    pub(super) fn acquire(path: &Path) -> io::Result<Self> {
        private_file(path, true)?;
        let directory = fs::File::open(path)?;
        directory
            .try_lock()
            .map_err(|_| io::Error::other("mailbox directory busy or locking unavailable"))?;
        if !unused_marker(path) {
            return Err(io::Error::other("mailbox retired or marker unreadable"));
        }
        Ok(Self {
            path: path.into(),
            directory,
        })
    }

    fn current(&self) -> io::Result<bool> {
        let original = self.directory.metadata()?;
        let now = fs::symlink_metadata(&self.path)?;
        Ok(now.is_dir()
            && now.permissions().mode() & 0o077 == 0
            && (original.dev(), original.ino()) == (now.dev(), now.ino())
            && unused_marker(&self.path))
    }

    pub(super) async fn until_retired(&self) {
        while self.current().unwrap_or(false) {
            sleep(Duration::from_millis(250)).await;
        }
    }
}

pub(super) async fn retire(dir: &Path) -> io::Result<()> {
    private_file(dir, true)?;
    let directory = fs::File::open(dir)?;
    if unused_marker(dir) {
        // Refuse unrelated directories. Accept either the one-use setup file
        // or a provisioned pair, including a manually exported mailbox.
        if credential(&dir.join("owner")).is_err() {
            load(dir, PathBuf::new(), 1, None, None)
                .map_err(|_| io::Error::other("expected an invitation or provisioned mailbox"))?;
        }
        invite::write(dir, "retired", &[])?;
    } else {
        private_file(&dir.join("retired"), false)?;
    }
    directory.sync_all()?;
    // A running adapter notices the marker and drops its listener. Never
    // delete the marker on timeout: an operator can check retirement again.
    for _ in 0..40 {
        match directory.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) => sleep(Duration::from_millis(50)).await,
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    Err(io::Error::other(
        "marked retired; stop the adapter and verify retirement again",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exclusive_setup_and_retirement() -> io::Result<()> {
        let root = env::temp_dir().join(format!("oq-lifecycle-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        assert!(retire(&root).await.is_err());
        assert!(unused_marker(&root));
        let dir = root.join("phone");
        init(&dir)?;
        let owner = credential(&dir.join("owner"))?;
        assert!(init(&dir).is_err());
        assert!(owner == credential(&dir.join("owner"))?);
        let lease = Lease::acquire(&dir)?;
        assert!(Lease::acquire(&dir).is_err());
        let stop = tokio::spawn(async move { lease.until_retired().await });
        retire(&dir).await?;
        stop.await?;
        assert!(Lease::acquire(&dir).is_err());
        retire(&dir).await?;
        assert!(owner == credential(&dir.join("owner"))?);
        fs::remove_file(dir.join("owner"))?;
        retire(&dir).await?;
        assert!(Lease::acquire(&dir).is_err());
        fs::remove_dir_all(root)
    }

    #[tokio::test]
    async fn exported_pair_requires_regular_pins_before_retirement() -> io::Result<()> {
        let dir = env::temp_dir().join(format!("oq-manual-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        invite::write(&dir, "token", &[b'a'; 64])?;
        invite::write(&dir, "client.pub", &[1; 1952])?;
        invite::write(&dir, "other", &[2; 1952])?;
        std::os::unix::fs::symlink("other", dir.join("hub.pub"))?;
        assert!(retire(&dir).await.is_err());
        assert!(unused_marker(&dir));
        fs::rename(dir.join("other"), dir.join("hub.pub"))?;
        retire(&dir).await?;
        assert!(Lease::acquire(&dir).is_err());
        fs::remove_dir_all(dir)
    }

    #[test]
    fn directory_replacement_or_symlink_is_not_a_live_lease() -> io::Result<()> {
        let root = env::temp_dir().join(format!("oq-replaced-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let dir = root.join("phone");
        init(&dir)?;
        let lease = Lease::acquire(&dir)?;
        fs::rename(&dir, root.join("old"))?;
        init(&dir)?;
        assert!(!lease.current()?);
        std::os::unix::fs::symlink("missing", dir.join("retired"))?;
        assert!(Lease::acquire(&dir).is_err());
        fs::remove_dir_all(root)
    }
}
