//! Linux advisory locks on host-provisioned private local files.
//! No model-controlled paths, lease timeouts or automatic replay.
use std::{
    collections::HashMap,
    fs::{self, File, Metadata, TryLockError},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use toma_core::{Error, Result};
use toma_runtime::InstanceQuota;

const MAX_SLOTS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity(u64, u64);

fn identity(meta: &Metadata) -> Identity {
    Identity(meta.dev(), meta.ino())
}

fn directory(path: &Path) -> Result<Identity> {
    let meta = fs::symlink_metadata(path).map_err(|_| Error::Unavailable)?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 {
        return Err(Error::Denied);
    }
    Ok(identity(&meta))
}

fn open_slot(path: &Path) -> Result<(File, Identity)> {
    let before = fs::symlink_metadata(path).map_err(|_| Error::Unavailable)?;
    if !before.is_file() || before.nlink() != 1 || before.mode() & 0o077 != 0 {
        return Err(Error::Denied);
    }
    let file = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| Error::Unavailable)?;
    let after = file.metadata().map_err(|_| Error::Unavailable)?;
    if !after.is_file()
        || after.nlink() != 1
        || after.mode() & 0o077 != 0
        || identity(&before) != identity(&after)
    {
        return Err(Error::Denied);
    }
    Ok((file, identity(&after)))
}

struct Slots {
    path: PathBuf,
    directory: Identity,
    files: Vec<Identity>,
}

/// One private directory for each authenticated tenant, with one empty
/// regular file named 0, 1, ... per slot. All participating processes must
/// use the same stable local directory. Never rotate files while in use.
#[derive(Default)]
pub struct LinuxInstanceQuota {
    tenants: HashMap<String, Slots>,
}

impl LinuxInstanceQuota {
    /// Validate the host-provided layout once, before accepting any instances.
    pub fn bind(mut self, tenant: &str, path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if tenant.trim().is_empty() || !path.is_absolute() || self.tenants.contains_key(tenant) {
            return Err(Error::InvalidInput);
        }
        let dir = directory(path)?;
        if self.tenants.values().any(|slots| slots.directory == dir) {
            return Err(Error::InvalidInput);
        }
        let count = fs::read_dir(path)
            .map_err(|_| Error::Unavailable)?
            .take(MAX_SLOTS + 1)
            .try_fold(0usize, |n, entry| entry.map(|_| n + 1))
            .map_err(|_| Error::Unavailable)?;
        if !(1..=MAX_SLOTS).contains(&count) {
            return Err(Error::InvalidInput);
        }
        let mut files = Vec::with_capacity(count);
        for index in 0..count {
            let (_, file) = open_slot(&path.join(index.to_string()))?;
            if files.contains(&file) {
                return Err(Error::InvalidInput);
            }
            files.push(file);
        }
        self.tenants.insert(
            tenant.to_owned(),
            Slots {
                path: path.to_owned(),
                directory: dir,
                files,
            },
        );
        Ok(self)
    }
}

// Explicit unlock on normal drop also releases the lock when another thread
// is forking a child with a temporary duplicate of the open file description.
// Process termination releases it on last close without running this destructor.
struct Permit(File);
impl Drop for Permit {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl InstanceQuota for LinuxInstanceQuota {
    fn try_acquire(&self, tenant: &str) -> Result<Box<dyn Send + Sync>> {
        let slots = self.tenants.get(tenant).ok_or(Error::Denied)?;
        if directory(&slots.path)? != slots.directory {
            return Err(Error::Unavailable);
        }
        for (index, original) in slots.files.iter().enumerate() {
            let (file, current) = open_slot(&slots.path.join(index.to_string()))?;
            if current != *original {
                return Err(Error::Unavailable);
            }
            match file.try_lock() {
                Ok(()) => return Ok(Box::new(Permit(file))),
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(_)) => return Err(Error::Unavailable),
            }
        }
        Err(Error::Full)
    }
}
