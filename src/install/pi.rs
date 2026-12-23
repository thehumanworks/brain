//! Recognize complete templates, including those of earlier releases.
//! The filename by itself does not establish ownership.
use super::{arguments, fingerprint};
use anyhow::{Result, ensure};
use std::path::Path;

const TEMPLATE: &str = include_str!("../../integrations/pi/brain-brief.ts");
const LEGACY_BIN: &str = "const BRAIN = process.env.BRAIN_BIN || ";
const LEGACY_02: &str = "5d992aa1e2d1a536578928ca7feea002f42675dcf38b6b757279afcc0c190e2c";
const LEGACY_03: &str = "7b31f8eb5e3f78b4cfb133029fd693fb5b16ca54923e76506e1ab2f6e50d7757";
const LEGACY_04: &str = "9eb8df23034e8d0bc94e1c67e168384ff795359a07f0b7c97dd4eb49c2b9ee18";
const LEGACY_05: &str = "386bc6d0db4fa586f5ea4b50b0473a7dbaf936221934a266b44b90538eeff8fa";

pub(super) fn render(bin: &str, db: Option<&str>) -> Result<String> {
    const MARKER: &str = "const BRAIN = \"brain\";\nconst ARGS = [\"_hook\", \"pi\"];";
    ensure!(TEMPLATE.contains(MARKER), "missing Pi command template");
    let cmd = format!(
        "const BRAIN = {};\nconst ARGS = {};",
        serde_json::to_string(bin)?,
        serde_json::to_string(&arguments("_hook", "pi", db))?
    );
    Ok(TEMPLATE.replacen(MARKER, &cmd, 1))
}

fn assignment<'a>(source: &'a str, prefix: &str) -> Option<&'a str> {
    source
        .lines()
        .find_map(|line| line.strip_prefix(prefix)?.strip_suffix(';'))
}

pub(super) fn owned(source: &str) -> Option<Option<String>> {
    let legacy = source.lines().any(|line| line.starts_with(LEGACY_BIN));
    let raw_bin = assignment(source, if legacy { LEGACY_BIN } else { "const BRAIN = " })?;
    let bin: String = serde_json::from_str(raw_bin).ok()?;
    if !Path::new(&bin).is_absolute() || !Path::new(&bin).ends_with("brain") {
        return None;
    }
    let raw_args = assignment(source, "const ARGS = ");
    let args: Vec<String> = serde_json::from_str(raw_args.unwrap_or("[]")).ok()?;
    let db = match args.as_slice() {
        [flag, path, _, _] if flag == "--db" && Path::new(path).is_absolute() => Some(path.clone()),
        [_, _] | [] => None,
        _ => return None,
    };
    if !legacy && render(&bin, db.as_deref()).ok()? == source {
        return Some(db);
    }
    let mut original = source.replacen(raw_bin, "\"brain\"", 1);
    if let Some(raw) = raw_args {
        let (last, plain) = if legacy {
            (["brief", "--hook"], r#"["brief", "--hook"]"#)
        } else {
            (["_hook", "pi"], r#"["_hook", "pi"]"#)
        };
        if !args.ends_with(&last.map(String::from)) {
            return None;
        }
        original = original.replacen(raw, plain, 1);
    }
    matches!(
        fingerprint(&original).as_str(),
        LEGACY_02 | LEGACY_03 | LEGACY_04 | LEGACY_05
    )
    .then_some(db)
}
