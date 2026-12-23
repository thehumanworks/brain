//! Claude Code and Codex share the command-hook schema. Only edit generated
//! commands in their known event groups. Leave wrappers and other handlers alone.
use super::{Action, arguments};
use crate::policy::{HOOK_TIMEOUT_SECS, hook_events, tool_hooks};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value, json};
use std::{fmt, fs, io, path::Path};
use toml_edit::DocumentMut;

pub(super) fn check_codex(path: &Path) -> Result<()> {
    // Hooks default to enabled. Do not turn them on globally or write trust hashes.
    let text = match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result.with_context(|| format!("cannot read {}", path.display()))?,
    };
    let config = text
        .parse::<DocumentMut>()
        .map_err(|_| anyhow::anyhow!("invalid TOML in {}", path.display()))?;
    if let Some(features) = config.get("features") {
        ensure!(
            features.is_table_like(),
            "invalid features in {}",
            path.display()
        );
        if let Some(enabled) = features
            .get("hooks")
            .or_else(|| features.get("codex_hooks"))
        {
            ensure!(
                enabled.as_bool() == Some(true),
                "hooks are disabled or invalid in {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn entry(command: &str, timeout: u8) -> Value {
    json!({"type": "command", "command": command, "timeout": timeout})
}

// Older Python installers used shlex.join, which quotes apostrophes differently.
fn python_command(words: &[String]) -> String {
    words
        .iter()
        .map(|word| {
            if word
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&c))
            {
                word.clone()
            } else {
                format!("'{}'", word.replace('\'', "'\"'\"'"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn recognize(
    hook: &Value,
    agent: &str,
    event: &str,
    verb: &str,
    legacy_matcher: bool,
) -> Option<(bool, Option<String>)> {
    let command = hook.get("command")?.as_str()?;
    let args = shell_words::split(command).ok()?;
    let bin = Path::new(args.first()?);
    if !bin.is_absolute() || !bin.ends_with("brain") {
        return None;
    }
    let (db, command_name, param) = match &args[1..] {
        [flag, file, cmd, arg] if flag == "--db" && Path::new(file).is_absolute() => {
            (Some(file.clone()), cmd, arg)
        }
        [cmd, arg] => (None, cmd, arg),
        _ => return None,
    };
    let owned = match (command_name.as_str(), param.as_str()) {
        ("brief", "--hook") if matches!(event, "SessionStart" | "UserPromptSubmit") => {
            python_command(&args) == command && *hook == entry(command, 5)
        }
        (cmd, name) if cmd == verb && name == agent => {
            !legacy_matcher
                && shell_words::join(&args) == command
                && *hook == entry(command, HOOK_TIMEOUT_SECS)
        }
        _ => return None,
    };
    Some((owned, db))
}

/// How many of our hooks a client has not seen in this form.
pub(super) fn added(before: &str, after: &str) -> usize {
    let parse = |text| serde_json::from_str::<Value>(text).unwrap_or_default();
    let (before, after) = (parse(before), parse(after));
    let events = after["hooks"].as_object().into_iter().flatten();
    events
        .map(|(event, groups)| {
            let known = before["hooks"][event].as_array();
            let groups = groups.as_array().into_iter().flatten();
            groups
                .filter(|g| known.is_none_or(|k| !k.contains(g)))
                .count()
        })
        .sum()
}

pub(super) fn settings(
    before: &str,
    agent: &str,
    bin: &str,
    db: Option<&str>,
    action: Action,
) -> Result<(Option<String>, Option<String>)> {
    let mut data = if before.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str::<Unique>(before)
            .context("invalid settings JSON")?
            .0
    };
    let original = data.clone();
    let root = data.as_object_mut().context("expected a JSON object")?;
    let remove = action == Action::Uninstall;
    if remove && !root.contains_key("hooks") {
        return Ok((None, None));
    }
    if !remove && let Some(disabled) = root.get("disableAllHooks") {
        ensure!(
            disabled == false,
            "hooks are disabled or disableAllHooks is invalid"
        );
    }
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("expected hooks to be an object")?;
    let mut pins = Vec::new();
    let mut positions = Vec::new();
    // Codex trusts a hook by its position, so new groups go after existing ones.
    let turns = hook_events(agent).iter().map(|&e| (e, None));
    let tools = tool_hooks(agent).iter().map(|&(e, m)| (e, Some(m)));
    for (event, matcher) in turns.chain(tools) {
        let verb = if matcher.is_some() { "_trail" } else { "_hook" };
        let mut position = None;
        if let Some(groups) = hooks.get_mut(event) {
            let groups = groups
                .as_array_mut()
                .with_context(|| format!("expected hooks.{event} to be an array"))?;
            for mut group in std::mem::take(groups) {
                let found = group.get("matcher").and_then(Value::as_str);
                let legacy = event == "SessionStart" && found == Some("^(startup|clear)$");
                let ours = legacy || (matcher.is_some() && found == matcher);
                let known = (ours || matcher.is_none())
                    && group
                        .as_object()
                        .is_some_and(|g| g.len() == 1 + usize::from(ours));
                let commands = group
                    .get_mut("hooks")
                    .and_then(Value::as_array_mut)
                    .with_context(|| format!("expected an array of handlers in hooks.{event}"))?;
                let count = commands.len();
                let mut edited = false;
                commands.retain(|hook| {
                    let Some((owned, pin)) = recognize(hook, agent, event, verb, legacy) else {
                        return true;
                    };
                    if !owned || !known {
                        edited = true;
                        return true;
                    }
                    pins.push(pin);
                    position.get_or_insert(groups.len());
                    false
                });
                if edited {
                    ensure!(
                        remove,
                        "edited Brain hook in {event}, review it before reinstalling"
                    );
                    eprintln!("Leaving edited Brain hook in {event}");
                }
                if count == 0 || !commands.is_empty() {
                    groups.push(group);
                }
            }
            if remove && groups.is_empty() && position.is_some() {
                hooks.shift_remove(event);
            }
        }
        positions.push((event, matcher, verb, position));
    }
    if db.is_none() && !remove && pins.windows(2).any(|pair| pair[0] != pair[1]) {
        bail!("conflicting database paths, specify --db before install");
    }
    let db = db.or_else(|| pins.first()?.as_deref());
    if remove {
        if !pins.is_empty() && hooks.is_empty() {
            root.shift_remove("hooks");
        }
    } else {
        for (event, matcher, verb, position) in positions {
            let words = std::iter::once(bin).chain(arguments(verb, agent, db));
            let handlers = json!([entry(&shell_words::join(words), HOOK_TIMEOUT_SECS)]);
            let group = match matcher {
                Some(tools) => json!({"matcher": tools, "hooks": handlers}),
                None => json!({"hooks": handlers}),
            };
            let groups = hooks
                .entry(event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .context("expected an event array")?;
            groups.insert(position.unwrap_or(groups.len()), group);
        }
    }
    if data == original {
        return Ok((None, db.map(String::from)));
    }
    let indent = before
        .lines()
        .find_map(|line| {
            let trimmed = line.trim_start_matches([' ', '\t']);
            (trimmed.starts_with('"') && trimmed != line)
                .then_some(&line[..line.len() - trimmed.len()])
        })
        .unwrap_or("  ");
    let mut buf = Vec::new();
    let format = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    data.serialize(&mut serde_json::Serializer::with_formatter(
        &mut buf, format,
    ))?;
    if before.is_empty() || before.ends_with('\n') {
        buf.push(b'\n');
    }
    Ok((Some(String::from_utf8(buf)?), db.map(String::from)))
}

// serde_json::Value alone silently drops earlier values for duplicate keys.
struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Value;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("settings JSON")
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_seq<S: de::SeqAccess<'de>>(self, mut seq: S) -> Result<Value, S::Error> {
                let mut items = Vec::new();
                while let Some(Unique(item)) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Value::Array(items))
            }
            fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
                let mut values = Map::new();
                while let Some((key, Unique(item))) = map.next_entry::<String, Unique>()? {
                    if values.insert(key, item).is_some() {
                        return Err(de::Error::custom("duplicate settings key"));
                    }
                }
                Ok(Value::Object(values))
            }
        }
        deserializer.deserialize_any(Visitor).map(Unique)
    }
}
