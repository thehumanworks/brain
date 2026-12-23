//! Where a client keeps its own session file. Brain asks the filesystem about the
//! path and nothing more. Nothing here may open, copy or hash the file.
use super::records::{Note, Session};
use crate::{
    policy::{MAX_TRANSCRIPTS, TRANSCRIPT_PATH_LIMIT},
    project::Project,
};
use anyhow::Result;
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind, path::Path};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Pointer {
    pub source: String,
    pub path: String,
    /// None if there was no regular file yet. Pi names one before it exists.
    pub size: Option<u64>,
    pub at: i64,
}

/// Marks that change how a path is displayed, such as the bidirectional ones.
fn invisible(c: char) -> bool {
    matches!(c as u32, 0xad | 0x61c | 0x180e | 0x200b..=0x200f | 0x2028..=0x202e
        | 0x2060..=0x206f | 0xfeff | 0xfff9..=0xfffb | 0xe0001..=0xe007f)
}

/// Whether the path exists, if the filesystem can say, and the size of a regular file.
fn stat(path: &str) -> (Option<bool>, Option<u64>) {
    match fs::metadata(path) {
        Ok(meta) => (Some(true), meta.is_file().then_some(meta.len())),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            (Some(false), None)
        }
        Err(_) => (None, None),
    }
}

impl Pointer {
    /// A client may have no file to name. That is normal, and so is dropping a
    /// path that could not be shown safely.
    pub fn observe(source: &str, path: &Value, now: i64) -> Option<Self> {
        let path = path.as_str().filter(|p| {
            p.len() <= TRANSCRIPT_PATH_LIMIT
                && Path::new(p).is_absolute()
                && !p.contains(|c: char| c.is_control() || invisible(c))
        })?;
        Some(Self {
            source: source.into(),
            path: path.into(),
            size: stat(path).1,
            at: now,
        })
    }

    pub fn show(&self) -> Value {
        let (exists, size) = stat(&self.path);
        json!({"source":self.source,"client":self.source.split(':').next(),"path":self.path,
            "recorded_at":self.at,"recorded_size":self.size,"exists":exists,"size":size})
    }
}

impl Session {
    /// Put this session's pointer on the task it works on. Lookups never show a
    /// pointer, so the note keeps its version and its time of expiry.
    pub fn point(&self, tx: &Transaction, p: &Project, now: i64) -> Result<()> {
        let (Some(link), Some(pointer)) = (&self.link, &self.transcript) else {
            return Ok(());
        };
        let Some(mut note) = Note::read(tx, p, &link.handle, now)? else {
            return Ok(());
        };
        // Cleanup is done with a tombstone, so a path added there would stay.
        if !note.live(now) {
            return Ok(());
        }
        note.transcripts.retain(|t| t.source != pointer.source);
        note.transcripts.push(pointer.clone());
        let extra = note.transcripts.len().saturating_sub(MAX_TRANSCRIPTS);
        note.transcripts.drain(..extra);
        tx.execute(
            "UPDATE handoffs SET data=?3 WHERE project=?1 AND handle=?2",
            params![p.key(), link.handle, serde_json::to_string(&note)?],
        )?;
        Ok(())
    }
}
