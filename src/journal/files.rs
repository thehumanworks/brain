//! Bounded checkout-relative file observations. Never store file contents.
use super::printable;
use crate::{
    policy::{FILE_LIMIT, FILE_NAME_LIMIT, Fingerprint, MAX_FILES, bytes, count},
    project::Project,
};
use anyhow::{Context, Result, ensure};
use blake2::Digest;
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

/// The hashes, and which of `edited` are among them only because of that list.
pub(super) fn capture(
    project: &Project,
    paths: Option<&[PathBuf]>,
    inherited: Vec<String>,
    edited: &[String],
) -> Result<(Map<String, Value>, Vec<String>)> {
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
                "track at most {} files per checkpoint",
                count(MAX_FILES)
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
    let mut added = Vec::new();
    if paths.is_none() {
        for name in edited {
            if hashes.len() < MAX_FILES
                && !hashes.contains_key(name)
                && let Ok(hash) = fingerprint(&project.top, name)
            {
                hashes.insert(name.clone(), hash);
                added.push(name.clone());
            }
        }
    }
    Ok((hashes, added))
}

/// A missing path is a valid baseline, distinct from an unreadable one. Validate
/// every component before walking, even if an earlier component is missing.
pub(super) fn fingerprint(top: &Path, name: &str) -> Result<Value> {
    ensure!(
        printable(name, FILE_NAME_LIMIT)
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
    let too_large = || format!("file exceeds {}", bytes(FILE_LIMIT));
    ensure!(meta.len() <= FILE_LIMIT, too_large());

    // Equivalent to Python hashlib.blake2b(data, digest_size=16). The digest
    // length is a parameter to BLAKE2, so truncating a 64-byte hash would differ.
    let mut hash = Fingerprint::new();
    let size = io::copy(&mut file.take(FILE_LIMIT + 1), &mut hash)?;
    ensure!(size <= FILE_LIMIT, too_large());
    Ok(Value::String(format!("{:x}", hash.finalize())))
}
