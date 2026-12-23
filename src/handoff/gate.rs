//! Two promises held by privacy. The fields below are private to this module, so
//! automatic text is always filtered and hook output always fits.
use crate::policy::{
    COMMAND_CREDENTIALS, COMMAND_LIMIT, CREDENTIALS, CUT, FILE_NAME_LIMIT, HEREDOC,
    HOOK_OUTPUT_LIMIT, OMITTED, OWN_COMMAND, P_OPTIONS, PASSWORD_PROGRAMS, PROGRAM, REPLY_LIMIT,
    REQUEST_LIMIT, SECRET_COMMANDS, SESSION_FILES,
};
use anyhow::Result;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fmt, ops::Deref, sync::LazyLock};

/// Stored automatic text. Reading what is stored is the only way around these
/// constructors. They also say whether anything was shortened or omitted.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub(super) struct Excerpt(String);

/// How much of a command is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kept {
    Whole,
    Shortened,
    /// It looked like it held a credential, a next step or a session file.
    Program,
}

impl Excerpt {
    pub fn request(input: &str) -> (Self, bool) {
        let (text, limited) = both_ends(input, REQUEST_LIMIT);
        (Self(text), limited)
    }

    pub fn reply(input: &str) -> (Self, bool) {
        let (text, limited) = both_ends(input, REPLY_LIMIT);
        (Self(text), limited)
    }

    /// Nothing for a plain Brain command. The journal has it already, and the
    /// arguments of a checkpoint would show a next step that no longer holds.
    /// `transcript` is the session file the client named.
    pub fn command(input: &str, transcript: Option<&str>) -> Option<(Self, Kept)> {
        static OWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(OWN_COMMAND).unwrap());
        static BODY: LazyLock<Regex> = LazyLock::new(|| Regex::new(HEREDOC).unwrap());
        // An option and its value can be on two lines.
        let joined = input.replace("\\\n", " ");
        let input = joined.as_str();
        // Codex applies a patch in a command itself and reports its files.
        let mut shown = input.split("*** Begin Patch").next().unwrap_or_default();
        if let Some(start) = BODY.find(shown)
            && input[start.end()..].contains('\n')
        {
            shown = &shown[..start.end()];
        }
        let mut cut = shown != input;
        if let Some(own) = OWN.find(shown) {
            let (before, after) = (shown[..own.start()].trim(), &shown[own.end()..]);
            if !cut && before.is_empty() && !after.trim().contains([';', '&', '|', '\n']) {
                return None;
            }
            // Say that there was more, never what it was.
            shown = &shown[..own.end()];
            cut = true;
        }
        if secret(shown) || hands_over(shown) || names_session(shown, transcript) {
            return Some((Self(program(shown)), Kept::Program));
        }
        let (text, limited) = excerpt(shown.trim(), COMMAND_LIMIT);
        let kept = if cut || limited {
            Kept::Shortened
        } else {
            Kept::Whole
        };
        Some((Self(text), kept))
    }

    /// A name is only useful whole.
    pub fn file(name: &str) -> Option<Self> {
        let (text, limited) = excerpt(name, 4 * FILE_NAME_LIMIT);
        let whole = !limited && text == name && !text.is_empty() && !names_session(name, None);
        (whole && name.chars().count() <= FILE_NAME_LIMIT).then_some(Self(text))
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

fn sensitive(input: &str) -> bool {
    static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(CREDENTIALS).unwrap());
    SENSITIVE.is_match(input)
}

fn secret(command: &str) -> bool {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| Regex::new(COMMAND_CREDENTIALS).unwrap());
    let line = command.to_ascii_lowercase();
    let word = |at: usize, len: usize| {
        let part = |c: char| c.is_ascii_alphanumeric() || c == '_';
        !(line[..at].ends_with(part) && line[at..].starts_with(part))
            && !(line[..at + len].ends_with(part) && line[at + len..].starts_with(part))
    };
    SECRET_COMMANDS
        .iter()
        .any(|w| line.match_indices(w).any(|(at, w)| word(at, w.len())))
        || sensitive(command)
        || SECRET.is_match(command)
        || joined_password(command)
}

/// `mysql -pabc`. The option can be any word that begins with `-p`, so an unknown
/// one counts unless it is a name that other programs use.
fn joined_password(command: &str) -> bool {
    let line = command.to_ascii_lowercase();
    let known = PASSWORD_PROGRAMS.iter().any(|name| line.contains(name));
    let ends = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '(');
    command.match_indices("-p").any(|(at, _)| {
        let value = &command[at + 2..];
        let starts = command[..at].chars().next_back().is_none_or(ends);
        let Some(first) = value
            .chars()
            .next()
            .filter(|c| starts && !c.is_whitespace())
        else {
            return false;
        };
        let option = value
            .split(|c: char| c.is_whitespace() || matches!(c, '=' | '"' | '\'' | ';' | ')'))
            .next();
        let option = format!("p{}", option.unwrap_or_default());
        known || !first.is_ascii_alphabetic() || !P_OPTIONS.contains(&&*option)
    })
}

/// Brain's checkpoint under a name the pattern cannot know, such as `$B`.
fn hands_over(command: &str) -> bool {
    let after = command.split_once("checkpoint").map(|(_, after)| after);
    after.is_some_and(|args| args.contains("--next") || args.contains("--progress"))
}

fn names_session(command: &str, transcript: Option<&str>) -> bool {
    // A command can change to the directory first.
    let own = transcript.and_then(|path| path.rsplit('/').next());
    SESSION_FILES.iter().any(|dir| command.contains(dir))
        || own.is_some_and(|name| !name.is_empty() && command.contains(name))
}

/// Redacting in place would need to know where the credential ends.
fn program(command: &str) -> String {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(PROGRAM).unwrap());
    let name = NAME.captures(command).map(|c| c[1].to_owned());
    name.filter(|n| !sensitive(n))
        .unwrap_or_else(|| OMITTED.into())
}

/// What the user wants can come after a long stack trace, so the end stays too.
fn both_ends(input: &str, limit: usize) -> (String, bool) {
    // Nothing is longer than the input, except for the mark.
    let (text, limited) = excerpt(input, usize::MAX);
    if text.len() <= limit {
        return (text, limited);
    }
    let room = limit - CUT.len();
    let mut head = room - room / 4;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - room / 4;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    (format!("{}{CUT}{}", &text[..head], &text[tail..]), true)
}

fn excerpt(input: &str, limit: usize) -> (String, bool) {
    if sensitive(input) {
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
        if ch.len_utf8() > limit - text.len() {
            limited = true;
            break;
        }
        text.push(if ch.is_whitespace() { ' ' } else { ch });
    }
    (text, limited)
}
