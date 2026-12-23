//! Handovers as text and Markdown. A read of the history has to know how large
//! it will be, so nothing here prints.
use crate::{policy, store::now};
use serde_json::Value;
use std::fmt::Write;

/// How a record is printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Json,
    Text,
    Markdown,
}

impl Form {
    pub fn print(self, v: &Value) -> String {
        if self == Self::Json {
            return format!("{v}\n");
        }
        let mut out = String::new();
        show(&mut out, v, self == Self::Markdown);
        out
    }

    pub fn size(self, v: &Value) -> usize {
        self.print(v).len()
    }

    /// What one more entry adds to a timeline.
    pub fn entry(self, v: &Value) -> usize {
        if self == Self::Json {
            return v.to_string().len() + 1;
        }
        let mut out = String::new();
        moment(&mut out, v, self == Self::Markdown);
        out.len()
    }
}

macro_rules! line {
    ($out:expr $(, $($arg:tt)*)?) => {
        let _ = writeln!($out $(, $($arg)*)?);
    };
}

pub fn label(v: &Value) -> String {
    let id = v["task"].as_str().unwrap_or("handover");
    let rev = v["revision"]
        .as_i64()
        .map(|n| format!(" r{n}"))
        .unwrap_or_default();
    format!("{id}{rev}")
}

pub fn summary(out: &mut String, v: &Value) {
    let status = v["status"]
        .as_str()
        .map(|s| format!(" · {s}"))
        .unwrap_or_default();
    // A request can have several lines, and a list one for each task.
    let line = |key: &str| {
        let words = v[key].as_str()?.split_whitespace();
        Some(words.collect::<Vec<_>>().join(" "))
    };
    let goal = line("goal").unwrap_or_default();
    line!(out, "{}{status} · {goal}", label(v));
    let age = v["updated_at"].as_i64().map(|at| policy::age(now() - at));
    let turn = v["last_turn"].as_str().filter(|t| v["status"] != *t);
    let facts = [
        v["age"].as_str().map(String::from).or(age),
        v["client"].as_str().map(String::from),
        turn.map(|t| format!("last turn {t}")),
    ];
    let facts: Vec<_> = facts.into_iter().flatten().collect();
    line!(out, "    {}", facts.join(" · "));
    for (key, name) in [("first_request", "first"), ("latest_request", "latest")] {
        if let Some(text) = line(key).filter(|t| *t != goal) {
            line!(out, "    {name}: {text}");
        }
    }
}

// Indented Markdown blocks keep prior agent text literal, including code fences.
fn show(out: &mut String, v: &Value, md: bool) {
    if let Some(choices) = v["options"].as_array() {
        line!(out, "Choose a task and run the command below it.");
        for c in choices {
            summary(out, c);
            line!(out, "    {}", c["open"].as_str().unwrap_or_default());
        }
        if let (Some(more), Some(list)) = (v["more"].as_u64(), v["list"].as_str()) {
            line!(out, "{more} more: {list}");
        }
        return;
    }
    if let Some(files) = v["transcripts"].as_array() {
        return pointers(out, v, files);
    }
    let title = label(v);
    let kind = v["kind"].as_str().unwrap_or("handover");
    let about = v["about"]
        .as_str()
        .unwrap_or("Verify the current request and checkout before acting.");
    if md {
        line!(out, "# Handover · {title}\n\n{kind} · {about}\n");
    } else {
        line!(out, "{title} · {kind}");
    }
    for (key, field) in [
        ("reason", "Review"),
        ("latest_request", "Latest request"),
        ("previous_request", "Previous request"),
        ("first_request", "First request"),
        ("first_request_shortened", "First one shortened"),
        ("turns", "Captured turns"),
        ("dropped", "Dropped turns"),
        ("files_edited", "Files edited"),
        ("files_edited_more", "More files edited"),
        ("last_command", "Last command"),
        ("dropped_tools", "Dropped tool calls"),
        ("trail_omitted", "Tool calls left out"),
        ("status", "Status"),
        ("goal", "Goal"),
        ("progress", "Saved progress"),
        ("reported_reply", "Reported reply"),
        ("excerpts_only", "Shortened text"),
        ("evidence", "Reported evidence"),
        ("next_step", "Next check"),
        ("unverified_next", "Unverified plan"),
        ("unblock_condition", "Unblock when"),
        ("source", "Source"),
        ("latest_source", "Last session"),
        ("head", "Recorded HEAD"),
        ("files", "Tracked files"),
        ("changed_files", "Changed files"),
        ("files_from_trail", "Edited, not named"),
        ("head_changed", "HEAD changed"),
        ("truncated", "Lists left out"),
        ("not_shown", "Not shown"),
        ("history", "Full history"),
    ] {
        let val = match &v[key] {
            Value::String(s) => s.clone(),
            Value::Array(a) if !a.is_empty() => a
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) if n.as_i64() != Some(0) => n.to_string(),
            edited @ Value::Object(_) if key == "files_from_trail" => files_seen(edited),
            call @ Value::Object(_) => format!(
                "{} ({})",
                call["command"].as_str().unwrap_or_default(),
                outcome(call)
            ),
            _ => continue,
        };
        let val = if key == "reason" {
            explain(&val).to_owned()
        } else {
            val.replace(char::is_control, " ")
        };
        if md {
            line!(out, "## {field}\n\n    {val}\n");
        } else {
            line!(out, "  {field:<19} {val}");
        }
    }
    // A turn token belongs to its session, and an exported file is no place for a
    // way to other people's session files.
    for (key, field) in [("turn", "Turn"), ("transcript", "Client transcripts")] {
        if !md && let Some(text) = v[key].as_str() {
            line!(out, "  {field:<19} {text}");
        }
    }
    let commands = [
        ("record", "The whole record"),
        ("full", "Every turn in full, page by page"),
        ("search", "Search"),
    ];
    for (key, name) in commands {
        if let Some(command) = v[key].as_str() {
            line!(out, "  {name}: {command}");
        }
    }
    if let Some(covers) = v["search_covers"].as_str() {
        line!(out, "  {covers}");
    }
    if let Some(n) = v["page_count"].as_u64() {
        line!(
            out,
            "\nThis outline has {n} pages. Each names the next one.\n"
        );
        for page in v["pages"].as_array().into_iter().flatten() {
            line!(out, "    {}", page.as_str().unwrap_or_default());
        }
    }
    if let Some(sources) = v["sources"].as_object().filter(|s| !s.is_empty()) {
        line!(out, "\nSessions:\n");
        for (key, source) in sources {
            line!(out, "    {key} {}", source.as_str().unwrap_or_default());
        }
        line!(out);
    }
    let hits = v["hits"].as_array();
    if let Some(entries) = v["timeline"].as_array().or(hits) {
        let name = match hits {
            Some(_) => "Found",
            None if v["outline"] == true => "Outline",
            None => "Timeline",
        };
        line!(
            out,
            "{}",
            if md {
                format!("## {name}\n")
            } else {
                format!("\n{name}\n")
            }
        );
        for entry in entries {
            moment(out, entry, md);
        }
        if entries.is_empty() {
            let what = if hits.is_some() {
                "This text was not found in what is stored."
            } else {
                "No turns or checkpoints on record."
            };
            line!(out, "{what}");
        }
    }
    if let Some(more) = v["more_turns"].as_u64().filter(|n| *n > 0) {
        line!(out, "{} more", policy::turns(more as usize));
    }
    if let Some(text) = v["not_searched"].as_str() {
        line!(out, "{text}");
    }
    if let Some(rest) = v["rest"].as_str() {
        let name = if v["outline"] == true {
            "The next page"
        } else {
            "The rest"
        };
        line!(out, "{name}: {rest}");
    } else if let Some(turns) = v["rest_turns"].as_str() {
        line!(out, "Not shown: turns {turns}");
    }
}

/// The edited files that a checkpoint did not name, with what became of them.
pub fn files_seen(v: &Value) -> String {
    let changed = v["changed"].as_array();
    let names = v["files"].as_array().into_iter().flatten();
    let mut all: Vec<_> = names
        .filter_map(|name| {
            let differs = changed.is_some_and(|c| c.contains(name));
            Some(format!(
                "{}{}",
                name.as_str()?,
                if differs { " (changed since)" } else { "" }
            ))
        })
        .collect();
    if let Some(more) = v["more"].as_u64().filter(|n| *n > 0) {
        all.push(format!("{more} more"));
    }
    all.join(", ")
}

/// Where the clients keep their own files, with what a stat says about each now.
fn pointers(out: &mut String, v: &Value, files: &[Value]) {
    line!(out, "{} · transcripts", label(v));
    line!(out, "  {}", v["about"].as_str().unwrap_or_default());
    for f in files {
        let size = |key: &str| match f[key].as_u64() {
            Some(n) => format!("{n} bytes"),
            None => "no file".into(),
        };
        let now = match f["exists"].as_bool() {
            Some(true) => size("size"),
            Some(false) => "missing".into(),
            None => "cannot tell".into(),
        };
        let at = utc(f["recorded_at"].as_i64().unwrap_or(0));
        line!(out, "\n{}", f["source"].as_str().unwrap_or_default());
        line!(
            out,
            "  Path      {}",
            f["path"].as_str().unwrap_or_default()
        );
        line!(out, "  Recorded  {} at {at}", size("recorded_size"));
        line!(out, "  Now       {now}");
    }
    if files.is_empty() {
        line!(out, "\nNo client named a session file for this task.");
    }
}

/// How a tool call went, as far as the client said.
fn outcome(call: &Value) -> String {
    let phase = call["phase"].as_str().unwrap_or("unknown");
    let mut text = match &call["exit"] {
        Value::Null => phase.into(),
        Value::Number(code) => format!("{phase}, exit {code}"),
        _ => format!("{phase}, exit unknown"),
    };
    if call["omitted"] == true {
        text += ", arguments omitted";
    }
    text
}

/// What was done in a turn, in short.
fn digest(did: &Value) -> Vec<String> {
    let number = |key: &str| did[key].as_u64().filter(|n| *n > 0);
    let mut all = Vec::new();
    if let Some(n) = number("commands") {
        let failed = number("failures").map(|n| format!(", {n} failed"));
        all.push(format!("{n} commands{}", failed.unwrap_or_default()));
    }
    let names = did["files"].as_array().into_iter().flatten();
    let mut files: Vec<_> = names.filter_map(Value::as_str).map(String::from).collect();
    files.extend(number("files_more").map(|n| format!("{n} more")));
    if !files.is_empty() {
        all.push(format!("edited {}", files.join(", ")));
    }
    if !did["incomplete"].is_null() {
        all.push("some calls are gone".into());
    }
    all
}

/// Entries that stand for several others, and hits of a search.
fn other(v: &Value) -> Option<(Vec<String>, Vec<String>)> {
    let time = |key: &str| utc(v[key].as_i64().unwrap_or(0));
    let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
    let count = v["count"].as_u64().unwrap_or(0);
    let source = v["source"].as_str().or(v["by"].as_str()).map(String::from);
    if v["in"].is_string() {
        let mut title = vec![time("at"), format!("Turn {}", v["turn"]), text("in")];
        title.extend(
            v["places"]
                .as_u64()
                .filter(|n| *n > 1)
                .map(|n| format!("{n} places")),
        );
        title.extend(source);
        return Some((title, vec![text("text")]));
    }
    Some(match v["type"].as_str()? {
        "dropped" => {
            let turns = format!("Turns {}", text("turns"));
            (vec![turns, format!("{count} dropped")], vec![])
        }
        "tools" => {
            let mut title = vec![format!("After turn {}, in no turn on record", v["after"])];
            title.extend(source);
            (title, vec![])
        }
        _ => return None,
    })
}

/// What an outline adds to an entry: what was done, and how to read it all.
fn close(out: &mut String, v: &Value, md: bool) {
    let indent = if md { "    " } else { "  " };
    let did = if v["did"].is_object() { &v["did"] } else { v };
    let mut lines = Vec::new();
    if v["type"] == "turn" || v["type"] == "tools" || v["did"].is_object() {
        lines.extend(
            digest(did)
                .into_iter()
                .map(|line| format!("did       {line}")),
        );
    }
    for key in ["failed", "last"] {
        for ran in did[key].as_array().into_iter().flatten() {
            let command = ran["command"].as_str().unwrap_or_default();
            lines.push(format!("{key:<9} {command} ({})", outcome(ran)));
        }
    }
    if did["shortened"] == true && v["did"].is_object() {
        lines.push("last      more than is listed here".into());
    }
    lines.extend(
        v["read"]
            .as_str()
            .map(|command| format!("read      {command}")),
    );
    for line in lines {
        line!(out, "{indent}{}", line.replace(char::is_control, " "));
    }
    line!(out);
}

/// One entry of a timeline, an outline or a search.
fn moment(out: &mut String, v: &Value, md: bool) {
    let text = |key: &str| v[key].as_str().map(|s| s.replace(char::is_control, " "));
    if let Some((title, lines)) = other(v) {
        let title = title.join(" · ");
        line!(out, "{}", if md { format!("### {title}\n") } else { title });
        for line in lines {
            let line = line.replace(char::is_control, " ");
            line!(out, "{}{line}", if md { "    " } else { "  " });
        }
        return close(out, v, md);
    }
    if v["type"] == "tool" {
        let mut what: Vec<_> = text("command").into_iter().collect();
        let files = v["files"].as_array().into_iter().flatten();
        what.extend(files.filter_map(Value::as_str).map(String::from));
        if v["outside"] == true {
            what.push("a file outside the checkout".into());
        }
        if what.is_empty() {
            what.push("a file whose name was left out".into());
        }
        let what = what.join(", ").replace(char::is_control, " ");
        let time = utc(v["at"].as_i64().unwrap_or(0));
        let mut title = vec![time, text("tool").unwrap_or_default(), outcome(v)];
        title.extend(text("source"));
        if v["shortened"] == true {
            title.push("shortened".into());
        }
        let title = title.join(" · ");
        if md {
            line!(out, "### {title}\n\n    {what}\n");
        } else {
            line!(out, "{title}\n  {what}\n");
        }
        return;
    }
    let kind = match (v["revision"].as_i64(), v.get("request")) {
        (Some(n), _) => format!("Checkpoint r{n}"),
        (None, Some(_)) => "Request".into(),
        (None, None) => "Continued without a new request".into(),
    };
    let mut title = vec![utc(v["at"].as_i64().unwrap_or(0)), kind];
    title.extend(v["turn"].as_u64().map(|n| format!("turn {n}")));
    title.extend(
        ["status", "end", "source", "by"]
            .into_iter()
            .filter_map(text),
    );
    for key in ["shortened", "truncated"] {
        if v[key] == true {
            title.push(key.into());
        }
    }
    let title = title.join(" · ");
    line!(out, "{}", if md { format!("### {title}\n") } else { title });
    for key in ["request", "reply", "progress", "evidence"] {
        if let Some(value) = text(key) {
            line!(out, "{}{key:<9} {value}", if md { "    " } else { "  " });
        }
    }
    close(out, v, md);
}

/// Days to a calendar date, after Howard Hinnant's civil_from_days.
fn utc(ms: i64) -> String {
    let (days, secs) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000) / 1000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (secs / 3600, secs / 60 % 60, secs % 60);
    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn explain(reason: &str) -> &str {
    match reason {
        "blocked" => "The task is blocked.",
        "completed" => "This task is already complete.",
        "files_changed" => "Named files changed or are unreadable. Inspect the diff.",
        "head_changed" => "The recorded Git commit differs from this checkout.",
        "head_unknown" => "Git HEAD could not be verified.",
        "no_files_tracked" => "The writer did not name files to check.",
        "unverified_checkpoint" => "This revision has no current turn information.",
        "newer_request" => "A later request supersedes the recorded next step.",
        "newer_unanswered_request" => "The newer request has no confirmed answer.",
        "interrupted" => "The previous agent was interrupted.",
        "unanswered_request" => "The latest request has no confirmed answer.",
        "unconfirmed_turn" => "The answer could not be matched to a user turn.",
        "incomplete_capture" => "Some context is missing or was deliberately omitted.",
        "concurrent_work" => "Two sessions diverged. Review both handovers.",
        "missed_event" => {
            "A hook failed to record work. Check the source session, then run brain install --here."
        }
        "open_full_record" => "Read the full handover by task ID.",
        _ => reason,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn times_read_as_calendar_dates() {
        for (secs, text) in [
            (0, "1970-01-01 00:00:00 UTC"),
            (951_782_400, "2000-02-29 00:00:00 UTC"),
            (1_735_689_599, "2024-12-31 23:59:59 UTC"),
            (4_107_542_400, "2100-03-01 00:00:00 UTC"),
        ] {
            assert_eq!(super::utc(secs * 1000), text);
        }
    }
}
