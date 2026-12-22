//! Two promises held by privacy. The fields below are private to this module, so
//! automatic text is always filtered and hook output always fits.
use crate::policy::{CREDENTIALS, HOOK_OUTPUT_LIMIT, OMITTED, REPLY_LIMIT, REQUEST_LIMIT};
use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fmt, ops::Deref, sync::LazyLock};

/// Stored automatic text. Reading a stored note is the only way around `request`
/// and `reply`. Both also say whether anything was shortened or omitted.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(transparent)]
pub(super) struct Excerpt(String);

impl Excerpt {
    pub fn request(input: &str) -> (Self, bool) {
        let (text, limited) = excerpt(input, REQUEST_LIMIT);
        (Self(text), limited)
    }

    pub fn reply(input: &str) -> (Self, bool) {
        let (text, limited) = excerpt(input, REPLY_LIMIT);
        (Self(text), limited)
    }
}

impl Deref for Excerpt {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

/// One line for the client, without its newline.
#[derive(Debug)]
pub struct HookOutput(String);

impl HookOutput {
    fn sized(json: String) -> Option<Self> {
        (json.len() < HOOK_OUTPUT_LIMIT).then_some(Self(json))
    }

    /// A `Stop` hook must answer with JSON even if it has nothing to say.
    pub(super) fn neutral() -> Option<Self> {
        Self::sized("{}".into())
    }

    /// The hook output for this text, or nothing if it is over the size limit.
    pub(super) fn context(text: &str) -> Result<Option<Self>> {
        Ok(Self::sized(serde_json::to_string(
            &json!({"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":text}}),
        )?))
    }
}

impl fmt::Display for HookOutput {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn excerpt(input: &str, limit: usize) -> (String, bool) {
    static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(CREDENTIALS).unwrap());
    if SENSITIVE.is_match(input) {
        return (OMITTED.into(), true);
    }
    let mut text = String::new();
    let mut limited = false;
    for ch in input.chars() {
        if (ch.is_control() && !ch.is_whitespace())
            || matches!(ch as u32, 0x202a..=0x202e | 0x2066..=0x2069)
        {
            limited = true;
            continue;
        }
        if text.len() + ch.len_utf8() > limit {
            limited = true;
            break;
        }
        text.push(if ch.is_whitespace() { ' ' } else { ch });
    }
    (text, limited)
}
