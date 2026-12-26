//! Explicitly shared, versioned artifacts. No filenames from a guest reach storage.
use crate::{Cancellation, Error, Result, Scope};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

/// Trusted backend. Each call must allocate a private immutable object and
/// release it on drop. Neither guest paths nor application credentials are supplied.
pub trait ArtifactStorage: Send + Sync {
    fn create(&self, data: &[u8]) -> Result<Arc<dyn ArtifactFile>>;
}

pub trait ArtifactFile: Send + Sync {
    /// Fail if the stored length differs from the expected length.
    fn read(&self, expected: usize) -> Result<Vec<u8>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactAccess {
    Stage,
    Review,
    Deliver,
}

/// A local reference. Only the workspace can issue it. No data or credentials
/// are retained by the reference after replacement or cleanup.
#[derive(Clone)]
pub struct Artifact {
    identity: Arc<()>,
    name: String,
    revision: u64,
    bytes: usize,
    digest: [u8; 32],
}

impl Artifact {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    pub fn sha256(&self) -> &[u8; 32] {
        &self.digest
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.identity, &other.identity)
    }
}

struct Entry {
    artifact: Artifact,
    author: Scope,
    file: Arc<dyn ArtifactFile>,
    decision: Option<(Scope, bool)>,
}
type Authorize = dyn Fn(&Scope, &str, ArtifactAccess) -> bool + Send + Sync;
type Files = HashMap<String, Entry>;

/// Host-created, task-local namespace. Share references only through a trusted
/// host. File creation and verification are synchronous. Use a blocking worker
/// for slow or large storage operations.
pub struct Workspace {
    owner: Scope,
    cancel: Cancellation,
    max_files: usize,
    max_bytes: usize,
    files: Mutex<Files>,
    writer: Mutex<()>,
    storage: Box<dyn ArtifactStorage>,
    authorize: Box<Authorize>,
}

impl Workspace {
    pub fn new(
        owner: Scope,
        cancel: Cancellation,
        max_files: usize,
        max_bytes: usize,
        storage: impl ArtifactStorage + 'static,
        authorize: impl Fn(&Scope, &str, ArtifactAccess) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        crate::InstanceKey::validate_scope(&owner)?;
        if !(1..=64).contains(&max_files) || !(1..=16 * 1024 * 1024).contains(&max_bytes) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            owner,
            cancel,
            max_files,
            max_bytes,
            files: Mutex::default(),
            writer: Mutex::new(()),
            storage: Box::new(storage),
            authorize: Box::new(authorize),
        })
    }
    /// Poll alongside an idle parent to release the workspace's handles on
    /// cancellation. In-progress readers release their own handles on return.
    pub async fn cleanup_on_cancel(&self) -> Result<()> {
        self.cancel.cancelled().await;
        self.clear()
    }

    fn clear(&self) -> Result<()> {
        let retired = std::mem::take(&mut *self.files.lock().map_err(|_| Error::Storage)?);
        drop(retired);
        Ok(())
    }

    fn files(&self) -> Result<MutexGuard<'_, Files>> {
        let mut files = self.files.lock().map_err(|_| Error::Storage)?;
        if self.cancel.is_cancelled() {
            let retired = std::mem::take(&mut *files);
            drop(files);
            drop(retired);
            return Err(Error::Cancelled);
        }
        Ok(files)
    }

    fn check(&self, scope: &Scope, name: &str, action: ArtifactAccess) -> Result<()> {
        crate::InstanceKey::validate_scope(scope)?;
        if scope.tenant != self.owner.tenant || scope.session != self.owner.session {
            return Err(Error::Denied);
        }
        if self.cancel.is_cancelled() {
            self.clear()?;
            return Err(Error::Cancelled);
        }
        if !(self.authorize)(scope, name, action) {
            return Err(Error::Denied);
        }
        Ok(())
    }

    fn current<'a>(files: &'a Files, reference: &Artifact) -> Result<&'a Entry> {
        files
            .get(reference.name())
            .filter(|e| e.artifact.matches(reference))
            .ok_or(Error::Conflict)
    }

    /// Set expected to None only on creation. A new revision invalidates
    /// every earlier decision, including rejection. No in-place edits.
    pub fn stage(
        &self,
        actor: &Scope,
        name: &str,
        expected: Option<&Artifact>,
        data: &[u8],
    ) -> Result<Artifact> {
        if !(1..=128).contains(&name.len())
            || !name.as_bytes()[0].is_ascii_alphanumeric()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || data.is_empty()
        {
            return Err(Error::InvalidInput);
        }
        self.check(actor, name, ArtifactAccess::Stage)?;
        // At most one additional object can be in preparation at a time.
        let _writer = self.writer.try_lock().map_err(|_| Error::Conflict)?;
        let revision = {
            let files = self.files()?;
            let revision = match (files.get(name), expected) {
                (None, None) if files.len() >= self.max_files => return Err(Error::Full),
                (None, None) => 1,
                (Some(entry), Some(r)) if entry.artifact.matches(r) => {
                    r.revision.checked_add(1).ok_or(Error::Full)?
                }
                _ => return Err(Error::Conflict),
            };
            let used: usize = files
                .values()
                .filter(|e| e.artifact.name() != name)
                .map(|e| e.artifact.bytes())
                .sum();
            if data.len() > self.max_bytes - used {
                return Err(Error::Full);
            }
            revision
        };
        let artifact = Artifact {
            identity: Arc::new(()),
            name: name.to_owned(),
            revision,
            bytes: data.len(),
            digest: Sha256::digest(data).into(),
        };
        let file = self.storage.create(data)?;
        self.check(actor, name, ArtifactAccess::Stage)?;
        let prior = self.files()?.insert(
            name.to_owned(),
            Entry {
                artifact: artifact.clone(),
                author: actor.clone(),
                file,
                decision: None,
            },
        );
        drop(prior);
        Ok(artifact)
    }

    fn read_verified(&self, reference: &Artifact, file: &dyn ArtifactFile) -> Result<Vec<u8>> {
        let bytes = file.read(reference.bytes)?;
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        if bytes.len() != reference.bytes || digest != reference.digest {
            return Err(Error::Storage);
        }
        Ok(bytes)
    }

    /// Only another subject may decide. The callback sees a verified,
    /// read-only snapshot. A stale decision can never approve a newer version.
    pub fn review(
        &self,
        actor: &Scope,
        reference: &Artifact,
        decide: impl FnOnce(&[u8]) -> bool,
    ) -> Result<()> {
        let (author, bytes) = self.prepare_review(actor, reference)?;
        self.record_review(actor, reference, &author, decide(&bytes))
    }

    /// Await a read-only reviewer without holding a lock. Failure or dropping
    /// the future commits no decision. Host validation of the verdict is required.
    pub async fn review_async(
        &self,
        actor: &Scope,
        reference: &Artifact,
        decide: impl AsyncFnOnce(&[u8]) -> Result<bool>,
    ) -> Result<()> {
        let (author, bytes) = self.prepare_review(actor, reference)?;
        let approved = tokio::select! {
            biased;
            _ = self.cleanup_on_cancel() => return Err(Error::Cancelled),
            result = decide(&bytes) => result?,
        };
        self.record_review(actor, reference, &author, approved)
    }

    fn prepare_review(&self, actor: &Scope, reference: &Artifact) -> Result<(Scope, Vec<u8>)> {
        let name = reference.name();
        self.check(actor, name, ArtifactAccess::Review)?;
        let (author, file) = {
            let files = self.files()?;
            let entry = Self::current(&files, reference)?;
            if entry.author.subject == actor.subject {
                return Err(Error::Denied);
            }
            if entry.decision.is_some() {
                return Err(Error::Conflict);
            }
            (entry.author.clone(), entry.file.clone())
        };
        self.check(&author, name, ArtifactAccess::Stage)?;
        let bytes = self.read_verified(reference, &*file)?;
        self.check(&author, name, ArtifactAccess::Stage)?;
        self.check(actor, name, ArtifactAccess::Review)?;
        {
            let files = self.files()?;
            if Self::current(&files, reference)?.decision.is_some() {
                return Err(Error::Conflict);
            }
        }
        Ok((author, bytes))
    }

    fn record_review(
        &self,
        actor: &Scope,
        reference: &Artifact,
        author: &Scope,
        approved: bool,
    ) -> Result<()> {
        let name = reference.name();
        self.check(author, name, ArtifactAccess::Stage)?;
        self.check(actor, name, ArtifactAccess::Review)?;
        let mut files = self.files()?;
        let entry = files
            .get_mut(name)
            .filter(|entry| entry.artifact.matches(reference))
            .ok_or(Error::Conflict)?;
        if entry.decision.is_some() {
            return Err(Error::Conflict);
        }
        entry.decision = Some((actor.clone(), approved));
        Ok(())
    }

    /// Revalidate the author, reviewer and recipient before releasing bytes.
    pub fn deliver(&self, actor: &Scope, reference: &Artifact) -> Result<Vec<u8>> {
        let name = reference.name();
        self.check(actor, name, ArtifactAccess::Deliver)?;
        let (author, reviewer, file) = {
            let files = self.files()?;
            let entry = Self::current(&files, reference)?;
            let Some((reviewer, true)) = &entry.decision else {
                return Err(Error::Denied);
            };
            (entry.author.clone(), reviewer.clone(), entry.file.clone())
        };
        self.check(&author, name, ArtifactAccess::Stage)?;
        self.check(&reviewer, name, ArtifactAccess::Review)?;
        let bytes = self.read_verified(reference, &*file)?;
        self.check(&author, name, ArtifactAccess::Stage)?;
        self.check(&reviewer, name, ArtifactAccess::Review)?;
        self.check(actor, name, ArtifactAccess::Deliver)?;
        let files = self.files()?;
        Self::current(&files, reference)?;
        Ok(bytes)
    }
}
