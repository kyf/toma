//! Private anonymous files. No path is derived from an artifact name.
use std::{
    fs::File,
    io::{Read, Seek, Write},
    sync::{Arc, Mutex},
};
use toma::{ArtifactFile, ArtifactStorage, Error, Result};

pub struct TemporaryFiles;

struct Snapshot(Mutex<File>);

impl ArtifactStorage for TemporaryFiles {
    fn create(&self, data: &[u8]) -> Result<Arc<dyn ArtifactFile>> {
        let mut file = tempfile::tempfile().map_err(|_| Error::Storage)?;
        file.write_all(data).map_err(|_| Error::Storage)?;
        Ok(Arc::new(Snapshot(Mutex::new(file))))
    }
}
impl ArtifactFile for Snapshot {
    fn read(&self, expected: usize) -> Result<Vec<u8>> {
        let mut file = self.0.lock().map_err(|_| Error::Storage)?;
        if file.metadata().map_err(|_| Error::Storage)?.len() != expected as u64 {
            return Err(Error::Storage);
        }
        file.rewind().map_err(|_| Error::Storage)?;
        let mut bytes = vec![0; expected];
        file.read_exact(&mut bytes).map_err(|_| Error::Storage)?;
        Ok(bytes)
    }
}
