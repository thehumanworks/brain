//! Install per-user adapters. Project enrollment is separate and always explicit.
mod hooks;
mod pi;

use anyhow::{Context, Result, bail, ensure};
use blake2::{Blake2b, Digest, digest::consts::U32};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::{env, fs, io};
use tempfile::NamedTempFile;

/// Name, current text and the digests of what 0.4.0 and 0.5.0 installed.
const SKILLS: [(&str, &str, [&str; 2]); 2] = [
    (
        "brain-resume",
        include_str!("../skills/brain-resume/SKILL.md"),
        [
            "b9c2b197db91a9ebb03eb28d4074464ff47cf0df376e46e0df597e0a654d25aa",
            "8943e9cc4cac8be16e10ed420a804c226932a088864733dbe7dc2be0866a8e45",
        ],
    ),
    (
        "brain-checkpoint",
        include_str!("../skills/brain-checkpoint/SKILL.md"),
        [
            "5e45d348041b59eb3757fcb30b14d1e9d3643c4611a872273b27a7fb6631192a",
            "c8d6be60788bd950ab821e2ac057cd433f152978a3d152e247dcb03797cf0377",
        ],
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Check,
    Uninstall,
}

fn from_env(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn executable() -> Result<PathBuf> {
    let current = env::current_exe()?.canonicalize()?;
    // Prefer a stable profile path when Nix would otherwise pin one store generation.
    if current.starts_with("/nix/store")
        && let Some(paths) = env::var_os("PATH")
        && let Some(profile) = env::split_paths(&paths)
            .filter(|p| p.is_absolute() && !p.starts_with("/nix/store"))
            .map(|p| p.join("brain"))
            .find(|p| p.canonicalize().as_ref().ok() == Some(&current))
    {
        return Ok(profile);
    }
    Ok(current)
}

/// Recognizes a file from an earlier release without shipping its text.
fn fingerprint(text: &str) -> String {
    format!("{:x}", Blake2b::<U32>::digest(text.as_bytes()))
}

fn path_text(path: &Path) -> Result<&str> {
    let text = path.to_str().context("hook paths must be UTF-8")?;
    ensure!(
        !text.contains(char::is_control),
        "invalid control character in hook path"
    );
    Ok(text)
}

fn arguments<'a>(verb: &'a str, agent: &'a str, db: Option<&'a str>) -> Vec<&'a str> {
    let mut args = Vec::new();
    if let Some(db) = db {
        args.extend(["--db", db]);
    }
    args.extend([verb, agent]);
    args
}

/// Discover agents by default. Explicit selectors also install into new homes.
/// Return the shared database pin, so --here enrolls the same journal as the hooks.
pub fn run(
    action: Action,
    harnesses: &[&str],
    db: Option<&Path>,
    quiet: bool,
    here: bool,
) -> Result<Option<PathBuf>> {
    let home = from_env("HOME").context("HOME is not set")?;
    if action != Action::Uninstall {
        let service = from_env("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home.join(".config"))
            .join("systemd/user/brain.service");
        let plist = home.join("Library/LaunchAgents/local.brain.plist");
        for old in [service, plist] {
            if old.is_file() {
                eprintln!(
                    "Found a possible legacy watcher at {}. Check its owner and retire it with the previous installer or Home Manager. Left unchanged.",
                    old.display()
                );
            }
        }
    }
    let bin = executable()?;
    let db = db.map(std::path::absolute).transpose()?;
    let db = db.as_deref().map(path_text).transpose()?;
    let mut failed = false;
    let mut plans = Vec::new();
    for (agent, key, default) in [
        ("claude", "CLAUDE_CONFIG_DIR", ".claude"),
        ("codex", "CODEX_HOME", ".codex"),
        ("pi", "PI_CODING_AGENT_DIR", ".pi/agent"),
    ] {
        if !harnesses.is_empty() && !harnesses.contains(&agent) {
            continue;
        }
        let dir = from_env(key).unwrap_or_else(|| home.join(default));
        if harnesses.is_empty() && action != Action::Uninstall && !dir.is_dir() {
            if !quiet {
                println!(
                    "{agent:<8} skipped {} (use --{agent} to install)",
                    dir.display()
                );
            }
            continue;
        }
        match plan(agent, action, &dir, path_text(&bin)?, db) {
            Ok(plan) => plans.push(plan),
            Err(error) => {
                failed = true;
                eprintln!("{agent:<8} {error:#}");
            }
        }
    }
    if plans.is_empty() && !failed && action != Action::Uninstall {
        bail!("no clients detected, select --claude, --codex or --pi");
    }
    let conflict = plans.windows(2).any(|pair| pair[0].db != pair[1].db);
    if conflict {
        if here || action == Action::Check {
            bail!("selected harnesses use different databases, specify --db before install");
        }
        eprintln!("Selected harnesses use different databases. Keeping their existing paths.");
    }
    if here {
        ensure!(
            !failed,
            "resolve the harness settings before changing enrollment"
        );
    }
    let pinned = if conflict {
        None
    } else {
        plans.first().and_then(|p| p.db.clone())
    };
    for plan in plans {
        let agent = plan.agent;
        if let Err(error) = plan.apply(action, quiet) {
            failed = true;
            eprintln!("{agent:<8} {error:#}");
        }
    }
    ensure!(!failed, "one or more harnesses need attention");
    Ok(pinned)
}

struct Plan {
    agent: &'static str,
    edits: Vec<FileEdit>,
    db: Option<PathBuf>,
}

fn plan(
    agent: &'static str,
    action: Action,
    dir: &Path,
    bin: &str,
    db: Option<&str>,
) -> Result<Plan> {
    let mut edits = Vec::new();
    let effective_db;
    if agent == "pi" {
        let mut extension = FileEdit::load(dir.join("extensions/brain-brief.ts"))?;
        let pinned = extension.before.as_deref().and_then(pi::owned);
        let db = db.or_else(|| pinned.as_ref()?.as_deref());
        effective_db = db.map(PathBuf::from);
        let expected = pi::render(bin, db)?;
        extension.managed(action, pinned.is_some(), expected)?;
        edits.push(extension);
    } else {
        if agent == "codex" && action != Action::Uninstall {
            hooks::check_codex(&dir.join("config.toml"))?;
        }
        let filename = if agent == "codex" {
            "hooks.json"
        } else {
            "settings.json"
        };
        let mut settings = FileEdit::load(dir.join(filename))?;
        let text = settings.before.as_deref().unwrap_or("");
        let (updated, db) = hooks::settings(text, agent, bin, db, action)
            .with_context(|| format!("check {}", settings.path.display()))?;
        effective_db = db.map(PathBuf::from);
        if let Some(updated) = updated {
            settings.after = Some(updated);
        }
        edits.push(settings);
    }
    // Pi also scans ~/.agents/skills. Keep each copy scoped to its own client
    // to avoid duplicate names and let integrations be removed independently.
    let skills = dir.join("skills");
    for (name, content, released) in SKILLS {
        let skill = skills.join(name);
        if skills.is_symlink() || skill.is_symlink() || skill.join("SKILL.md").is_symlink() {
            if action == Action::Uninstall {
                eprintln!("Leaving linked skill {}", skill.display());
                continue;
            }
            bail!("leaving linked skill {}", skill.display());
        }
        let mut file = FileEdit::load(skill.join("SKILL.md"))?;
        let before = file.before.as_deref();
        let owned =
            before.is_some_and(|text| text == content || released.contains(&&*fingerprint(text)));
        file.managed(action, owned, content.to_owned())?;
        edits.push(file);
    }

    Ok(Plan {
        agent,
        edits,
        db: effective_db,
    })
}

impl Plan {
    fn apply(mut self, action: Action, quiet: bool) -> Result<()> {
        let agent = self.agent;
        let adapter = self.edits[0].path.clone();
        let hooks = &self.edits[0];
        let text = |t: &Option<String>| t.clone().unwrap_or_default();
        let fresh = hooks::added(&text(&hooks.before), &text(&hooks.after));
        if action != Action::Check {
            for edit in &self.edits {
                if edit.before.is_some() && edit.before != edit.after {
                    ensure!(
                        !edit.path.metadata()?.permissions().readonly(),
                        "read-only file {}",
                        edit.path.display()
                    );
                }
            }
        }
        // Installing the adapter last avoids enabling it when a skill cannot be written.
        if action == Action::Install {
            self.edits.reverse();
        }
        let mut changed = false;
        for edit in self.edits {
            if edit.before != edit.after {
                if action == Action::Check {
                    let issue = if edit.before.is_none() {
                        "missing"
                    } else {
                        "out of date"
                    };
                    bail!(
                        "{issue} {} (run brain install --{agent})",
                        edit.path.display()
                    );
                }
                edit.write()
                    .with_context(|| format!("cannot update {}", edit.path.display()))?;
                changed = true;
            }
        }
        if !quiet || changed {
            let state = match (action, changed) {
                (Action::Uninstall, true) => "removed",
                (Action::Uninstall, false) => "nothing to remove",
                (Action::Install, true) => "installed",
                _ => "up to date",
            };
            let kind = if agent == "pi" { "extension" } else { "hooks" };
            println!(
                "{agent:<8} {state} {kind} and CLI skills ({})",
                adapter.display()
            );
            if let Some(path) = self.db
                && action != Action::Uninstall
            {
                println!("         Database {}", path.display());
            }
            if agent == "codex" && action == Action::Install && fresh > 0 {
                println!(
                    "         New or changed hook commands: {fresh}. Codex runs them only after you approve them in /hooks."
                );
            }
        }
        Ok(())
    }
}

struct FileEdit {
    path: PathBuf,
    before: Option<String>,
    after: Option<String>,
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            ensure!(
                meta.is_file(),
                "expected a regular file, leaving it unchanged"
            );
            Ok(Some(fs::read_to_string(path)?))
        }
    }
}

impl FileEdit {
    fn load(path: PathBuf) -> Result<Self> {
        let before = read(&path).with_context(|| format!("cannot read {}", path.display()))?;
        Ok(Self {
            path,
            after: before.clone(),
            before,
        })
    }

    fn managed(&mut self, action: Action, owned: bool, expected: String) -> Result<()> {
        if self.before.is_some() && !owned {
            if action == Action::Uninstall {
                eprintln!(
                    "Leaving edited or unrecognized file {}",
                    self.path.display()
                );
                return Ok(());
            }
            bail!(
                "leaving edited or unrecognized file {}",
                self.path.display()
            );
        }
        self.after = (action != Action::Uninstall).then_some(expected);
        Ok(())
    }

    fn unchanged(&self) -> Result<()> {
        ensure!(
            read(&self.path)? == self.before,
            "changed during install, leaving it unchanged"
        );
        Ok(())
    }

    fn write(&self) -> Result<()> {
        let parent = self.path.parent().context("missing settings directory")?;
        if let Some(content) = &self.after {
            fs::create_dir_all(parent)?;
            let mut tmp = NamedTempFile::new_in(parent)?;
            tmp.write_all(content.as_bytes())?;
            if self.before.is_some() {
                let permissions = fs::metadata(&self.path)?.permissions();
                ensure!(!permissions.readonly(), "read-only settings");
                tmp.as_file().set_permissions(permissions)?;
                self.unchanged()?;
                tmp.persist(&self.path)?;
            } else {
                tmp.persist_noclobber(&self.path)?;
            }
        } else {
            self.unchanged()?;
            fs::remove_file(&self.path)?;
            if self.path.ends_with("SKILL.md") {
                // A user may have put other files alongside the skill.
                let _ = fs::remove_dir(parent);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_plan_never_overwrites_a_concurrent_edit() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("settings.json");
        for existing in [false, true] {
            if existing {
                fs::write(&path, "old")?;
            }
            let mut edit = FileEdit::load(path.clone())?;
            edit.after = Some("planned".into());
            fs::write(&path, "changed while installing")?;
            assert!(edit.write().is_err());
            assert_eq!(fs::read_to_string(&path)?, "changed while installing");
            fs::remove_file(&path)?;
        }
        Ok(())
    }
}
