//! Private files beside the journal, one JSON value per line, only ever appended
//! to. A full one becomes the older half and a new one begins, so both together
//! stay within a limit.
use crate::store::suffix;
use rustix::fs::{Mode, OFlags, open};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

/// The older half. Together the two files hold at most the limit.
pub fn older(path: &Path) -> PathBuf {
    suffix(path, ".old")
}

pub fn append(path: &Path, create: bool) -> io::Result<fs::File> {
    let mut flags = OFlags::WRONLY | OFlags::APPEND | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    flags |= OFlags::NONBLOCK;
    if create {
        flags |= OFlags::CREATE;
    }
    let file = fs::File::from(open(path, flags, Mode::RUSR | Mode::WUSR)?);
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

/// One write for all lines. Each starts on a new line, so a torn one before it
/// is the only one lost.
pub fn write(mut file: &fs::File, lines: &[impl Serialize]) -> io::Result<()> {
    let mut text = String::new();
    for line in lines {
        text += &format!("\n{}\n", serde_json::to_string(line)?);
    }
    file.write_all(text.as_bytes())
}

pub fn reader(path: &Path) -> Option<fs::File> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    open(path, flags, Mode::empty()).ok().map(fs::File::from)
}

/// Every line that can be read. A damaged one is skipped.
pub fn parse<T: DeserializeOwned>(input: impl Read) -> Vec<T> {
    let mut bytes = Vec::new();
    let mut input = input;
    let _ = input.read_to_end(&mut bytes);
    bytes
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect()
}

/// Concurrent hooks can push a file a little over its share of the limit.
pub fn lines<T: DeserializeOwned>(path: &Path, limit: usize) -> Vec<T> {
    reader(path).map_or_else(Vec::new, |file| parse(file.take(2 * limit as u64)))
}

pub fn same_file(file: &fs::File, path: &Path) -> bool {
    let id = |m: fs::Metadata| (m.dev(), m.ino());
    file.metadata().map(id).ok() == fs::symlink_metadata(path).map(id).ok()
}

/// The older half and the current one, oldest line first.
pub fn both<T: DeserializeOwned>(path: &Path, limit: usize) -> (Vec<T>, Vec<T>) {
    // An interrupted rotation leaves two names for one file.
    let twin = reader(path).is_some_and(|f| same_file(&f, &older(path)));
    let old = if twin {
        vec![]
    } else {
        lines(&older(path), limit)
    };
    (old, lines(path, limit))
}

pub fn full(file: &fs::File, limit: usize) -> bool {
    file.metadata().is_ok_and(|m| m.len() >= limit as u64 / 2)
}

/// Named like the file, so that cleanup also finds one a crash left behind.
pub fn draft(path: &Path, lines: &[impl Serialize]) -> Option<tempfile::NamedTempFile> {
    let mut prefix = path.file_name()?.to_owned();
    prefix.push(".");
    let file = tempfile::Builder::new()
        .prefix(&prefix)
        .tempfile_in(path.parent()?)
        .ok()?;
    write(file.as_file(), lines).ok()?;
    Some(file)
}

/// The current file becomes the older half and `next` takes its place. Renames
/// over both names, so there is always a file to append to, and a hook that
/// still holds the full one writes where a reader looks.
pub fn swap(path: &Path, next: tempfile::NamedTempFile) -> Option<()> {
    let link = suffix(path, &format!(".{}", std::process::id()));
    let linked = fs::hard_link(path, &link).and_then(|()| fs::rename(&link, older(path)));
    // A rename does nothing if both names already lead to the same file.
    let _ = fs::remove_file(&link);
    if linked.is_err() {
        // Not every filesystem has hard links.
        fs::rename(path, older(path)).ok()?;
    }
    next.persist(path).ok()?;
    Some(())
}

/// The other files of this one, such as the older half and what a rotation left
/// behind.
pub fn remove_rest(path: &Path, keep: &[PathBuf]) {
    let all = path.parent().and_then(|dir| beside(dir, path).ok());
    for file in all.into_iter().flatten() {
        if file != path && !keep.contains(&file) {
            let _ = fs::remove_file(file);
        }
    }
}

pub fn remove(path: &Path) {
    let _ = fs::remove_file(path);
    remove_rest(path, &[]);
}

/// Every file of the journal that starts like this. A rotation or another
/// cleanup can be faster.
pub fn remove_all(prefix: &Path) -> io::Result<()> {
    let Some(dir) = prefix.parent() else {
        return Ok(());
    };
    beside(dir, prefix)?.into_iter().try_for_each(unlink)
}

pub fn unlink(path: PathBuf) -> io::Result<()> {
    // Brain never makes a directory here, so it has nothing to delete in one.
    let skip = |e: &io::Error| e.kind() == io::ErrorKind::NotFound || path.is_dir();
    fs::remove_file(&path).or_else(|e| if skip(&e) { Ok(()) } else { Err(e) })
}

/// Files of the journal that start like this.
pub fn beside(dir: &Path, prefix: &Path) -> io::Result<Vec<PathBuf>> {
    let prefix = prefix.file_name().unwrap_or_default().as_encoded_bytes();
    let mut found = Vec::new();
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(found),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(prefix) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// Milliseconds since the last write.
pub fn idle(path: &Path, now: i64) -> Option<i64> {
    let changed = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(now - changed.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64)
}
