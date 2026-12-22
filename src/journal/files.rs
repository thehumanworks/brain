//! Bounded checkout-relative file observations. Never store file contents.
use super::printable;
use crate::project::Project;
use anyhow::{Context, Result, ensure};
use blake2::{Blake2b, Digest, digest::consts::U16};
use rustix::{
    fs::{AtFlags, Mode, OFlags, open, openat, statat},
    io::Errno,
};
use serde_json::{Map, Value};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(super) const MAX_FILES: usize = 8;
const FILE_LIMIT: u64 = 4 * 1024 * 1024;

pub(super) fn capture(
    project: &Project,
    paths: Option<&[PathBuf]>,
    inherited: Vec<String>,
) -> Result<Map<String, Value>> {
    let mut hashes = Map::new();
    if let Some(paths) = paths {
        for path in paths {
            let absolute = project.cwd.join(path);
            let name: PathBuf = absolute
                .strip_prefix(&project.top)
                .context("invalid checkpoint file outside checkout")?
                .components()
                .collect();
            let name = name.to_str().context("checkpoint file must be UTF-8")?;
            hashes.insert(name.to_owned(), Value::Null);
            ensure!(
                hashes.len() <= MAX_FILES,
                "track at most eight files per checkpoint"
            );
        }
    } else {
        for name in inherited {
            hashes.insert(name, Value::Null);
        }
    }
    for (name, hash) in &mut hashes {
        *hash = fingerprint(&project.top, name)
            .with_context(|| format!("invalid checkpoint file {name:?}"))?;
    }
    Ok(hashes)
}

/// A missing path is a valid baseline, distinct from an unreadable one. Validate
/// every component before walking, even if an earlier component is missing.
pub(super) fn fingerprint(top: &Path, name: &str) -> Result<Value> {
    ensure!(
        printable(name, 240)
            && name
                .split('/')
                .all(|c| !matches!(c, "" | "." | "..") && !c.eq_ignore_ascii_case(".git")),
        "file must stay inside this checkout"
    );
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut dir = open(top, flags | OFlags::DIRECTORY, Mode::empty())?;
    let mut parts = name.split('/');
    let leaf = parts.next_back().context("empty file path")?;
    for component in parts {
        dir = match openat(&dir, component, flags | OFlags::DIRECTORY, Mode::empty()) {
            Err(Errno::NOENT) => return Ok(Value::Null),
            result => result?,
        };
        match statat(&dir, ".git", AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => {}
            Err(e) => return Err(e.into()),
            Ok(_) => anyhow::bail!("file belongs to another checkout"),
        }
    }
    let file = match openat(dir, leaf, flags, Mode::empty()) {
        Err(Errno::NOENT) => return Ok(Value::Null),
        result => File::from(result?),
    };
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "expected a regular file");
    ensure!(meta.len() <= FILE_LIMIT, "file exceeds 4 MiB");

    // Equivalent to Python hashlib.blake2b(data, digest_size=16). The digest
    // length is a parameter to BLAKE2, so truncating a 64-byte hash would differ.
    let mut hash = Blake2b::<U16>::new();
    let bytes = io::copy(&mut file.take(FILE_LIMIT + 1), &mut hash)?;
    ensure!(bytes <= FILE_LIMIT, "file exceeds 4 MiB");
    Ok(Value::String(format!("{:x}", hash.finalize())))
}
