//! Parse with the embedded Usage specification. No runtime file or subprocess lookup.
use crate::policy;
use anyhow::{Result, anyhow, bail, ensure};
use std::path::PathBuf;
use usage::{
    Parser, Spec, SpecCommand,
    error::UsageErr,
    parse::{ParseOutput, ParseValue, TokenRole},
};

const SPEC: &str = include_str!("../brain.usage.kdl");

pub struct Args(ParseOutput);

impl Args {
    pub fn parse(argv: &[String]) -> Result<Option<Self>> {
        let mut spec: Spec = SPEC
            .parse()
            .map_err(|e| anyhow!("invalid embedded spec: {e}"))?;
        spec.version = Some(env!("CARGO_PKG_VERSION").into());
        let args = Parser::new(&spec)
            .without_running_commands()
            .explain(argv)
            .map_err(|e| {
                // The parser took the text to search for as options.
                let mut pairs = argv.windows(2);
                let text = pairs.find_map(|w| (w[0] == "--search").then_some(&w[1]));
                match text.filter(|t| t.starts_with('-') && !t.starts_with("--")) {
                    Some(text) => anyhow!("{e}. Write --search={text} to search for that"),
                    None => anyhow!("{e}"),
                }
            })?;
        for err in &args.errors {
            match err {
                UsageErr::Version(version) => {
                    println!("brain {version}");
                    return Ok(None);
                }
                UsageErr::Help(_) => {
                    let command = match argv {
                        [.., help, topic]
                            if help == "help"
                                && args.cmd.name == spec.cmd.name
                                && !topic.starts_with('-') =>
                        {
                            spec.cmd
                                .find_subcommand(topic)
                                .ok_or_else(|| anyhow!("unknown command {topic}"))?
                        }
                        _ => &args.cmd,
                    };
                    help(&spec, command);
                    return Ok(None);
                }
                _ => {}
            }
        }
        if let Some(first) = args.errors.first() {
            bail!("{first}");
        }
        let mut names = std::collections::HashSet::new();
        for role in args.tokens.iter().flat_map(|t| &t.roles) {
            if let TokenRole::Flag { flag, spelling, .. } = role
                && !flag.var
            {
                ensure!(
                    names.insert(&flag.name),
                    "{spelling} can only be supplied once"
                );
            }
        }
        let args = Self(args);
        if args.has("usage-spec") {
            println!("version \"{}\"", env!("CARGO_PKG_VERSION"));
            print!("{SPEC}");
            return Ok(None);
        }
        if args.has("policy") {
            println!("{}", serde_json::to_string_pretty(&policy::json())?);
            return Ok(None);
        }
        Ok(Some(args))
    }

    pub fn command(&self) -> &str {
        &self.0.cmd.name
    }

    /// Both positional arguments and flags have unique names in the spec.
    fn value(&self, key: &str) -> Option<&ParseValue> {
        self.0
            .flags
            .iter()
            .find(|(f, _)| f.name == key)
            .map(|(_, v)| v)
            .or_else(|| {
                self.0
                    .args
                    .iter()
                    .find(|(a, _)| a.name == key)
                    .map(|(_, v)| v)
            })
    }

    pub fn has(&self, key: &str) -> bool {
        matches!(self.value(key), Some(ParseValue::Bool(true)))
    }
    pub fn text(&self, key: &str) -> Option<&str> {
        self.value(key)?.try_as_string_ref().map(String::as_str)
    }
    pub fn required(&self, key: &str) -> Result<&str> {
        self.text(key).ok_or_else(|| anyhow!("missing {key}"))
    }
    pub fn integer(&self, key: &str) -> Result<Option<i64>> {
        self.text(key)
            .map(|s| {
                let n = s
                    .parse::<i64>()
                    .map_err(|_| anyhow!("--{key} must be an integer"))?;
                ensure!(n >= 0, "--{key} cannot be negative");
                Ok(n)
            })
            .transpose()
    }
    pub fn files(&self) -> Option<Vec<PathBuf>> {
        match self.value("file")? {
            ParseValue::MultiString(paths) => Some(paths.iter().map(PathBuf::from).collect()),
            ParseValue::String(path) => Some(vec![path.into()]),
            _ => None,
        }
    }
}

fn help(spec: &Spec, cmd: &SpecCommand) {
    let root = cmd.name == spec.cmd.name;
    if root {
        println!(
            "{}\n\n  brain [--db <path>] [command]\n",
            spec.about.as_deref().unwrap_or("")
        );
        for c in cmd.subcommands.values().filter(|c| !c.hide) {
            println!("  {:<20}{}", c.name, c.help.as_deref().unwrap_or(""));
        }
        println!("\nWith no command, brain lists this project's open handovers.\n");
    } else {
        let pos = cmd
            .args
            .iter()
            .map(|a| a.usage())
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "{}\n\n  brain {}{} [options]\n",
            cmd.help.as_deref().unwrap_or(""),
            cmd.name,
            if pos.is_empty() {
                pos
            } else {
                format!(" {pos}")
            }
        );
    }
    for flag in cmd
        .flags
        .iter()
        .chain(spec.cmd.flags.iter().filter(|f| !root && f.global))
    {
        println!(
            "  {:<23}{}",
            flag.usage(),
            flag.help.as_deref().unwrap_or("")
        );
    }
    println!("  {:<23}Show help", "-h --help");
    if cmd.name == "checkpoint" {
        println!("\nSupply --goal on creation, --expect on updates, and --progress on every save.");
        println!(
            "Use --next while active or blocked. Completion requires --evidence and is final."
        );
        println!(
            "Without --file, a save keeps the files named before, up to {}. Others that were edited are only listed as evidence.",
            policy::count(policy::MAX_FILES)
        );
        println!(
            "Longest text in characters: --goal {}, --progress {}, --next {}, --evidence {}.",
            policy::GOAL_LIMIT,
            policy::PROGRESS_LIMIT,
            policy::NEXT_LIMIT,
            policy::EVIDENCE_LIMIT
        );
    }
    if root {
        println!("  {:<23}Print version\n", "-V --version");
        println!(
            "Start here\n  brain install --claude --codex --pi --here\n  brain resume --json\n  brain checkpoint retries --goal 'Fix retries' --progress 'Added a test' --next 'Run it'"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(input: &[&str]) -> Result<Args> {
        Args::parse(&input.iter().map(|s| s.to_string()).collect::<Vec<_>>())?
            .ok_or_else(|| anyhow!("unexpected help"))
    }
    #[test]
    fn repeated_files_and_global_db() -> Result<()> {
        let a = parse(&[
            "brain",
            "--db",
            "/my db",
            "checkpoint",
            "trial",
            "--file",
            "a b",
            "--file",
            "c",
            "--progress",
            "ok",
        ])?;
        assert_eq!(a.command(), "checkpoint");
        assert_eq!(a.text("task"), Some("trial"));
        assert_eq!(a.files(), Some(vec!["a b".into(), "c".into()]));
        assert_eq!(a.text("db"), Some("/my db"));
        assert_eq!(parse(&["brain"])?.command(), "brain");
        Ok(())
    }
    #[test]
    fn rejects_incomplete_commands() {
        for a in [
            &["brain", "--db", "a", "--db=b", "resume"][..],
            &["brain", "resume", "--json", "--json"],
            &["brain", "checkpoint", "new"][..],
            &["brain", "resume", "--path"],
            &["brain", "search", "foo"],
            &["brain", "_hook", "unknown"],
            &[
                "brain",
                "checkpoint",
                "one",
                "--status",
                "skip",
                "--progress",
                "a",
            ],
        ] {
            assert!(parse(a).is_err(), "{a:?}");
        }
    }
}
