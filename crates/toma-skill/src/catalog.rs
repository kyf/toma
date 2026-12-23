//! A host selects a trusted, immutable root. Discovery reads bounded front matter;
//! loading a body or resource requires an explicit host call.
use crate::{Metadata, Skill};
use cap_std::{
    ambient_authority,
    fs::{Dir, File},
};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read},
    path::Path,
};
use toma_core::{Error, Result};

const MAX_SKILLS: usize = 256;
const MAX_HEADER: u64 = 16 * 1024;
const MAX_BYTES: u64 = 1024 * 1024;

fn invalid() -> Error {
    Error::Config("invalid skill directory or file".into())
}
fn open_regular(dir: &Dir, name: &str) -> Result<File> {
    let info = dir.symlink_metadata(name).map_err(|_| invalid())?;
    if !info.is_file() || info.len() > MAX_BYTES {
        return Err(Error::Denied);
    }
    let file = dir.open(name).map_err(|_| invalid())?;
    if !file.metadata().map_err(|_| invalid())?.is_file() {
        return Err(Error::Denied);
    }
    Ok(file)
}
fn read_file(dir: &Dir, name: &str) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    open_regular(dir, name)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Error::Denied);
    }
    Ok(bytes)
}

fn metadata(dir: &Dir) -> Result<Metadata> {
    let file = open_regular(dir, "SKILL.md")?;
    let mut reader = BufReader::new(file.take(MAX_HEADER));
    let mut yaml = String::new();
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|_| invalid())?;
    if line.trim_end_matches(['\r', '\n']) != "---" {
        return Err(invalid());
    }
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(|_| invalid())? == 0 || !line.ends_with('\n') {
            return Err(invalid());
        }
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Metadata::parse(&yaml);
        }
        yaml.push_str(&line);
    }
}

struct Entry {
    dir: Dir,
    meta: Metadata,
}

/// Synchronous, bounded disk I/O. Use at startup or on a blocking worker.
pub struct SkillCatalog(BTreeMap<String, Entry>);

impl SkillCatalog {
    pub fn discover(root: impl AsRef<Path>) -> Result<Self> {
        let root = Dir::open_ambient_dir(root, ambient_authority()).map_err(|_| invalid())?;
        let mut entries = BTreeMap::new();
        for (index, item) in root.entries().map_err(|_| invalid())?.enumerate() {
            if index >= 4096 {
                return Err(invalid());
            }
            let item = item.map_err(|_| invalid())?;
            let kind = item.file_type().map_err(|_| invalid())?;
            if kind.is_symlink() {
                return Err(Error::Denied);
            }
            if !kind.is_dir() {
                continue;
            }
            let name = item.file_name().into_string().map_err(|_| invalid())?;
            let dir = root.open_dir(&name).map_err(|_| invalid())?;
            match dir.symlink_metadata("SKILL.md") {
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err(invalid()),
                Ok(info) if !info.is_file() => return Err(Error::Denied),
                Ok(_) => {}
            }
            let meta = metadata(&dir)?;
            if name != meta.name || entries.len() >= MAX_SKILLS || entries.contains_key(&name) {
                return Err(invalid());
            }
            entries.insert(name, Entry { dir, meta });
        }
        Ok(Self(entries))
    }
    pub fn descriptions(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .values()
            .map(|e| (e.meta.name.as_str(), e.meta.description.as_str()))
    }
    fn entry(&self, name: &str) -> Result<&Entry> {
        self.0
            .get(name)
            .ok_or_else(|| Error::Unknown(name.to_owned()))
    }
    pub fn load(&self, name: &str) -> Result<Skill> {
        let entry = self.entry(name)?;
        let bytes = read_file(&entry.dir, "SKILL.md")?;
        let skill = Skill::parse(std::str::from_utf8(&bytes).map_err(|_| invalid())?)?;
        if skill.meta != entry.meta {
            return Err(invalid());
        }
        Ok(skill)
    }
    /// Only explicit references and assets. No script execution, absolute paths or links.
    pub fn read_resource(&self, name: &str, relative: &str) -> Result<Vec<u8>> {
        let entry = self.entry(name)?;
        if relative.len() > 1024
            || relative.contains(['\\', ':'])
            || relative.chars().any(char::is_control)
        {
            return Err(Error::Denied);
        }
        let parts: Vec<_> = relative.split('/').collect();
        let Some((file, parents)) = parts.split_last() else {
            return Err(Error::Denied);
        };
        if !matches!(parents.first(), Some(&"references" | &"assets"))
            || parts.iter().any(|part| {
                part.is_empty() || matches!(*part, "." | "..") || part.ends_with([' ', '.'])
            })
        {
            return Err(Error::Denied);
        }
        let mut dir = entry.dir.try_clone().map_err(|_| invalid())?;
        for component in parents {
            if !dir
                .symlink_metadata(component)
                .map_err(|_| invalid())?
                .is_dir()
            {
                return Err(Error::Denied);
            }
            dir = dir.open_dir(component).map_err(|_| invalid())?;
        }
        read_file(&dir, file)
    }
}
