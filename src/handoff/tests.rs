//! Rust-side interleavings corresponding to formal/Handover.tla. The store and
//! hook parser are real. open_with supplies a deterministic scheduling point.
use super::*;
use crate::{policy, project::tests::git};
use proptest::prelude::*;
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Barrier,
    thread,
    time::Duration,
};
use tempfile::TempDir;

fn hook(store: &Store, harness: &str, input: impl Read) -> Option<String> {
    super::hook(store, harness, input).map(|out| out.to_string())
}

fn timeline(store: &Store, p: &Project, task: &str) -> Result<Value> {
    past(store, p, task, &Past::Timeline(None), Form::Json)
}

struct Fixture {
    _dir: TempDir,
    store: Store,
    p: Project,
}

impl Fixture {
    fn new(git_repo: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir(&root).unwrap();
        if git_repo {
            git(&root, &["init", "-q"]);
            fs::write(root.join("input"), "1").unwrap();
            git(&root, &["add", "input"]);
            git(&root, &["commit", "-qm", "init"]);
        }
        let p = Project::discover(&root).unwrap();
        let store = Store::resolve(dir.path().join("db").to_str()).unwrap();
        store.enroll(&p, true).unwrap();
        Self {
            _dir: dir,
            store,
            p,
        }
    }

    /// The lookup offered for an event. The one-time reminder has its own test.
    fn event(&self, id: &str, name: &str, turn: u8, text: &str) -> Option<String> {
        self.output(id, name, turn, text)
            .filter(|s| s.contains(" --open "))
    }
    fn output(&self, id: &str, name: &str, turn: u8, text: &str) -> Option<String> {
        if name == "UserPromptSubmit" {
            // A call belongs to the turn that had begun by its millisecond. No
            // user is as fast as a test.
            std::thread::sleep(Duration::from_millis(2));
        }
        let e = json!({"hook_event_name":name,"cwd":self.p.cwd,"session_id":id,"source":"startup",
            "turn_id":format!("t{turn}"),"prompt":text,"last_assistant_message":text});
        hook(&self.store, "codex", e.to_string().as_bytes())
    }
    fn submit(&self, turn: u8, text: &str) {
        assert!(
            self.event("sender", "UserPromptSubmit", turn, text)
                .is_none()
        );
    }
    fn offer(&self, id: &str) -> String {
        assert!(self.event(id, "SessionStart", 0, "").is_none());
        let pointer = self.event(id, "UserPromptSubmit", 1, "continue").unwrap();
        let v: Value = serde_json::from_str(&pointer).unwrap();
        let line = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .lines()
            .last()
            .unwrap();
        let args = shell_words::split(line).unwrap();
        args[args.len() - 2].clone()
    }
    fn get(&self, id: &str) -> Value {
        self.get_as(&format!("codex:{id}"))
    }
    fn get_as(&self, source: &str) -> Value {
        current(&self.store, &self.p, source).unwrap().unwrap()
    }
    fn note(&self, handle: &str) -> Note {
        let db = self.store.existing(false).unwrap().unwrap();
        Note::read(&db, &self.p, handle, now()).unwrap().unwrap()
    }
    /// The only task's timeline.
    fn timeline(&self) -> Vec<Value> {
        let rows = list(&self.store, &self.p).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        let all = timeline(&self.store, &self.p, rows[0]["task"].as_str().unwrap()).unwrap();
        all["timeline"].as_array().unwrap().clone()
    }
    fn open(&self, id: &str) -> Value {
        let reference = self.offer(id);
        open(
            &self.store,
            &self.p,
            &reference,
            Some(&format!("codex:{id}")),
        )
        .unwrap()
        .unwrap()
    }
    fn save(&self, expect: i64, turn: Option<&str>) -> Result<Checkpoint> {
        let update = Save {
            task: "retries".into(),
            expect,
            source: Some("codex:sender".into()),
            goal: Some("Fix retries".into()),
            progress: "One check passed".into(),
            next_step: Some("Roll out".into()),
            files: Some(vec!["input".into()]),
            ..Save::default()
        };
        checkpoint(&self.store, &self.p, update, turn)
    }
    fn first(&self) {
        self.event("sender", "SessionStart", 0, "");
        self.submit(1, "Run the retry test");
        let status = self.get("sender");
        self.save(0, status["turn"].as_str()).unwrap();
    }
}

// policy: open.rechecks
#[test]
fn checked_opens_compare_versions_again_after_verification() -> Result<()> {
    for event in ["Stop", "Interrupt", "UserPromptSubmit", "Checkpoint"] {
        let f = Fixture::new(true);
        f.first();
        let reference = f.offer("observer");
        let open = open_with(&f.store, &f.p, &reference, Some("codex:observer"), || {
            match event {
                "Checkpoint" => {
                    f.save(1, f.get("sender")["turn"].as_str())?;
                }
                "UserPromptSubmit" => f.submit(2, "Do not ship"),
                other => {
                    f.event("sender", other, 1, "Status changed");
                }
            }
            Ok(())
        })?;
        assert!(open.is_none(), "{event} must invalidate an offer");
        assert!(current(&f.store, &f.p, "codex:observer")?.is_none());
    }
    Ok(())
}

// policy: lookup.single-use, open.same-session
#[test]
fn exactly_one_reader_can_consume_an_offer() {
    let f = Fixture::new(true);
    f.first();
    let reference = f.offer("receiver");
    assert!(open(&f.store, &f.p, &reference, None).unwrap().is_none());
    assert!(
        open(&f.store, &f.p, &reference, Some("pi:receiver"))
            .unwrap()
            .is_none()
    );
    let ready = Barrier::new(2);
    let race = || {
        open_with(&f.store, &f.p, &reference, Some("codex:receiver"), || {
            ready.wait();
            Ok(())
        })
        .unwrap()
    };
    let outcomes = thread::scope(|s| {
        let a = s.spawn(race);
        let b = s.spawn(race);
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(outcomes.iter().flatten().count(), 1);
    assert_eq!(f.get("receiver")["task"], "retries");
}

// policy: save.turn, save.tokenless, save.replaces, done.explicit
#[test]
fn a_correction_invalidates_turn_tokens_and_unlinked_next_steps() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    let old = f.get("sender");
    assert_eq!(old["kind"], "checkpoint");
    f.submit(2, "Do not ship");
    assert!(f.save(1, old["turn"].as_str()).is_err());
    f.save(1, None)?;
    f.event("sender", "Stop", 2, "Acknowledged");
    let live = f.get("sender");
    assert_eq!(live["revision"], 2);
    assert_eq!(live["reason"], "newer_request");
    assert!(live["next_step"].is_null());
    let historical = read(&f.store, &f.p, "retries", Some(1))?;
    assert_eq!(historical["kind"], "historical");
    assert_eq!(historical["next_step"], "Roll out");
    let mut update = f.save(2, live["turn"].as_str())?;
    assert_eq!(update.revision, 3);
    assert_eq!(f.get("sender")["kind"], "checkpoint");
    update.status = "done".into();
    let edit = Save {
        task: update.task,
        status: update.status,
        expect: 3,
        progress: "Checked".into(),
        ..Save::default()
    };
    assert!(checkpoint(&f.store, &f.p, edit.clone(), None).is_err());
    checkpoint(
        &f.store,
        &f.p,
        Save {
            evidence: Some("test passed".into()),
            ..edit
        },
        None,
    )?;
    assert!(f.save(4, None).is_err());
    assert!(list(&f.store, &f.p)?.is_empty());
    Ok(())
}

#[test]
fn concurrent_sources_diverge_without_losing_their_requests() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    let reference = f.offer("other");
    let received = open(&f.store, &f.p, &reference, Some("codex:other"))?.unwrap();
    f.submit(2, "Do not restart");
    f.event("other", "UserPromptSubmit", 2, "Inspect logs first");
    assert!(f.save(1, received["turn"].as_str()).is_err());
    let entries = list(&f.store, &f.p)?;
    assert_eq!(entries.len(), 2);
    let mut requests = Vec::new();
    for entry in entries {
        let rec = read(&f.store, &f.p, entry["task"].as_str().unwrap(), None)?;
        assert_eq!(rec["reason"], "concurrent_work");
        requests.push(rec["latest_request"].as_str().unwrap().to_owned());
    }
    requests.sort();
    assert_eq!(requests, ["Do not restart", "Inspect logs first"]);
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(40))]
    // policy: turn.latest, turn.retry, note.per-session, timeline.append, timeline.pinned
    #[test]
    fn only_the_latest_turn_can_finish(steps in prop::collection::vec((0u8..5, 1u8..9),1..22)) {
        let f=Fixture::new(false);
        f.event("sender","SessionStart",0,"");
        let mut turn=1;
        let mut final_state="pending";
        let mut answer=Value::Null;
        f.submit(turn,"request 1");
        for (op,callback) in steps {
            if op==0 {
                turn+=1;
                final_state="pending";
                answer=Value::Null;
                f.submit(turn,&format!("request {turn}"));
            } else {
                let name=match op {1=>"Stop",2=>"StopFailure",3=>"Interrupt",_=>"UserPromptSubmit"};
                if op==4 && callback>turn {continue;}
                let text=if op==4 {format!("request {callback}")} else {format!("result {callback}")};
                f.event("sender",name,callback,&text);
                if callback==turn && final_state=="pending" && op!=4 {
                    final_state=if op==1 {"answered"} else {"interrupted"};
                    if op==1 {answer=json!(text);}
                }
            }
            let rec=f.get("sender");
            prop_assert_eq!(rec["latest_request"].as_str().unwrap(),format!("request {turn}"));
            prop_assert_eq!(&rec["reported_reply"],&answer);
            prop_assert_eq!(rec["status"].as_str().unwrap(),final_state);
            // Every submitted request is one turn. The last one mirrors the note.
            let note=f.note(rec["task"].as_str().unwrap());
            prop_assert_eq!(note.log.len(),usize::from(turn));
            for (i,t) in note.log.iter().enumerate() {
                prop_assert_eq!(t.request.as_deref().unwrap(),format!("request {}",i+1));
                let own=format!("result {}",i+1);
                prop_assert!(t.reply.as_deref().is_none_or(|r| r==own));
            }
            let last=note.log.last().unwrap();
            prop_assert_eq!(last.end,note.phase);
            prop_assert_eq!(last.reply.as_deref(),note.answer.as_deref());
        }
    }
}

#[test]
fn continue_after_an_interruption_does_not_lose_the_next_response() -> Result<()> {
    let f = Fixture::new(true);
    f.event("sender", "SessionStart", 0, "");
    f.submit(1, "Find the failing case");
    f.event("sender", "Stop", 1, "Only verified the happy path");
    let r = f.offer("receiver");
    let receipt = open(&f.store, &f.p, &r, Some("codex:receiver"))?.unwrap();
    assert_eq!(receipt["reported_reply"], "Only verified the happy path");
    f.event("receiver", "Interrupt", 1, "");
    let prior = f.get("receiver");
    assert!(
        prior.get("reported_reply").is_none(),
        "stale reply attributed to receiver"
    );
    assert_eq!(prior["status"], "interrupted");
    assert!(
        f.event("receiver", "UserPromptSubmit", 2, "Continue")
            .is_none()
    );
    f.event("receiver", "Stop", 2, "Verified the failure");
    let end = f.get("receiver");
    assert_eq!(end["reported_reply"], "Verified the failure");
    assert_eq!(end["latest_request"], "Find the failing case");
    Ok(())
}

// policy: offer.lifetime, lookup.null
#[test]
fn an_offer_expires_and_a_new_receiver_prompt_cancels_it() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let r = f.offer("reader");
    f.event("reader", "UserPromptSubmit", 2, "Start a new task");
    assert!(open(&f.store, &f.p, &r, Some("codex:reader"))?.is_none());
    let r = f.offer("slow");
    let mut db = f.store.init()?;
    let tx = db.transaction()?;
    let mut s = Session::get(&tx, &f.p, "codex:slow", now())?.unwrap();
    s.offer.as_mut().unwrap().created -= policy::OFFER_LIFETIME + 100;
    s.put(&tx, &f.p, "codex:slow", now())?;
    tx.commit()?;
    assert!(open(&f.store, &f.p, &r, Some("codex:slow"))?.is_none());
    Ok(())
}

// policy: note.lifetime, note.tombstone, record.handoffs
#[test]
fn expiry_deletes_drafts_without_resurrecting_old_instructions() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.submit(2, "Private changed request");
    f.event("other", "UserPromptSubmit", 1, "Private topic");
    let mut db = f.store.init()?;
    let tx = db.transaction()?;
    let future = now() + policy::NOTE_LIFETIME + 1;
    assert_eq!(Candidate::list(&tx, &f.p, future)?.len(), 1);
    records::cleanup(&tx, future)?;
    let notes = Note::all(&tx, &f.p, future)?;
    assert_eq!(notes.len(), 1);
    assert!(notes["retries"].request.is_none());
    let payload: String = tx.query_row("SELECT data FROM handoffs", [], |r| r.get(0))?;
    assert!(!payload.contains("Private"));
    tx.commit()?;
    let v = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(v["kind"], "review");
    assert!(v["next_step"].is_null());
    Ok(())
}

// policy: wait.bounded, hook.silent, gap.marker, gap.clear
#[test]
fn refusal_on_busy_write_masks_old_actions_until_reenrollment() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let r = f.offer("observer");
    let mut db = f.store.init()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    f.submit(2, "Stop before continuing");
    tx.rollback()?;
    assert!(f.store.check(&f.p).is_err());
    assert!(open(&f.store, &f.p, &r, Some("codex:observer"))?.is_none());
    let review = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(review["reason"], "missed_event");
    assert!(review["next_step"].is_null());
    f.store.enroll(&f.p, true)?;
    f.store.check(&f.p)?;
    assert!(open(&f.store, &f.p, &r, Some("codex:observer"))?.is_none());
    assert!(read(&f.store, &f.p, "retries", None)?["next_step"].is_null());
    Ok(())
}

// policy: lookup.truncated, lookup.size, note.text-limit
#[test]
fn budgets_do_not_truncate_an_instruction_into_a_new_action() -> Result<()> {
    let f = Fixture::new(false);
    // Four bytes each, so every request is over the limit whatever it is.
    let long = |start: &str| format!("{start} {}", "🍏".repeat(policy::REQUEST_LIMIT / 4));
    f.event("sender", "SessionStart", 0, "");
    f.submit(1, &long("goal"));
    f.submit(2, &long("then"));
    f.submit(3, &long("last"));
    f.event("sender", "Stop", 3, "API_KEY=sample_do_not_store");
    let v = f.get("sender");
    assert_eq!(v["kind"], "review");
    assert_eq!(v["reported_reply"], "[sensitive text omitted]");
    let pointer = f.offer("observer");
    let lookup = open(&f.store, &f.p, &pointer, Some("codex:observer"))?.unwrap();
    assert!(lookup["next_step"].is_null());
    assert!(lookup.to_string().len() < policy::LOOKUP_LIMIT);
    let mut missing = false;
    for (key, start) in [
        ("first_request", "goal"),
        ("previous_request", "then"),
        ("latest_request", "last"),
    ] {
        // Both parts have whole characters. The lookup never cuts it again.
        let stored = v[key].as_str().unwrap();
        let (head, tail) = stored.split_once(policy::CUT).unwrap();
        assert!(long(start).starts_with(head) && long(start).ends_with(tail));
        assert!((policy::REQUEST_LIMIT - 6..=policy::REQUEST_LIMIT).contains(&stored.len()));
        missing |= lookup.get(key).is_none();
        assert!(lookup.get(key).is_none_or(|text| text == stored));
    }
    assert_eq!(lookup["truncated"] == true, missing);
    let stored = 3 * (policy::REQUEST_LIMIT - 6);
    assert!(missing || stored < policy::LOOKUP_LIMIT);
    let db = f.store.init()?;
    let data: String = db.query_row("SELECT data FROM handoffs", [], |r| r.get(0))?;
    assert!(!data.contains("sample_do_not_store"));
    Ok(())
}

// policy: open.rechecks
#[test]
fn a_new_candidate_invalidates_a_generic_offer_but_preserves_exact_selection() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let generic = f.offer("generic");
    f.event("exact", "SessionStart", 0, "");
    let text = f
        .event("exact", "UserPromptSubmit", 1, "Resume task retries")
        .unwrap();
    let exact: Value = serde_json::from_str(&text)?;
    let ref_text = exact["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    let args = shell_words::split(ref_text.lines().last().unwrap()).unwrap();
    f.event("new", "UserPromptSubmit", 1, "New unrelated task");
    assert!(open(&f.store, &f.p, &generic, Some("codex:generic"))?.is_none());
    let receipt = open(&f.store, &f.p, &args[args.len() - 2], Some("codex:exact"))?.unwrap();
    assert_eq!(receipt["task"], "retries");
    Ok(())
}

// policy: lookup.not-native, lookup.armed-once
#[test]
fn no_automatic_context_after_native_resume_clear_or_compaction() {
    let f = Fixture::new(true);
    f.first();
    for origin in ["resume", "compact", "clear", "fork"] {
        let id = format!("reader-{origin}");
        let ev =
            json!({"hook_event_name":"SessionStart","source":origin,"session_id":id,"cwd":f.p.cwd});
        assert!(hook(&f.store, "codex", ev.to_string().as_bytes()).is_none());
        assert!(f.event(&id, "UserPromptSubmit", 1, "continue").is_none());
    }
    f.event("reader", "SessionStart", 0, "");
    assert!(
        f.event("reader", "UserPromptSubmit", 1, "Something unrelated")
            .is_none()
    );
    f.event("reader", "SessionStart", 0, "");
    assert!(
        f.event("reader", "UserPromptSubmit", 2, "continue")
            .is_none()
    );
}

// policy: save.tokenless-done, open.binds
#[test]
fn same_session_repeat_and_manual_start_keep_corrections_attached() -> Result<()> {
    for first in ["continue", "resume task unknown", "please continue"] {
        let f = Fixture::new(true);
        f.event("sender", "SessionStart", 0, "");
        f.submit(1, first);
        f.save(0, None)?;
        f.event("sender", "Stop", 1, "Ready");
        f.submit(2, "Resume task retries");
        f.event("sender", "Stop", 2, "Reviewed");
        f.submit(3, "Stop rollout immediately");
        let result = read(&f.store, &f.p, "retries", None)?;
        assert_eq!(result["latest_request"], "Stop rollout immediately");
        assert!(result["next_step"].is_null());
        let edit = Save {
            task: "retries".into(),
            expect: 1,
            progress: "An old reply claims success".into(),
            status: "done".into(),
            evidence: Some("stale observation".into()),
            ..Save::default()
        };
        assert!(checkpoint(&f.store, &f.p, edit, None).is_err());
        let get = f.offer("receiver");
        let seen = open(&f.store, &f.p, &get, Some("codex:receiver"))?.unwrap();
        assert_eq!(seen["kind"], "review");
        assert_eq!(seen["latest_request"], "Stop rollout immediately");
        assert!(seen["next_step"].is_null());
    }
    Ok(())
}

#[test]
fn an_acknowledgement_after_an_interrupt_never_reactivates_a_checkpoint() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    let r = f.offer("one");
    open(&f.store, &f.p, &r, Some("codex:one"))?.unwrap();
    f.event("one", "Interrupt", 1, "");
    let r = f.offer("two");
    let view = open(&f.store, &f.p, &r, Some("codex:two"))?.unwrap();
    assert!(view["next_step"].is_null());
    f.event("two", "Stop", 1, "OK");
    let r = f.offer("three");
    let after = open(&f.store, &f.p, &r, Some("codex:three"))?.unwrap();
    assert_eq!(after["kind"], "review");
    assert!(after["next_step"].is_null());
    Ok(())
}

// policy: turn.retry, note.previous
#[test]
fn inconsistent_retry_and_ambiguous_approval_require_review() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    f.submit(1, "Never roll out");
    let incorrect_id = f.get("sender");
    assert_eq!(incorrect_id["latest_request"], "Never roll out");
    assert_eq!(incorrect_id["kind"], "review");
    f.submit(2, "Stop deployment");
    f.submit(3, "Yes.");
    let result = f.get("sender");
    assert_eq!(result["previous_request"], "Stop deployment");
    assert_eq!(result["kind"], "review");
    assert!(result["next_step"].is_null());
    Ok(())
}

// policy: identity.changed, open.rechecks
#[test]
fn replacement_at_the_same_path_cannot_inherit_a_trusted_project() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let offer = f.offer("reader");
    fs::rename(&f.p.top, f._dir.path().join("old"))?;
    fs::create_dir(&f.p.top)?;
    git(&f.p.top, &["init", "-q"]);
    let other = Project::discover(&f.p.top)?;
    assert!(list(&f.store, &other).is_err());
    assert!(read(&f.store, &other, "retries", None).is_err());
    assert!(f.save(1, None).is_err());
    assert!(f.store.check(&other).is_err());
    assert!(open(&f.store, &other, &offer, Some("codex:reader"))?.is_none());
    assert!(f.store.enroll(&other, true).is_err());
    Ok(())
}

// policy: done.terminal, select.open
#[test]
fn a_completed_task_cannot_receive_a_delayed_response() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let r = f.offer("observer");
    let edit = Save {
        task: "retries".into(),
        expect: 1,
        status: "done".into(),
        progress: "Fixed".into(),
        evidence: Some("test passed".into()),
        ..Save::default()
    };
    checkpoint(&f.store, &f.p, edit, None)?;
    f.event("sender", "Stop", 1, "Old answer");
    assert!(open(&f.store, &f.p, &r, Some("codex:observer"))?.is_none());
    assert!(list(&f.store, &f.p)?.is_empty());
    assert!(
        read(&f.store, &f.p, "retries", None)?
            .get("reported_reply")
            .is_none()
    );
    Ok(())
}

// policy: record.session-links, note.lifetime
#[test]
fn an_old_native_session_keeps_its_task_but_no_turn_or_text() -> Result<()> {
    for collected in [false, true] {
        let f = Fixture::new(true);
        f.first();
        f.event("sender", "Stop", 1, "Ready");
        let old = f.get("sender");
        let old_ref = f.offer("late");
        let mut db = f.store.init()?;
        let tx = db.transaction()?;
        let expired = now() - policy::NOTE_LIFETIME - 100;
        tx.execute("UPDATE session_links SET updated=?1", [expired])?;
        tx.execute(
            "UPDATE handoffs SET updated=?1,data=json_set(data,'$.updated',?1)",
            [expired],
        )?;
        if collected {
            records::cleanup(&tx, now())?;
        }
        tx.commit()?;
        assert!(f.save(1, old["turn"].as_str()).is_err());
        assert!(current(&f.store, &f.p, "codex:sender")?.is_none());
        assert!(open(&f.store, &f.p, &old_ref, Some("codex:late"))?.is_none());
        let before = read(&f.store, &f.p, "retries", None)?;
        assert!(before.get("latest_request").is_none() && before.get("reported_reply").is_none());
        let start = json!({"hook_event_name":"SessionStart","source":"resume","session_id":"sender","cwd":f.p.cwd});
        assert!(hook(&f.store, "codex", start.to_string().as_bytes()).is_none());
        f.event("sender", "Stop", 1, "Late reply");
        f.submit(2, "Stop rollout. Reproduce first.");
        let r = f.offer("new");
        let shown = open(&f.store, &f.p, &r, Some("codex:new"))?.unwrap();
        assert_eq!(shown["latest_request"], "Stop rollout. Reproduce first.");
        assert_eq!(shown["task"], "retries");
        assert_eq!(shown["kind"], "review");
        assert!(shown["next_step"].is_null() && shown["reported_reply"].is_null());
        assert_eq!(list(&f.store, &f.p)?.len(), 1);
        let save = Save {
            task: "retries".into(),
            expect: 1,
            status: "done".into(),
            progress: "Reproduced".into(),
            evidence: Some("test failed as expected".into()),
            ..Save::default()
        };
        checkpoint(&f.store, &f.p, save, shown["turn"].as_str())?;
        let links: i64 = db.query_row(
            "SELECT count(*) FROM session_links WHERE json_extract(data,'$.link.handle')='retries'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(links, 0);
    }
    Ok(())
}

// policy: note.short-reply, note.short-request
#[test]
fn a_long_reply_keeps_the_checkpoint_its_author_covered() -> Result<()> {
    let f = Fixture::new(true);
    f.event("sender", "SessionStart", 0, "");
    f.submit(1, &"Investigate this log line. ".repeat(160));
    f.save(0, f.get("sender")["turn"].as_str())?;
    f.event("sender", "Stop", 1, &"Verified another case. ".repeat(100));
    let saved = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(saved["kind"], "checkpoint", "{saved}");
    assert_eq!(saved["next_step"], "Roll out");
    assert_eq!(saved["excerpts_only"], true);

    f.submit(2, &"Do not ship. ".repeat(400));
    let review = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(review["reason"], "incomplete_capture");
    assert!(review["next_step"].is_null());

    // A reader has only the excerpt, so its save cannot vouch for the rest.
    let r = f.offer("reader");
    let seen = open(&f.store, &f.p, &r, Some("codex:reader"))?.unwrap();
    let edit = Save {
        task: "retries".into(),
        expect: 1,
        progress: "Read the excerpt".into(),
        next_step: Some("Roll out".into()),
        ..Save::default()
    };
    checkpoint(&f.store, &f.p, edit, seen["turn"].as_str())?;
    let still = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(still["reason"], "incomplete_capture");
    assert!(still["next_step"].is_null());
    Ok(())
}

// policy: note.promote
#[test]
fn naming_a_shared_draft_keeps_the_other_sessions_corrections_attached() -> Result<()> {
    let f = Fixture::new(true);
    f.event("sender", "SessionStart", 0, "");
    f.submit(1, "Run the retry test");
    f.event("sender", "Stop", 1, "Ready");
    let r = f.offer("other");
    let seen = open(&f.store, &f.p, &r, Some("codex:other"))?.unwrap();
    let edit = Save {
        task: "retries".into(),
        goal: Some("Fix retries".into()),
        progress: "One check passed".into(),
        next_step: Some("Roll out".into()),
        files: Some(vec!["input".into()]),
        ..Save::default()
    };
    checkpoint(&f.store, &f.p, edit, seen["turn"].as_str())?;
    assert_eq!(read(&f.store, &f.p, "retries", None)?["kind"], "checkpoint");
    f.submit(2, "Do not roll out");
    let after = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(after["reason"], "concurrent_work", "{after}");
    assert!(after["next_step"].is_null());
    Ok(())
}

#[test]
fn a_reply_continued_by_another_stop_hook_replaces_the_early_one() -> Result<()> {
    let f = Fixture::new(true);
    f.event("sender", "SessionStart", 0, "");
    f.submit(1, "Run the retry test");
    f.event("sender", "Stop", 1, "Finished");
    let mut e = json!({"hook_event_name":"Stop","cwd":f.p.cwd,"session_id":"sender",
        "turn_id":"t1","stop_hook_active":true,"last_assistant_message":"Lint found a failure"});
    assert_eq!(
        hook(&f.store, "codex", e.to_string().as_bytes()).as_deref(),
        Some("{}")
    );
    assert_eq!(f.get("sender")["reported_reply"], "Lint found a failure");
    e["turn_id"] = json!("t0");
    e["last_assistant_message"] = json!("An older turn");
    hook(&f.store, "codex", e.to_string().as_bytes());
    assert_eq!(f.get("sender")["reported_reply"], "Lint found a failure");
    Ok(())
}

// policy: lookup.explicit, continue.unknown, select.no-fallback
#[test]
fn a_session_can_return_to_its_own_task_or_mistype_one_without_losing_corrections() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    f.submit(2, "Resume task typo");
    f.event("sender", "Stop", 2, "No such task");
    f.submit(3, "Stop rollout");
    let review = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(review["latest_request"], "Stop rollout", "{review}");

    let edit = Save {
        task: "docs".into(),
        source: Some("codex:sender".into()),
        goal: Some("Write docs".into()),
        progress: "Started".into(),
        next_step: Some("Review".into()),
        ..Save::default()
    };
    checkpoint(&f.store, &f.p, edit, None)?;
    assert!(
        f.event("sender", "UserPromptSubmit", 4, "Resume task retries")
            .is_some(),
        "an exact request must offer the session's earlier task"
    );
    Ok(())
}

// policy: filter.credentials
#[test]
fn common_credential_shapes_are_omitted() {
    for secret in [
        "password: hunter2",
        "DB_PASSWORD=hunter2",
        "AWS_SECRET_ACCESS_KEY=abcd",
        r#"{"clientSecret": "abcd"}"#,
        "'api_key' => 'abcd'",
        "run it with --token abcd",
        "postgres://admin:hunter2@db.internal/app",
        "Authorization: Basic abcd",
        "bearer abcdefgh",
        "sk_live_abcdefghijklmnop",
        "glpat-abcdefghijklmnop",
        "AIzaSyabcdefghijklmnopqrstuvwxyz0123456",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.abc",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
    ] {
        for (text, limited) in [gate::Excerpt::request(secret), gate::Excerpt::reply(secret)] {
            assert_eq!(&*text, "[sensitive text omitted]", "{secret}");
            assert!(limited);
        }
    }
    for plain in [
        "Raise max_tokens: 4096 and count tokens = 12",
        "Fix the tokenizer: it drops spaces",
        "See https://example.org:8080/docs and mail a@example.org",
        "The password reset page fails",
        "Read npm_lifecycle_event and hf_transformers_cache",
    ] {
        let (text, limited) = gate::Excerpt::request(plain);
        assert_eq!((&*text, limited), (plain, false));
    }
}

// policy: wait.hash-first
#[test]
fn a_slow_checkpoint_never_blocks_or_overrides_another_sessions_prompt() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let edit = Save {
        task: "retries".into(),
        expect: 1,
        progress: "Two checks passed".into(),
        next_step: Some("Roll out".into()),
        ..Save::default()
    };
    let turn = f.get("sender")["turn"].as_str().map(str::to_owned);
    // Files are already hashed here. The write lock must still be free.
    let late = checkpoint_with(&f.store, &f.p, edit, turn.as_deref(), || {
        f.submit(2, "Do not ship");
        f.store.check(&f.p)
    });
    assert!(late.is_err(), "the correction must win");
    let after = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(after["latest_request"], "Do not ship");
    assert!(after["next_step"].is_null());
    Ok(())
}

// policy: gap.marker
#[test]
fn a_missed_event_pauses_only_enrolled_projects() -> Result<()> {
    for enrolled in [true, false] {
        let f = Fixture::new(false);
        f.store.enroll(&f.p, enrolled)?;
        events::missed(&f.store, &f.p);
        assert_eq!(f.store.gap(&f.p), enrolled);
        assert_eq!(f.store.paused(&f.p), enrolled);
    }
    Ok(())
}

// policy: project.cd
#[test]
fn changing_directory_keeps_a_session_in_the_project_it_started_in() -> Result<()> {
    let f = Fixture::new(true);
    let project = |cwd: &std::path::Path| {
        let p = events::session_project(&f.store, cwd, Some(&f.p.top)).unwrap();
        (p.root, p.top)
    };
    let submodule = f.p.top.join("vendor");
    fs::create_dir_all(submodule.join(".git"))?;
    let linked = f._dir.path().canonicalize()?.join("linked");
    git(
        &f.p.top,
        &["worktree", "add", "-q", linked.to_str().unwrap()],
    );
    let started = (f.p.root.clone(), f.p.top.clone());
    assert_eq!(project(&submodule), started);
    assert_eq!(project(&f.p.top.join("deleted")), started);
    assert_eq!(project(&linked), (f.p.root.clone(), linked));
    // Without enrollment there is nothing to protect. Use the current directory.
    f.store.enroll(&f.p, false)?;
    assert_eq!(project(&submodule), (submodule.clone(), submodule.clone()));
    Ok(())
}

// policy: reminder.once, reminder.repeat, reminder.waits
#[test]
fn each_session_is_reminded_once_to_checkpoint_unfinished_work() -> Result<()> {
    let context = |output: Option<String>| {
        let v: Value = serde_json::from_str(&output?).unwrap();
        let text = v["hookSpecificOutput"]["additionalContext"].as_str();
        Some(text.unwrap().to_string())
    };
    let f = Fixture::new(true);
    let prompt = |turn, text| context(f.output("s", "UserPromptSubmit", turn, text));
    let submit = |turn: u8, extra: Value| {
        let mut e = json!({"hook_event_name":"UserPromptSubmit","cwd":f.p.cwd,"session_id":"s",
            "turn_id":format!("t{turn}"),"prompt":"Fix it"});
        e.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        context(hook(&f.store, "codex", e.to_string().as_bytes()))
    };
    let start = |source| {
        let e = json!({"hook_event_name":"SessionStart","cwd":f.p.cwd,"session_id":"s","source":source});
        assert!(hook(&f.store, "codex", e.to_string().as_bytes()).is_none());
    };
    let reminder = Some(policy::REMINDER.to_string());
    // Pi discards what the hook prints for these prompts.
    assert_eq!(submit(1, json!({"truncated":true})), None);
    assert_eq!(submit(2, json!({"attachments":[true]})), None);
    assert_eq!(prompt(3, "Review the patch"), reminder);
    assert_eq!(prompt(4, "Now the tests"), None);
    start("resume");
    assert_eq!(prompt(5, "Now the docs"), None);
    for (turn, source) in [(6, "compact"), (8, "clear")] {
        start(source);
        assert_eq!(prompt(turn, "Carry on with the docs"), reminder, "{source}");
        assert_eq!(prompt(turn + 1, "Then stop"), None);
    }
    // A session recorded by the previous version has no such field.
    let changed = Connection::open(&f.store.path)?.execute(
        "UPDATE session_links SET data=json_remove(data,'$.reminded')",
        [],
    )?;
    assert_eq!(changed, 1);
    assert_eq!(prompt(10, "Check the build"), reminder);
    f.store.enroll(&f.p, false)?;
    start("clear");
    assert_eq!(prompt(11, "Check it again"), None);
    Ok(())
}

// policy: reminder.waits, hook.output-limit
#[test]
fn a_lookup_takes_precedence_over_the_reminder() -> Result<()> {
    // The lookup repeats a database path given to `brain install --db`.
    for (db, both) in [(None, true), (Some("/d".repeat(50)), false)] {
        let mut f = Fixture::new(true);
        f.store.explicit = db.map(Into::into);
        f.first();
        f.event("reader", "SessionStart", 0, "");
        let offer = f
            .output("reader", "UserPromptSubmit", 1, "continue")
            .unwrap();
        assert!(offer.contains(" --open ") && offer.len() < 512);
        assert_eq!(offer.contains(policy::REMINDER), both);
        let next = f.output("reader", "UserPromptSubmit", 2, "Now fix it");
        assert_eq!(next.is_some(), !both);
    }
    Ok(())
}

// policy: continue.phrases, continue.exact, continue.case, continue.ordinary
// policy: open.binds, select.own-work, offer.lifetime, hook.fixed-text
#[test]
fn every_continue_phrase_offers_a_lookup_that_binds_only_when_opened() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let ask = |id: &str, text: &str| {
        f.event(id, "SessionStart", 0, "");
        f.event(id, "UserPromptSubmit", 1, text).is_some()
    };
    for (i, phrase) in policy::CONTINUE_PHRASES.iter().enumerate() {
        assert!(ask(&format!("a{i}"), phrase), "{phrase}");
        let polite = format!("Please {}!", phrase.to_uppercase());
        assert!(ask(&format!("b{i}"), &polite), "{polite}");
    }
    for (i, [verb, noun]) in policy::TASK_PHRASES.iter().enumerate() {
        assert!(ask(&format!("c{i}"), &format!("{verb} {noun} retries")));
        assert!(!ask(&format!("d{i}"), &format!("{verb} {noun} Retries")));
    }
    assert!(!ask("extra", "Continue but skip the slow test"));
    f.event("again", "SessionStart", 0, "");
    let hint = f.event("again", "UserPromptSubmit", 1, "continue").unwrap();
    assert!(hint.contains(policy::HINT));
    // An offer alone leaves the receiver's next request in a note of its own.
    assert!(ask("reader", "continue task retries"));
    assert!(current(&f.store, &f.p, "codex:reader")?.is_none());
    let before = list(&f.store, &f.p)?.len();
    f.event("reader", "UserPromptSubmit", 2, "Write the docs");
    assert_eq!(list(&f.store, &f.p)?.len(), before + 1);
    // A session's own work is not news to it, and its reply cancels an offer.
    let g = Fixture::new(true);
    g.event("sender", "SessionStart", 0, "");
    g.save(0, None)?;
    assert!(
        g.event("sender", "UserPromptSubmit", 1, "continue")
            .is_none()
    );
    let r = g.offer("done");
    g.event("done", "Stop", 1, "Nothing to do");
    assert!(open(&g.store, &g.p, &r, Some("codex:done"))?.is_none());
    Ok(())
}

// policy: note.previous
#[test]
fn a_short_answer_keeps_the_question_it_depends_on() {
    for reply in policy::DEPENDENT_REPLIES {
        let f = Fixture::new(false);
        f.submit(1, "Delete the old index?");
        f.event("sender", "Stop", 1, "Shall I?");
        f.submit(2, reply);
        f.event("sender", "Stop", 2, "Finished");
        let seen = f.get("sender");
        assert_eq!(seen["previous_request"], "Delete the old index?", "{reply}");
        assert_eq!(seen["kind"], "review");
        f.submit(3, "Now write the docs");
        assert!(f.get("sender").get("previous_request").is_none());
    }
}

// policy: select.menu
#[test]
fn a_menu_is_short_even_when_the_list_is_long() -> Result<()> {
    let f = Fixture::new(false);
    for i in 0..policy::MENU_SIZE + 2 {
        let text = format!("{i} {}", "word ".repeat(60));
        f.event(&format!("s{i}"), "UserPromptSubmit", 1, &text);
    }
    let r = f.offer("reader");
    let menu = open(&f.store, &f.p, &r, Some("codex:reader"))?.unwrap();
    assert_eq!(menu["count"], policy::MENU_SIZE + 2);
    let options = menu["options"].as_array().unwrap();
    assert_eq!(options.len(), policy::MENU_SIZE);
    let length = |v: &Value| v["goal"].as_str().unwrap().chars().count();
    assert!(options.iter().all(|o| length(o) == policy::MENU_LABEL));
    let rows = list(&f.store, &f.p)?;
    assert!(rows.iter().all(|r| length(r) == policy::DRAFT_LABEL));
    Ok(())
}

/// Move a session and its only note into the past.
fn backdate(f: &Fixture, id: &str, ms: i64) -> Result<()> {
    let db = f.store.init()?;
    let task = f.get(id)["task"].as_str().unwrap().to_owned();
    db.execute(
        "UPDATE handoffs SET updated=?1,data=json_set(data,'$.updated',?1) WHERE handle=?2",
        rusqlite::params![now() - ms, task],
    )?;
    db.execute(
        "UPDATE session_links SET updated=?1 WHERE source=?2",
        rusqlite::params![now() - ms, format!("codex:{id}")],
    )?;
    Ok(())
}

// policy: note.lifetime, record.session-links, select.no-recency
#[test]
fn a_note_and_its_session_last_until_the_same_moment() -> Result<()> {
    const { assert!(policy::TURN_LIFETIME == policy::NOTE_LIFETIME) };
    for live in [true, false] {
        let f = Fixture::new(false);
        f.submit(1, "Find the cause");
        let before = f.get("sender");
        let age = if live { -60_000 } else { 0 };
        backdate(&f, "sender", policy::NOTE_LIFETIME + age)?;
        assert_eq!(current(&f.store, &f.p, "codex:sender")?.is_some(), live);
        if live {
            // The only candidate is offered directly, however old it is.
            assert_eq!(f.open("reader")["latest_request"], "Find the cause");
        } else {
            assert!(list(&f.store, &f.p)?.is_empty());
        }
        // A late correction reaches the same note, or starts a clean one.
        f.submit(2, "Leave the scheduler alone");
        let after = f.get("sender");
        assert_eq!(after["task"] == before["task"], live);
        assert_eq!(after["turns"], if live { 2 } else { 1 });
    }
    Ok(())
}

// policy: select.menu-order, select.no-recency, lookup.size
#[test]
fn a_menu_orders_by_age_and_never_answers_for_the_user() -> Result<()> {
    const MINUTE: i64 = 60_000;
    let f = Fixture::new(false);
    let ages = [
        ("oldest", policy::NOTE_LIFETIME - MINUTE, "6 days ago"),
        ("fresh", 0, "just now"),
        ("day", 25 * 60 * MINUTE, "1 day ago"),
        ("hours", 3 * 60 * MINUTE, "3 hours ago"),
        ("minutes", 5 * MINUTE, "5 minutes ago"),
    ];
    for (id, ms, _) in ages {
        // The longest label, in characters that take the most room.
        f.event(
            id,
            "UserPromptSubmit",
            1,
            &format!("{id} {}", "🍏".repeat(200)),
        );
        backdate(&f, id, ms)?;
    }
    let menu = f.open("reader");
    assert_eq!(menu["kind"], "choose");
    assert_eq!(menu["count"], ages.len());
    let shown: Vec<_> = menu["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            let goal = o["goal"].as_str().unwrap();
            (goal.split(' ').next().unwrap(), o["age"].as_str().unwrap())
        })
        .collect();
    let expected = [1, 4, 3, 2, 0].map(|i| (ages[i].0, ages[i].2));
    assert_eq!(shown, expected);
    assert!(menu.to_string().len() < policy::LOOKUP_LIMIT);
    Ok(())
}

// policy: turn.retry, note.cleanup
#[test]
fn session_history_and_cleanup_are_bounded() -> Result<()> {
    let f = Fixture::new(false);
    for i in 0..policy::RECENT_PROMPTS + 3 {
        let e = json!({"hook_event_name":"UserPromptSubmit","cwd":f.p.cwd,"session_id":"long",
            "turn_id":format!("turn {i}"),"prompt":"Next"});
        hook(&f.store, "codex", e.to_string().as_bytes());
    }
    let mut db = f.store.init()?;
    let get = |db: &Connection| Session::get(db, &f.p, "codex:long", now()).map(Option::unwrap);
    let s = get(&db)?;
    assert_eq!(s.recent.len(), policy::RECENT_PROMPTS);
    assert!(s.native_id.is_some());
    let e = json!({"hook_event_name":"UserPromptSubmit","cwd":f.p.cwd,"session_id":"long",
        "turn_id":"x".repeat(policy::TURN_ID_LIMIT + 1),"prompt":"Next"});
    hook(&f.store, "codex", e.to_string().as_bytes());
    assert!(get(&db)?.native_id.is_none());

    let tx = db.transaction()?;
    tx.execute("DELETE FROM handoffs", [])?;
    tx.execute("DELETE FROM session_links", [])?;
    for i in 0..policy::CLEANUP_BATCH + 3 {
        Note::default().save(&tx, &f.p, &format!("@{i}"), 1)?;
        Session::default().put(&tx, &f.p, &format!("codex:{i}"), 1)?;
    }
    records::cleanup(&tx, now())?;
    for table in ["handoffs", "session_links"] {
        let sql = format!("SELECT count(*) FROM {table}");
        assert_eq!(tx.query_row(&sql, [], |r| r.get::<_, i64>(0))?, 3);
    }
    Ok(())
}

// policy: skip.synthetic, filter.tool-output
#[test]
fn synthetic_prompts_and_tool_output_are_not_stored() -> Result<()> {
    let f = Fixture::new(false);
    for prefix in policy::SYNTHETIC_PREFIXES {
        f.event("s", "UserPromptSubmit", 1, &format!("\n{prefix} text"));
    }
    assert!(list(&f.store, &f.p)?.is_empty());
    let e = json!({"hook_event_name":"UserPromptSubmit","cwd":f.p.cwd,"session_id":"s","turn_id":"t",
        "prompt":"Look","tool_response":"private","attachments":[{"data":"private"}]});
    hook(&f.store, "codex", e.to_string().as_bytes());
    let db = f.store.init()?;
    let data: String = db.query_row("SELECT data FROM handoffs", [], |r| r.get(0))?;
    assert!(data.contains("Look") && !data.contains("private"));
    Ok(())
}

// policy: skip.codex-header
#[test]
fn only_the_first_line_of_a_codex_session_identifies_a_batch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir(root.join("sessions"))?;
    let file = root.join("sessions/one.jsonl");
    let header = r#"{"type":"session_meta","payload":{"id":"a","source":"exec"}}"#;
    let batch = |file: &std::path::Path, id: &str, text: String| {
        fs::write(file, text).unwrap();
        events::batch_header(file, &root, &json!(id)).unwrap_or(false)
    };
    assert!(batch(&file, "a", format!("{header}\n")));
    assert!(!batch(&file, "b", format!("{header}\n")));
    assert!(!batch(&file, "a", format!("{{}}\n{header}\n")));
    assert!(!batch(&root.join("one.jsonl"), "a", format!("{header}\n")));
    // Padding inside the object, so only the size differs.
    let padded = |n: usize| header.replacen('{', &format!("{{{}", " ".repeat(n)), 1);
    let room = policy::CODEX_HEADER_LIMIT as usize - header.len();
    assert!(batch(&file, "a", padded(room)));
    assert!(!batch(&file, "a", padded(room + 1)));
    Ok(())
}

// policy: done.named
#[test]
fn recent_completions_are_limited_in_number_and_age() -> Result<()> {
    let f = Fixture::new(false);
    for i in 0..policy::COMPLETED_NAMES + 1 {
        let edit = Save {
            task: format!("t{i}"),
            goal: Some("Check".into()),
            progress: "Checked".into(),
            evidence: Some("passed".into()),
            status: "done".into(),
            ..Save::default()
        };
        checkpoint(&f.store, &f.p, edit, None)?;
    }
    assert_eq!(completed(&f.store, &f.p)?.len(), policy::COMPLETED_NAMES);
    let age = |ms: i64| {
        f.store
            .init()?
            .execute("UPDATE revisions SET recorded_at=?1", [now() - ms])?;
        completed(&f.store, &f.p)
    };
    assert!(!age(policy::COMPLETED_WINDOW - 60_000)?.is_empty());
    assert!(age(policy::COMPLETED_WINDOW)?.is_empty());
    Ok(())
}

// policy: verify.manual
#[test]
fn an_unverified_plan_is_only_shown_to_a_manual_reader() -> Result<()> {
    let f = Fixture::new(true);
    f.event("sender", "SessionStart", 0, "");
    let edit = Save {
        task: "retries".into(),
        goal: Some("Fix retries".into()),
        progress: "Started".into(),
        next_step: Some("Roll out".into()),
        source: Some("codex:sender".into()),
        ..Save::default()
    };
    checkpoint(&f.store, &f.p, edit, None)?;
    let seen = read(&f.store, &f.p, "retries", None)?;
    assert_eq!(seen["reason"], "no_files_tracked");
    assert_eq!(seen["unverified_next"], "Roll out");
    assert!(seen["next_step"].is_null());
    let r = f.offer("reader");
    let offered = open(&f.store, &f.p, &r, Some("codex:reader"))?.unwrap();
    assert_eq!(offered["reason"], "no_files_tracked");
    assert!(!offered.to_string().contains("Roll out"));
    Ok(())
}

/// Each entry as request, reply and end. A missing request shows as "-".
fn story(entries: &[Value]) -> Vec<String> {
    let text = |v: &Value| v.as_str().unwrap_or("-").to_owned();
    entries
        .iter()
        .map(|e| {
            let source = text(&e["source"]);
            let by = source.trim_start_matches("codex:");
            let [ask, reply, end] = ["request", "reply", "end"].map(|k| text(&e[k]));
            format!("{by}: {ask} / {reply} / {end}")
        })
        .collect()
}

// policy: timeline.append, timeline.pinned, timeline.read, lookup.history
#[test]
fn the_history_grows_and_the_receiver_adds_to_it() -> Result<()> {
    let f = Fixture::new(true);
    let goal = "The timer fires twice. Do not touch the scheduler";
    f.event("sender", "SessionStart", 0, "");
    f.submit(1, goal);
    f.event("sender", "Stop", 1, "Both paths arm it");
    let one = f.get("sender");
    assert_eq!(one["turns"], 1);
    assert!(one.get("first_request").is_none(), "same as the latest");
    f.submit(2, "Fix the backoff too");
    f.submit(3, "try it");
    f.event("sender", "Stop", 2, "A late reply");
    assert_eq!(list(&f.store, &f.p)?[0]["goal"], goal);
    let seen = f.open("reader");
    assert_eq!(seen["first_request"], goal);
    assert_eq!(seen["latest_request"], "try it");
    assert_eq!(seen["turns"], 3);
    let command = shell_words::split(seen["history"].as_str().unwrap())?;
    let task = seen["task"].as_str().unwrap();
    assert_eq!(
        command,
        [
            "brain",
            "--db",
            f.store.explicit.as_ref().unwrap().to_str().unwrap(),
            "resume",
            task,
            "--timeline",
            "--json"
        ]
    );
    f.event("reader", "UserPromptSubmit", 2, "Check the clock first");
    f.event("reader", "Stop", 2, "The clock races");
    let entries = f.timeline();
    assert_eq!(
        story(&entries),
        [
            &format!("sender: {goal} / Both paths arm it / answered"),
            "sender: Fix the backoff too / - / pending",
            "sender: try it / - / pending",
            "reader: Check the clock first / The clock races / answered",
        ]
    );
    assert!(
        entries
            .iter()
            .all(|e| e["type"] == "turn" && e["shortened"] == false)
    );
    Ok(())
}

// policy: timeline.continued
#[test]
fn carrying_on_never_rewrites_an_earlier_turn() -> Result<()> {
    // The same session continues after an answer, then another stop hook
    // sends it back to work.
    let f = Fixture::new(true);
    f.submit(1, "Find the cause");
    f.event("sender", "Stop", 1, "Both paths arm it");
    f.submit(2, "continue");
    f.event("sender", "Stop", 2, "Fixed one path");
    let repeat = json!({"hook_event_name":"Stop","cwd":f.p.cwd,"session_id":"sender",
        "turn_id":"t2","stop_hook_active":true,"last_assistant_message":"Fixed both"});
    hook(&f.store, "codex", repeat.to_string().as_bytes());
    let answered = "sender: Find the cause / Both paths arm it / answered";
    assert_eq!(
        story(&f.timeline()),
        [answered, "sender: - / Fixed both / answered"]
    );
    assert!(f.timeline()[1].get("request").is_none());
    f.submit(3, "continue");
    f.event("sender", "Interrupt", 3, "");
    assert_eq!(story(&f.timeline())[2], "sender: - / - / interrupted");

    // A receiver's reply is not the answer the killed sender never gave.
    let f = Fixture::new(true);
    f.submit(1, "Find the cause");
    f.event("sender", "Stop", 1, "Both paths arm it");
    f.submit(2, "Fix it");
    f.open("reader");
    f.event("reader", "Stop", 1, "Picked it up");
    assert_eq!(
        story(&f.timeline()),
        [
            answered,
            "sender: Fix it / - / pending",
            "reader: - / Picked it up / answered"
        ]
    );
    let seen = f.get("reader");
    assert_eq!(seen["status"], "answered");
    assert_eq!(seen["reported_reply"], "Picked it up");
    let note = f.note(seen["task"].as_str().unwrap());
    assert_eq!(note.log.last().unwrap().end, note.phase);

    // A session's own open turn is answered in place after "continue".
    let f = Fixture::new(true);
    f.submit(1, "Find the cause");
    f.submit(2, "continue");
    f.event("sender", "Stop", 2, "Both paths arm it");
    assert_eq!(story(&f.timeline()), [answered]);
    Ok(())
}

// policy: timeline.diverge
#[test]
fn diverged_sessions_keep_separate_histories() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    f.open("other");
    f.submit(2, "Do not restart");
    f.event("other", "UserPromptSubmit", 2, "Inspect logs first");
    let mut stories = Vec::new();
    for row in list(&f.store, &f.p)? {
        let all = timeline(&f.store, &f.p, row["task"].as_str().unwrap())?;
        let mut entries = all["timeline"].as_array().unwrap().clone();
        entries.retain(|e| e["type"] == "turn");
        stories.push(story(&entries));
    }
    stories.sort_by_key(Vec::len);
    assert_eq!(stories[0], ["other: Inspect logs first / - / pending"]);
    // Naming the draft kept what came before it.
    assert_eq!(
        stories[1],
        [
            "sender: Run the retry test / Ready / answered",
            "sender: Do not restart / - / pending"
        ]
    );
    Ok(())
}

// policy: timeline.dropped, timeline.pinned, note.text-limit
#[test]
fn a_full_history_drops_old_turns_but_never_the_first() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "The goal");
    f.event("sender", "Stop", 1, "Started");
    for turn in 2..=30 {
        f.submit(
            turn,
            &format!("{turn} {}", "x".repeat(policy::REQUEST_LIMIT)),
        );
        f.event(
            "sender",
            "Stop",
            turn,
            &format!("{turn} {}", "\"".repeat(policy::REPLY_LIMIT)),
        );
        let note = f.note(f.get("sender")["task"].as_str().unwrap());
        assert!(serde_json::to_string(&note.log)?.len() <= policy::LOG_LIMIT);
        assert_eq!(note.turns(), usize::from(turn));
        assert_eq!(note.log[0].request.as_deref(), Some("The goal"));
        let last = note.log.last().unwrap();
        assert!(
            last.request
                .as_deref()
                .unwrap()
                .starts_with(&format!("{turn} "))
        );
        assert_eq!(
            last.request.as_deref().unwrap().len(),
            policy::REQUEST_LIMIT
        );
        assert_eq!(last.reply.as_deref().unwrap().len(), policy::REPLY_LIMIT);
        assert!(last.shortened);
    }
    let seen = f.get("sender");
    assert!(f.note(&f.draft()).dropped > 20);
    // They left the journal, not the history.
    assert!(seen.get("dropped").is_none());
    assert_eq!(seen["turns"], 30);
    let all = timeline(&f.store, &f.p, seen["task"].as_str().unwrap())?;
    assert_eq!(all["dropped"], 0);
    assert!(f.open("reader").get("dropped").is_none());

    // One-word turns count with their metadata.
    let mut note = Note::default();
    for i in 0..2000 {
        note.finish(i, "codex:a", false, false);
    }
    let mut db = f.store.init()?;
    let tx = db.transaction()?;
    note.save(&tx, &f.p, "@many", now())?;
    assert!(note.dropped > 0 && serde_json::to_string(&note.log)?.len() <= policy::LOG_LIMIT);
    assert_eq!(note.turns(), 2000);
    Ok(())
}

// policy: timeline.lifetime
#[test]
fn the_history_expires_with_its_note_and_ends_with_its_task() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.submit(2, "Private correction");
    let mut db = f.store.init()?;
    let tx = db.transaction()?;
    let future = now() + policy::NOTE_LIFETIME + 1;
    let hidden = Note::read(&tx, &f.p, "retries", future)?.unwrap();
    assert!(hidden.log.is_empty() && hidden.dropped == 0);
    records::cleanup(&tx, future)?;
    let data: String = tx.query_row("SELECT data FROM handoffs", [], |r| r.get(0))?;
    assert!(data.contains(r#""log":[]"#) && !data.contains("Private"));
    tx.rollback()?;
    assert_eq!(f.note("retries").log.len(), 2);
    let edit = Save {
        task: "retries".into(),
        expect: 1,
        status: "done".into(),
        progress: "Fixed".into(),
        evidence: Some("test passed".into()),
        ..Save::default()
    };
    let turn = f.get("sender")["turn"].as_str().map(str::to_owned);
    checkpoint(&f.store, &f.p, edit, turn.as_deref())?;
    let all = timeline(&f.store, &f.p, "retries")?;
    assert_eq!(all["timeline"].as_array().unwrap().len(), 2);
    assert!(!all.to_string().contains("Private"));
    Ok(())
}

// policy: timeline.append, filter.credentials
#[test]
fn every_turn_passes_the_credential_filter() {
    let f = Fixture::new(false);
    f.submit(1, "Use password: hunter2");
    f.event("sender", "Stop", 1, "Set DB_PASSWORD=hunter2");
    f.submit(2, "Now the docs");
    f.event("sender", "Stop", 2, "Written");
    f.submit(3, "continue");
    f.event("sender", "Stop", 3, "Ran it with --token hunter2");
    let entries = f.timeline();
    let omitted = policy::OMITTED;
    assert_eq!(
        story(&entries),
        [
            &format!("sender: {omitted} / {omitted} / answered"),
            "sender: Now the docs / Written / answered",
            &format!("sender: - / {omitted} / answered"),
        ]
    );
    let shortened: Vec<_> = entries.iter().map(|e| e["shortened"] == true).collect();
    assert_eq!(shortened, [true, false, true]);
    let db = f.store.init().unwrap();
    let data: String = db
        .query_row("SELECT data FROM handoffs", [], |r| r.get(0))
        .unwrap();
    assert!(!data.contains("hunter2"));
}

// policy: timeline.no-next-step, timeline.read
#[test]
fn a_timeline_never_shows_a_next_step() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let edit = |expect, next: &str, status: &str| Save {
        task: "retries".into(),
        expect,
        status: status.into(),
        progress: "More checks passed".into(),
        next_step: Some(next.into()),
        evidence: Some("Log attached".into()),
        ..Save::default()
    };
    let turn = f.get("sender")["turn"].as_str().map(str::to_owned);
    checkpoint(
        &f.store,
        &f.p,
        edit(1, "Ask for access", "blocked"),
        turn.as_deref(),
    )?;
    f.event("sender", "Stop", 1, "Saved");
    f.submit(2, "Do not ship");
    let all = timeline(&f.store, &f.p, "retries")?;
    for step in ["Roll out", "Ask for access"] {
        assert!(!all.to_string().contains(step), "{all}");
    }
    let entries = all["timeline"].as_array().unwrap();
    let types: Vec<_> = entries
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, ["turn", "checkpoint", "checkpoint", "turn"]);
    assert_eq!(entries[2]["revision"], 2);
    assert_eq!(entries[2]["evidence"], "Log attached");
    assert!(entries.iter().all(|e| e.get("next_step").is_none()));
    let at: Vec<_> = entries.iter().map(|e| e["at"].as_i64()).collect();
    assert!(at.is_sorted());
    assert_eq!(
        read(&f.store, &f.p, "retries", Some(1))?["next_step"],
        "Roll out"
    );
    Ok(())
}

// policy: lookup.truncated, lookup.size, lookup.history
#[test]
fn an_opened_record_drops_whole_fields_in_a_fixed_order() -> Result<()> {
    const ORDER: [&str; 9] = [
        "reported_reply",
        "previous_request",
        "first_request",
        "changed_files",
        "evidence",
        "unblock_condition",
        "progress",
        "goal",
        "latest_request",
    ];
    // One field that cannot fit takes everything before it along.
    for lost in 0..=ORDER.len() {
        let mut full = json!({"task":"retries","kind":"checkpoint","next_step":"Roll out"});
        for (i, key) in ORDER.iter().enumerate() {
            let size = if i + 1 == lost {
                policy::LOOKUP_LIMIT
            } else {
                9
            };
            full[*key] = json!("x".repeat(size));
        }
        let seen = view::compact(full.clone(), false, false, Some("brain history".into()))?;
        assert!(seen.to_string().len() < policy::LOOKUP_LIMIT);
        for (i, key) in ORDER.iter().enumerate() {
            let expected = (i >= lost).then_some(&full[*key]);
            assert_eq!(seen.get(*key), expected, "{key} after losing {lost}");
        }
        if lost == 0 {
            assert_eq!(seen, full);
            continue;
        }
        assert_eq!(seen["truncated"], true);
        assert_eq!(seen["kind"], "review");
        assert_eq!(seen["reason"], "open_full_record");
        assert!(seen["next_step"].is_null());
        assert_eq!(seen["history"], "brain history");
        assert!(seen.get("trail_omitted").is_none());
    }
    Ok(())
}

// policy: trail.fit, lookup.size
#[test]
fn a_trail_that_does_not_fit_changes_nothing_else() -> Result<()> {
    let history = || Some("brain history".to_owned());
    let own = ["files_edited", "last_command", "dropped_tools"];
    let command = json!({"command":"make","phase":"started"});
    let (mut whole, mut cut, mut reviews) = (0, 0, 0);
    for reason in [None, Some("head_changed")] {
        for earlier in [true, false] {
            for size in policy::LOOKUP_LIMIT - 500..policy::LOOKUP_LIMIT + 20 {
                let mut plain = json!({"kind":"checkpoint","next_step":"Roll out"});
                if let Some(reason) = reason {
                    plain = json!({"kind":"review","next_step":null,"reason":reason});
                }
                plain["progress"] = json!("x".repeat(size));
                let mut full = plain.clone();
                full["files_edited"] = json!(["a".repeat(150)]);
                full["last_command"] = command.clone();
                full["dropped_tools"] = json!(7);
                let expected = view::compact(plain, earlier, false, history())?;
                let mut seen = view::compact(full.clone(), earlier, true, history())?;
                assert!(seen.to_string().len() < policy::LOOKUP_LIMIT);
                for key in ["kind", "reason", "truncated", "next_step"] {
                    assert_eq!(seen.get(key), expected.get(key), "{key} at {size}");
                }
                if seen.get("truncated").is_some() {
                    reviews += 1;
                    assert_eq!(seen["trail_omitted"], true);
                    continue;
                }
                let kept = seen["files_edited"] == full["files_edited"];
                if kept {
                    whole += 1;
                    assert!(seen.get("trail_omitted").is_none());
                    assert_eq!(seen["last_command"], command);
                } else if seen.get("trail_omitted").is_some() && seen.get("history").is_some() {
                    cut += 1;
                }
                // Nothing but the trail and its two notes is different.
                for key in own.iter().chain(&["trail_omitted"]) {
                    seen.as_object_mut().unwrap().remove(*key);
                }
                if expected.get("history").is_none() {
                    seen.as_object_mut().unwrap().remove("history");
                }
                assert_eq!(seen, expected);
            }
        }
    }
    assert!(
        whole > 0 && cut > 0 && reviews > 0,
        "{whole} {cut} {reviews}"
    );
    Ok(())
}

// policy: lookup.size
#[test]
fn a_request_at_its_limit_still_opens_with_its_text() {
    for turns in 1..=3 {
        let f = Fixture::new(false);
        let request = |turn: u8| {
            let start = format!("Request {turn} ");
            let rest = "x".repeat(policy::REQUEST_LIMIT - start.len());
            start + &rest
        };
        for turn in 1..=turns {
            f.submit(turn, &request(turn));
        }
        f.event("sender", "Stop", turns, &"y".repeat(policy::REPLY_LIMIT));
        let seen = f.open("reader");
        assert_eq!(seen["latest_request"], request(turns), "{turns} turns");
        assert!(seen.to_string().len() < policy::LOOKUP_LIMIT);
    }
}

// policy: timeline.old-notes
#[test]
fn a_note_from_the_previous_release_reads_as_before() -> Result<()> {
    for answered in [true, false] {
        let f = Fixture::new(false);
        f.submit(1, "Find the cause");
        let task = f.get("sender")["task"].as_str().unwrap().to_owned();
        let version = f.note(&task).version;
        let old = format!(
            r#"{{"version":"{version}","generation":"g","covered_revision":null,"source":"codex:sender","phase":"pending","request":"Find the cause","previous_request":null,"answer":null,"limited":false,"partial":false,"requested_by":"codex:sender","conflict":false,"head":null,"updated":{}}}"#,
            now()
        );
        let changed = f
            .store
            .init()?
            .execute("UPDATE handoffs SET data=?1", [&old])?;
        assert_eq!(changed, 1);
        let rows = list(&f.store, &f.p)?;
        assert_eq!(rows[0]["goal"], "Find the cause");
        let seen = f.open("reader");
        assert_eq!(seen["latest_request"], "Find the cause");
        assert_eq!(seen["reason"], "unanswered_request");
        for new in ["first_request", "dropped", "history"] {
            assert!(seen.get(new).is_none(), "{new}");
        }
        // Its request is the oldest one known, so it is the first turn.
        assert_eq!(
            story(&f.timeline()),
            ["sender: Find the cause / - / pending"]
        );
        if answered {
            // Its own session can still answer.
            f.event("sender", "Stop", 1, "Both paths arm it");
            let done = f.get("sender");
            assert_eq!(done["reported_reply"], "Both paths arm it");
            assert_eq!(done["kind"], "draft");
            assert_eq!(
                story(&f.timeline()),
                ["sender: Find the cause / Both paths arm it / answered"]
            );
        } else {
            f.submit(2, "Fix it");
            let next = f.get("sender");
            assert_eq!(next["previous_request"], "Find the cause");
            assert_eq!(next["turns"], 2);
            assert_eq!(next["first_request"], "Find the cause");
            assert_eq!(list(&f.store, &f.p)?[0]["goal"], "Find the cause");
        }
    }
    Ok(())
}

impl Fixture {
    /// Send one event that names a session file, as every client does.
    fn event_with(&self, id: &str, name: &str, turn: u8, text: &str, path: Value) {
        let e = json!({"hook_event_name":name,"cwd":self.p.cwd,"session_id":id,"source":"resume",
            "turn_id":format!("t{turn}"),"prompt":text,"last_assistant_message":text,
            "transcript_path":path});
        hook(&self.store, "claude", e.to_string().as_bytes());
    }
    fn pointers(&self, task: &str) -> Vec<Value> {
        let all = transcripts(&self.store, &self.p, task).unwrap();
        assert_eq!(all["about"], policy::TRANSCRIPT_NOTE);
        all["transcripts"].as_array().unwrap().clone()
    }
    /// Everything stored about notes and sessions.
    fn stored(&self) -> String {
        let db = self.store.init().unwrap();
        let sql = "SELECT group_concat(data) FROM
            (SELECT data FROM handoffs UNION ALL SELECT data FROM session_links)";
        let all: Option<String> = db.query_row(sql, [], |r| r.get(0)).unwrap();
        all.unwrap_or_default()
    }
    fn only_task(&self) -> String {
        let rows = list(&self.store, &self.p).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows[0]["task"].as_str().unwrap().into()
    }
}

// policy: transcript.opt-in, transcript.opt-out, transcript.marker
#[test]
fn a_transcript_path_is_kept_only_while_the_project_allows_it() -> Result<()> {
    let f = Fixture::new(true);
    let path = f._dir.path().join("session.jsonl");
    let send = |turn| {
        f.event_with("s", "UserPromptSubmit", turn, "Fix it", json!(path));
        f.event_with("s", "Stop", turn, "Fixed", json!(path));
    };
    let hidden = || {
        assert!(!f.stored().contains("transcript"), "{}", f.stored());
        assert!(!f.stored().contains("session.jsonl"));
        assert!(transcripts(&f.store, &f.p, &f.only_task()).is_err());
    };
    send(1);
    hidden();
    f.store.allow_transcripts(&f.p, true)?;
    f.store.allow_transcripts(&f.p, true)?;
    assert!(f.pointers(&f.only_task()).is_empty());
    send(2);
    assert_eq!(f.pointers(&f.only_task()).len(), 1);
    let marker = fs::read_dir(f._dir.path())?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().contains(".transcripts-"))
        .unwrap();
    assert_eq!(marker.metadata()?.len(), 0);
    let linked = f._dir.path().join("linked");
    git(
        &f.p.top,
        &["worktree", "add", "-q", linked.to_str().unwrap()],
    );
    assert!(f.store.transcripts(&Project::discover(&linked)?));
    // Enrolling again after a missed event is not a new choice.
    f.store.mark_gap(&f.p);
    f.store.enroll(&f.p, true)?;
    assert!(f.store.transcripts(&f.p));

    send(3);
    // A command that names the file that a pointer led to is reduced.
    let call = json!({"hook_event_name":"PostToolUse","cwd":f.p.cwd,"session_id":"s",
        "turn_id":"t3","tool_use_id":"c","tool_name":"Bash","transcript_path":path,
        "tool_input":{"command":format!("grep cause {}", path.display())}});
    record(&f.store, "claude", call.to_string().as_bytes());
    assert!(fs::read_to_string(&f.trails()[0])?.contains("grep"));
    assert!(!f.traces().contains("session.jsonl"));
    f.store.allow_transcripts(&f.p, false)?;
    hidden();
    assert!(f.trails().is_empty());
    assert_eq!(f.get_as("claude:s")["turns"], 1, "the text stays");
    send(4);
    hidden();
    f.store.allow_transcripts(&f.p, true)?;
    assert!(f.pointers(&f.only_task()).is_empty(), "nothing comes back");

    send(5);
    assert!(f.stored().contains("session.jsonl") && f.trails().len() == 1);
    f.store.enroll(&f.p, false)?;
    assert!(!f.stored().contains("session.jsonl") && f.trails().is_empty());
    assert!(!f.store.transcripts(&f.p));
    // 0.4.0 disables capture without knowing about the marker.
    f.store.allow_transcripts(&f.p, true)?;
    f.store.enroll(&f.p, true)?;
    assert!(!f.store.transcripts(&f.p));
    Ok(())
}

// policy: transcript.pointer-only
#[test]
fn a_transcript_is_never_opened() -> Result<()> {
    let f = Fixture::new(false);
    f.store.allow_transcripts(&f.p, true)?;
    // A writer waits on a FIFO until somebody opens it to read, however briefly.
    let fifo = f._dir.path().join("fifo.jsonl");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status()?;
    assert!(made.success());
    let (ready, begun) = std::sync::mpsc::channel();
    let writer = thread::spawn({
        let fifo = fifo.clone();
        move || {
            ready.send(()).unwrap();
            fs::OpenOptions::new().write(true).open(fifo).map(drop)
        }
    });
    begun.recv()?;
    thread::sleep(std::time::Duration::from_millis(100));
    for name in ["SessionStart", "UserPromptSubmit", "Stop"] {
        f.event_with("s", name, 1, "Fix it", json!(fifo));
    }
    let task = f.only_task();
    let [shown] = &f.pointers(&task)[..] else {
        panic!("one session")
    };
    assert_eq!(shown["exists"], true);
    assert!(shown["size"].is_null() && shown["recorded_size"].is_null());
    timeline(&f.store, &f.p, &task)?;
    f.open("reader");
    thread::sleep(std::time::Duration::from_millis(100));
    assert!(!writer.is_finished(), "Brain opened the file");
    // The same check does notice a reader.
    fs::File::open(&fifo)?;
    writer.join().unwrap()?;

    // Only the size of a readable file is kept.
    let file = f._dir.path().join("real.jsonl");
    fs::write(&file, "tool output 4f1d")?;
    f.event_with("s", "UserPromptSubmit", 2, "Go on", json!(file));
    assert_eq!(f.pointers(&task)[0]["size"], 16);
    let everything = format!("{} {}", f.stored(), timeline(&f.store, &f.p, &task)?);
    assert!(!everything.contains("4f1d"));
    Ok(())
}

// policy: transcript.recorded
#[test]
fn each_session_of_a_task_has_one_pointer_and_the_latest_wins() -> Result<()> {
    let f = Fixture::new(false);
    f.store.allow_transcripts(&f.p, true)?;
    let file = |id: &str| f._dir.path().join(format!("{id}.jsonl"));
    f.event_with("a", "UserPromptSubmit", 1, "Fix it", json!(file("a")));
    let task = f.only_task();
    let first = f.pointers(&task).remove(0);
    assert_eq!(first["source"], "claude:a");
    assert_eq!(first["client"], "claude");
    assert_eq!(first["path"], json!(file("a")));
    assert_eq!(first["exists"], false);
    assert!(first["recorded_size"].is_null());
    fs::write(file("a"), "12345")?;
    f.event_with("a", "Stop", 1, "Fixed", json!(file("a")));
    fs::write(file("a"), "1234567")?;
    // The client may stop naming a file. What was recorded still stands.
    f.event_with("a", "SessionStart", 0, "", Value::Null);
    let [seen] = &f.pointers(&task)[..] else {
        panic!("one session")
    };
    assert_eq!(
        (&seen["recorded_size"], &seen["size"]),
        (&json!(5), &json!(7))
    );
    assert!(seen["recorded_at"].as_i64() >= first["recorded_at"].as_i64());

    // A receiver counts from the moment it opens the task, even if it is killed.
    // Its pointer changes nothing that another reader's offer depends on.
    let before = f.note(&task);
    let other = f.offer("other");
    let ask =
        json!({"hook_event_name":"SessionStart","cwd":f.p.cwd,"session_id":"b","source":"startup"});
    hook(&f.store, "codex", ask.to_string().as_bytes());
    let ask = json!({"hook_event_name":"UserPromptSubmit","cwd":f.p.cwd,"session_id":"b",
        "turn_id":"t","prompt":"continue","transcript_path":file("b")});
    let hint = hook(&f.store, "codex", ask.to_string().as_bytes()).unwrap();
    assert!(!hint.contains("jsonl"));
    assert_eq!(f.pointers(&task).len(), 1);
    let at = hint.find("h.").unwrap();
    open(&f.store, &f.p, &hint[at..at + 34], Some("codex:b"))?.unwrap();
    let sources = |all: Vec<Value>| -> Vec<_> {
        all.iter()
            .map(|v| v["source"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(sources(f.pointers(&task)), ["claude:a", "codex:b"]);
    let after = f.note(&task);
    assert_eq!(
        (after.version, after.updated),
        (before.version, before.updated)
    );
    assert!(open(&f.store, &f.p, &other, Some("codex:other"))?.is_some());

    // A prompt that continues the task moves its session to the end of the list.
    f.event_with("a", "UserPromptSubmit", 2, "Now the docs", json!(file("a")));
    assert_eq!(sources(f.pointers(&task)), ["codex:b", "claude:a"]);
    for i in 0..policy::MAX_TRANSCRIPTS {
        let mut db = f.store.init()?;
        let tx = db.transaction()?;
        let mut s = Session::get(&tx, &f.p, "claude:a", now())?.unwrap();
        s.transcript.as_mut().unwrap().source = format!("claude:n{i}");
        s.point(&tx, &f.p, now())?;
        tx.commit()?;
    }
    let kept = sources(f.pointers(&task));
    assert_eq!(kept.len(), policy::MAX_TRANSCRIPTS);
    assert!(kept.iter().all(|s| s.starts_with("claude:n")));
    Ok(())
}

// policy: transcript.path
#[test]
fn a_path_that_cannot_be_shown_safely_is_ignored() -> Result<()> {
    let f = Fixture::new(false);
    f.store.allow_transcripts(&f.p, true)?;
    let long = |n: usize| format!("/{}", "x".repeat(n - 1));
    for (i, (path, kept)) in [
        (json!(long(policy::TRANSCRIPT_PATH_LIMIT)), true),
        (json!(long(policy::TRANSCRIPT_PATH_LIMIT + 1)), false),
        (json!("/home/me/a b/í.jsonl"), true),
        (json!("session.jsonl"), false),
        (json!("~/session.jsonl"), false),
        (json!(""), false),
        (json!("/tmp/a\nb.jsonl"), false),
        (json!("/tmp/a\u{1b}[2Jb.jsonl"), false),
        (json!("/tmp/a\u{202e}b.jsonl"), false),
        (json!("/tmp/a\u{2066}b.jsonl"), false),
        (json!("/tmp/a\u{200b}b.jsonl"), false),
        (json!("/tmp/a\u{feff}b.jsonl"), false),
        (Value::Null, false),
        (json!(["/tmp/a"]), false),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("s{i}");
        f.event_with(&id, "UserPromptSubmit", 1, "Fix it", path.clone());
        let seen = f.get_as(&format!("claude:{id}"));
        let shown = f.pointers(seen["task"].as_str().unwrap());
        assert_eq!(shown.len(), usize::from(kept), "{path}");
        assert!(!f.store.gap(&f.p));
    }
    Ok(())
}

// policy: transcript.lifetime
#[test]
fn a_transcript_pointer_goes_when_its_note_does() -> Result<()> {
    let f = Fixture::new(true);
    f.store.allow_transcripts(&f.p, true)?;
    let path = json!("/tmp/session.jsonl");
    f.event_with("s", "UserPromptSubmit", 1, "Fix it", path.clone());
    let turn = f.get_as("claude:s")["turn"].as_str().map(str::to_owned);
    let edit = |expect: i64, status: &str| Save {
        task: "retries".into(),
        expect,
        status: status.into(),
        goal: Some("Fix retries".into()),
        progress: "Checked".into(),
        next_step: (status != "done").then(|| "Roll out".into()),
        evidence: Some("passed".into()),
        ..Save::default()
    };
    checkpoint(&f.store, &f.p, edit(0, "active"), turn.as_deref())?;
    assert_eq!(f.pointers("retries").len(), 1, "naming a draft keeps it");
    let mut db = f.store.init()?;
    let old = now() - policy::NOTE_LIFETIME - 1;
    let expire = |db: &Connection| -> Result<()> {
        db.execute("UPDATE session_links SET updated=?1", [old])?;
        db.execute(
            "UPDATE handoffs SET updated=?1,data=json_set(data,'$.updated',?1)",
            [old],
        )?;
        Ok(())
    };
    expire(&db)?;
    assert!(f.pointers("retries").is_empty());
    let tx = db.transaction()?;
    records::cleanup(&tx, now())?;
    tx.commit()?;
    assert!(!f.stored().contains("session.jsonl"));
    // The old session comes back without a request. Its expired task has no text
    // to go with a pointer, and nothing would ever clean it up.
    f.event_with("s", "SessionStart", 0, "", path.clone());
    assert!(f.pointers("retries").is_empty());
    assert!(f.note("retries").transcripts.is_empty());
    let data: String = db.query_row("SELECT data FROM handoffs", [], |r| r.get(0))?;
    assert!(!data.contains("session.jsonl"));

    f.event_with("s", "UserPromptSubmit", 2, "Try again", path);
    assert_eq!(f.pointers("retries").len(), 1);
    let turn = f.get_as("claude:s")["turn"].as_str().map(str::to_owned);
    checkpoint(&f.store, &f.p, edit(1, "done"), turn.as_deref())?;
    assert!(f.pointers("retries").is_empty());
    let notes: i64 = db.query_row("SELECT count(*) FROM handoffs", [], |r| r.get(0))?;
    assert_eq!(notes, 0);
    Ok(())
}

/// Tool calls reach Brain through their own command.
impl Fixture {
    fn tool(&self, id: &str, event: &str, turn: u8, call: &str, tool: &str, command: &str) {
        let e = json!({"hook_event_name":event,"cwd":self.p.cwd,"session_id":id,
            "turn_id":format!("t{turn}"),"tool_use_id":store::digest(call),"tool_name":tool,
            "tool_input":{"command":command},"tool_response":"PRIVATE OUTPUT"});
        record(&self.store, "codex", e.to_string().as_bytes());
    }
    fn edit(&self, turn: u8, names: &[&str]) {
        let files = names.iter().map(|n| format!("*** Update File: {n}\n-a\n"));
        let patch = format!(
            "*** Begin Patch\n{}*** End Patch",
            files.collect::<String>()
        );
        let call = format!("edit {names:?} {:?}", std::time::Instant::now());
        self.tool("sender", "PostToolUse", turn, &call, "apply_patch", &patch);
    }
    fn shell(&self, turn: u8, command: &str) {
        for event in ["PreToolUse", "PostToolUse"] {
            self.tool("sender", event, turn, command, "Bash", command);
        }
    }
    fn trails(&self) -> Vec<PathBuf> {
        let files = fs::read_dir(self._dir.path()).unwrap();
        let files = files.map(|f| f.unwrap().path());
        files
            .filter(|f| f.to_str().unwrap().contains(".trail-"))
            .collect()
    }
    /// These turns, following the command for the rest of each read.
    fn pages(&self, task: &str, range: &str) -> Vec<Value> {
        let mut all = Vec::new();
        let mut range = range.to_owned();
        loop {
            let turns = Past::Turns(Range::parse(&range).unwrap());
            let page = past(&self.store, &self.p, task, &turns, Form::Json).unwrap();
            assert!(printed(&page) <= policy::TIMELINE_LIMIT);
            let entries = page["timeline"].as_array().unwrap();
            assert!(!entries.is_empty());
            all.extend(entries.clone());
            let Some(rest) = page["rest"].as_str() else {
                return all;
            };
            let words = shell_words::split(rest).unwrap();
            assert_eq!(words[words.len() - 5..][..3], ["resume", task, "--turns"]);
            range.clone_from(&words[words.len() - 2]);
        }
    }
    /// Everything a printed command leads to.
    fn read_on(&self, command: &Value) -> Vec<Value> {
        let page = self.follow(command);
        let mut all = entries(&page);
        if page["rest"].is_string() {
            all.extend(self.read_on(&page["rest"]));
        }
        all
    }
    /// The commands and files of one task, oldest first.
    fn did(&self, task: &str) -> Vec<String> {
        let entries = self.pages(task, "0-9999");
        entries
            .iter()
            .filter(|e| e["type"] == "tool")
            .map(|e| match e["command"].as_str() {
                Some(command) => format!("{command} {}", e["phase"].as_str().unwrap()),
                None => e["files"].to_string(),
            })
            .collect()
    }
}

// policy: trail.armed
#[test]
fn only_a_captured_session_has_a_trail() {
    let f = Fixture::new(false);
    f.shell(1, "early");
    f.event("sender", "SessionStart", 0, "");
    f.shell(1, "early");
    assert!(f.trails().is_empty());
    f.submit(1, "Fix the timer");
    f.shell(1, "ls");
    f.tool("other", "PreToolUse", 1, "a", "Bash", "stranger");
    assert_eq!(
        f.did(list(&f.store, &f.p).unwrap()[0]["task"].as_str().unwrap()),
        ["ls ended"]
    );
    let [path] = &f.trails()[..] else { panic!() };
    let before = fs::read(path).unwrap();
    f.store.mark_gap(&f.p);
    f.shell(1, "paused");
    assert_eq!(fs::read(path).unwrap(), before);
}

// policy: trail.turn
#[test]
fn each_call_stays_with_its_task_and_turn() -> Result<()> {
    let f = Fixture::new(true);
    f.submit(1, "Fix the timer");
    f.shell(1, "one");
    f.tool("sender", "PreToolUse", 1, "slow", "Bash", "slow");
    let draft = list(&f.store, &f.p)?[0]["task"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(f.did(&draft), ["one ended", "slow started"]);
    // Naming the draft keeps what came before and after.
    f.save(0, f.get("sender")["turn"].as_str())?;
    f.shell(1, "two");
    let done = |status: &str| Save {
        task: "retries".into(),
        expect: 1,
        status: status.into(),
        progress: "Fixed".into(),
        evidence: Some("test passed".into()),
        source: Some("codex:sender".into()),
        ..Save::default()
    };
    assert_eq!(f.did("retries"), ["one ended", "slow started", "two ended"]);
    f.event("sender", "Stop", 1, "Fixed");

    // The next session continues it, and later moves on to work of its own.
    f.open("reader");
    f.tool("reader", "PreToolUse", 1, "r", "Bash", "theirs");
    f.submit(2, "Also the docs");
    f.tool("sender", "PostToolUse", 1, "slow", "Bash", "slow");
    f.shell(2, "three");
    let all = f.did("retries");
    assert_eq!(
        all,
        [
            "one ended",
            "slow ended",
            "two ended",
            "theirs started",
            "three ended"
        ]
    );
    let entries = timeline(&f.store, &f.p, "retries")?["timeline"].clone();
    let at = |find: &str| {
        let mut entries = entries.as_array().unwrap().iter();
        entries.position(|e| e.to_string().contains(find)).unwrap()
    };
    assert!(at("slow") < at("Also the docs") && at("Also the docs") < at("three"));

    // A completed task absorbs nothing more, and new work does not inherit it.
    let turn = f.get("sender")["turn"].as_str().map(str::to_owned);
    checkpoint(&f.store, &f.p, done("done"), turn.as_deref())?;
    f.shell(2, "after");
    f.submit(3, "Something new");
    f.shell(3, "four");
    f.tool("sender", "PostToolUse", 2, "late", "Bash", "late");
    let next = list(&f.store, &f.p)?;
    assert_eq!(next.len(), 1);
    assert_eq!(f.did(next[0]["task"].as_str().unwrap()), ["four ended"]);
    assert!(f.did("retries").is_empty());
    Ok(())
}

// policy: trail.limit
#[test]
fn a_full_trail_drops_the_oldest_calls_and_counts_them() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "Fix the timer");
    let total = 900;
    for i in 0..total {
        // All within one turn, where no prompt hook can help.
        f.shell(1, &format!("call {i} {}", "x".repeat(80)));
    }
    let size: u64 = f.trails().iter().map(|p| p.metadata().unwrap().len()).sum();
    assert!(size <= (policy::TRAIL_LIMIT + 2 * policy::TRAIL_LINE_LIMIT) as u64);
    assert_eq!(f.trails().len(), 2);
    let task = list(&f.store, &f.p)?[0]["task"]
        .as_str()
        .unwrap()
        .to_owned();
    let kept = f.did(&task);
    let all = timeline(&f.store, &f.p, &task)?;
    assert_eq!(all["dropped_tools"], total - kept.len());
    assert!(kept.len() > 50);
    for (i, command) in kept.iter().rev().enumerate() {
        assert!(
            command.starts_with(&format!("call {} ", total - 1 - i)),
            "{command}"
        );
    }
    let seen = f.open("reader");
    assert_eq!(seen["dropped_tools"], total - kept.len());
    // Two hooks can find the file full at the same moment.
    thread::scope(|s| {
        for id in 0..4 {
            let f = &f;
            s.spawn(move || (0..150).for_each(|i| f.shell(1, &format!("thread {id} call {i}"))));
        }
    });
    let seen = |f: &Fixture, task: &str| {
        let all = timeline(&f.store, &f.p, task).unwrap();
        all["dropped_tools"].as_u64().unwrap() + f.did(task).len() as u64
    };
    // None is lost. A thread can stall between the two hooks of a call.
    let made = total as u64 + 600;
    assert!((made..=made + 4).contains(&seen(&f, &task)));

    // A call that outlasts the log counts as dropped and is listed at its end.
    let f = Fixture::new(false);
    f.submit(1, "Fix the timer");
    f.tool("sender", "PreToolUse", 1, "long", "Bash", "make world");
    (0..500).for_each(|i| f.shell(1, &format!("call {i} {}", "x".repeat(80))));
    f.tool("sender", "PostToolUse", 1, "long", "Bash", "make world");
    let task = f.tasks().remove(0);
    assert_eq!(f.did(&task).last().unwrap(), "make world ended");
    assert_eq!(seen(&f, &task), 502);
    Ok(())
}

// policy: trail.lifetime
#[test]
fn a_trail_goes_with_its_note() -> Result<()> {
    let start = || {
        let f = Fixture::new(false);
        f.submit(1, "Fix the timer");
        f.shell(1, "PRIVATE");
        assert_eq!(f.trails().len(), 1);
        f
    };
    for enable in [false, true] {
        let f = start();
        f.store.mark_gap(&f.p);
        f.store.enroll(&f.p, enable)?;
        assert!(f.trails().is_empty(), "enable {enable}");
    }
    // An expired note takes its calls along, but leaves those of newer work.
    let f = start();
    let old = list(&f.store, &f.p)?[0]["task"]
        .as_str()
        .unwrap()
        .to_owned();
    let db = f.store.init()?;
    let text: String = db.query_row("SELECT data FROM handoffs", [], |r| r.get(0))?;
    let mut data: Value = serde_json::from_str(&text)?;
    let past = now() - policy::NOTE_LIFETIME - 1;
    data["updated"] = json!(past);
    db.execute(
        "UPDATE handoffs SET updated=?1, data=?2",
        (past, data.to_string()),
    )?;
    assert!(read(&f.store, &f.p, &old, None).is_err());
    f.submit(2, "Write the docs");
    f.shell(2, "newer");
    let bytes: String = f
        .trails()
        .iter()
        .map(|p| fs::read_to_string(p).unwrap())
        .collect();
    assert!(!bytes.contains("PRIVATE") && bytes.contains("newer"));

    // Files that no note leads to go by their age, a batch at a time.
    let f = start();
    let batch = policy::CLEANUP_BATCH as usize;
    for i in 0..batch + 3 {
        let path = store::suffix(&f.store.path, &format!(".trail-lost-{i}"));
        let file = fs::File::create(path)?;
        file.set_modified(std::time::UNIX_EPOCH)?;
    }
    f.event("sender", "Stop", 1, "Done");
    assert_eq!(f.trails().len(), 1 + 3);
    f.submit(2, "Next");
    assert_eq!(f.trails().len(), 1);
    Ok(())
}

// policy: trail.filter, trail.own-commands, trail.no-output, trail.outside
#[test]
fn a_trail_keeps_no_secret_output_or_foreign_path() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "Fix the timer");
    let long = "🍏".repeat(policy::COMMAND_LIMIT);
    for command in [
        "deploy --token hunter2hunter2",
        "DB_PASSWORD=hunter2 make",
        "brain checkpoint retries --next 'Roll out'",
        "/bin/brain --db '/my db' resume retries",
        "cd x && brain checkpoint retries --next 'Roll out'",
        "brain resume x; rm out",
        &long,
    ] {
        f.shell(1, command);
    }
    f.shell(
        1,
        "apply_patch <<'EOF'\n*** Begin Patch\n*** Add File: x\n+PRIVATE",
    );
    f.edit(1, &["../../elsewhere/PRIVATE.txt"]);
    f.edit(1, &["src/a.rs", "/etc/PRIVATE", "DB_PASSWORD=hunter2"]);
    let bytes = fs::read_to_string(&f.trails()[0])?;
    for bad in ["hunter2", "Roll out", "PRIVATE", "elsewhere", "etc"] {
        assert!(!bytes.contains(bad), "{bad}: {bytes}");
    }
    let tools: Vec<_> = f
        .timeline()
        .into_iter()
        .filter(|e| e["type"] == "tool")
        .collect();
    let commands: Vec<_> = tools.iter().filter_map(|e| e["command"].as_str()).collect();
    assert_eq!(commands[..2], ["deploy", "make"]);
    assert!(tools[..2].iter().all(|e| e["omitted"] == true));
    assert_eq!(commands[2..4], ["cd x && brain checkpoint", "brain resume"]);
    assert_eq!(commands[4].len(), policy::COMMAND_LIMIT);
    assert_eq!(commands[5], "apply_patch <<'EOF'");
    assert!(tools[2..6].iter().all(|e| e["shortened"] == true));
    let [outside, mixed] = &tools[6..] else {
        panic!("{tools:?}")
    };
    assert_eq!(outside["outside"], true);
    assert!(outside.get("files").is_none());
    assert_eq!(mixed["files"], json!(["src/a.rs"]));
    assert!(mixed["outside"] == true && mixed["shortened"] == true);
    Ok(())
}

// policy: trail.secrets
#[test]
fn a_command_with_a_credential_leaves_only_its_program() {
    let f = Fixture::new(false);
    f.submit(1, "Fix the timer");
    let omitted = policy::OMITTED;
    let secrets = [
        ("curl -u bob:hunter2 host", "curl"),
        ("curl -ubob:hunter2 host", "curl"),
        ("curl -sSu 'bob:hunter2' host", "curl"),
        ("curl -u \"bob smith:hunter2\" host", "curl"),
        ("curl --user bob:hunter2 host", "curl"),
        ("curl --user=bob:hunter2 host", "curl"),
        ("curl --proxy-user bob:hunter2 host", "curl"),
        ("curl \\\n  -u \\\n  bob:hunter2 host", "curl"),
        ("/usr/bin/mysql -phunter2 db", "mysql"),
        ("mysql -p'hunter2' db", "mysql"),
        ("bash -c \"mysql -phunter2\"", "bash"),
        ("docker exec db mysqldump -phunter2 app", "docker"),
        ("mariadb -uroot -phunter2", "mariadb"),
        ("7z x -phunter2 a.7z", omitted),
        ("tool -phunter2", "tool"),
        ("tool '-phunter2'", "tool"),
        ("plink -pw hunter2 host", "plink"),
        ("go test -parallel 4 && tool -phunter2", "go"),
        ("mysql -ppage=hunter2", "mysql"),
        ("mysql -page=hunter2 db", "mysql"),
        ("docker login -u bob -p hunter2", "docker"),
        ("sshpass -p hunter2 ssh host", "sshpass"),
        ("mysql --password hunter2", "mysql"),
        ("mysql --password=hunter2", "mysql"),
        ("tool --pass hunter2", "tool"),
        ("tool --pass=hunter2", "tool"),
        ("java -storepass hunter2", "java"),
        ("openssl rsa -passin pass:hunter2", "openssl"),
        ("tool --token hunter2", "tool"),
        ("tool --token=hunter2", "tool"),
        ("tool --auth-token hunter2", "tool"),
        ("tool --api-key hunter2", "tool"),
        ("tool --apikey=hunter2", "tool"),
        ("tool --secret hunter2", "tool"),
        ("tool --client-secret=hunter2", "tool"),
        ("tool --secret-string hunter2", "tool"),
        ("tool --auth hunter2", "tool"),
        ("tool --auth=hunter2", "tool"),
        ("tool --private-key hunter2", "tool"),
        ("curl --cookie s=hunter2 host", "curl"),
        ("curl -b s=hunter2 host", "curl"),
        ("psql postgres://bob:hunter2@host/db", "psql"),
        ("psql postgres://:hunter2/x@host/db", "psql"),
        ("git clone https://hunter2@host/x", "git"),
        ("curl -H 'Authorization: hunter2' host", "curl"),
        ("curl -H 'Authorization: Basic hunter2' host", "curl"),
        ("curl -H Cookie:s=hunter2 host", "curl"),
        ("curl -H \"X-Api-Key: hunter2\" host", "curl"),
        ("curl -H 'x-goog-api-key:hunter2' host", "curl"),
        ("FOO_TOKEN=hunter2 cmd --flag", "cmd"),
        ("A=1 FOO_TOKEN='x hunter2' ./bin/cmd", "cmd"),
        ("FOO_TOKEN=\"$A hunter2\" cmd", "cmd"),
        ("export FOO_TOKEN=hunter2", "export"),
        ("export A=1 DB_PASSWORD=hunter2; run", "export"),
        ("MY_SECRET_ID=hunter2 cmd", "cmd"),
        ("DB_PASSWD=hunter2 cmd", "cmd"),
        ("SSH_KEY_DATA=hunter2 cmd", "cmd"),
        ("AWS_CREDENTIALS=hunter2 cmd", "cmd"),
        ("BASIC_AUTH=hunter2 cmd", "cmd"),
        ("db_password=hunter2 cmd", "cmd"),
        ("MYSQL_PWD=hunter2 mysql", "mysql"),
        ("docker run -e FOO_TOKEN=hunter2 image", "docker"),
        ("docker run --env=FOO_TOKEN=hunter2 image", "docker"),
        ("set -x FOO_TOKEN hunter2", "set"),
        ("npm config set //host/:_authToken hunter2", "npm"),
        ("echo hunter2 | docker login --password-stdin", "echo"),
        ("echo hunter2 | sudo -S ls", "echo"),
        ("echo bob:hunter2 | chpasswd", "echo"),
        (
            "curl -d \"{\\\"password\\\":\\\"hunter2\\\"}\" host",
            "curl",
        ),
        ("curl -d 'a=b&pwd=hunter2' host", "curl"),
        ("curl -d '{\"pass\": \"hunter2\"}' host", "curl"),
        ("DB_PW=hunter2 cmd", "cmd"),
        ("GH_PAT=hunter2 cmd", "cmd"),
        ("tool --pat hunter2", "tool"),
        ("curl 'https://h/c?sv=1&sig=hunter2'", "curl"),
        ("curl 'https://h/c?X-Amz-Signature=hunter2'", "curl"),
        (
            "curl https://hooks.slack.com/services/T0/B0/hunter2",
            "curl",
        ),
        ("curl https://api.telegram.org/bot12:hunter2/send", "curl"),
        ("gh secret set A -b hunter2", "gh"),
        ("fly secrets set A=hunter2", "fly"),
        ("vault kv put a b=hunter2", "vault"),
        ("vault login hunter2", "vault"),
        ("cargo login hunter2", "cargo"),
        ("python -c \"x.login('me', 'hunter2')\"", "python"),
        ("heroku config:set A=hunter2", "heroku"),
        ("kubectl create x --from-literal=a=hunter2", "kubectl"),
        ("gh variable set A --body hunter2", "gh"),
        ("aws ssm put-parameter --value hunter2", "aws"),
        ("psql -c \"CREATE USER a IDENTIFIED BY 'hunter2'\"", "psql"),
        ("psql -c \"ALTER USER a WITH PASSWORD 'hunter2'\"", "psql"),
        ("htpasswd -b f a hunter2", "htpasswd"),
        ("echo 'machine a hunter2' >> ~/.netrc", "echo"),
        ("unzip -P hunter2 a.zip", "unzip"),
        ("ldapsearch -D a -w hunter2", "ldapsearch"),
        ("http -a bob:hunter2 host", "http"),
        ("ssh-keygen -N hunter2 -f k", "ssh-keygen"),
        ("openssl enc -aes-256-cbc -k hunter2", "openssl"),
        ("smbclient //h/s -U bob%hunter2", "smbclient"),
        ("doctl auth init -t hunter2", "doctl"),
        ("cat <<< hunter2", "cat"),
        ("jq -n --arg pw hunter2", "jq"),
        ("vercel env add A hunter2", "vercel"),
        ("echo hunter2 > token.txt", "echo"),
        ("echo hunter2 | tee deploy.key", "echo"),
        // The name of the program is uncertain, so nothing is left.
        ("FOO_TOKEN=$(echo hunter2 x) cmd", omitted),
        ("FOO_TOKEN=`echo hunter2 x` cmd", omitted),
        ("FOO_TOKEN=\"a\\\" hunter2 x\" cmd", omitted),
        ("FOO_TOKEN=a\\ hunter2 cmd", omitted),
        ("https://bob:hunter2@host", omitted),
        ("(FOO_TOKEN=hunter2 cmd)", omitted),
    ];
    let plain = [
        "cargo test -p brain --locked",
        "git log --author=Bob --oneline",
        "git push -u origin main",
        "git diff HEAD~1 -- src/policy.rs",
        "mkdir -p out",
        "timeout 300 go run ./cmd/copyindex -from a -page 5000",
        "find . -path ./target -prune -o -print",
        "go test ./... -parallel 4",
        "terraform plan -parallelism=3",
        "gcc -pthread main.c",
        "curl -s http://localhost:8080/health",
        "npm test -- --max-tokens 5 --passWithNoTests",
        "grep -rn tokenizer src",
        "make > build.log",
        "grep -rn passport src",
        "ls secretary",
    ];
    for command in secrets.iter().map(|(c, _)| c).chain(&plain) {
        f.shell(1, command);
    }
    let bytes = fs::read_to_string(&f.trails()[0]).unwrap();
    assert!(!bytes.contains("hunter2"), "{bytes}");
    let story = f.timeline();
    let mut tools = story.iter().filter(|e| e["type"] == "tool");
    for (command, program) in secrets {
        let entry = tools.next().unwrap();
        assert_eq!(entry["command"], program, "{command}");
        assert_eq!(entry["omitted"], true, "{command}");
    }
    for command in plain {
        let entry = tools.next().unwrap();
        assert_eq!(entry["command"], command);
        assert!(entry.get("omitted").is_none(), "{command}");
    }
}

// policy: trail.heredoc
#[test]
fn a_command_stops_where_a_heredoc_begins() {
    let f = Fixture::new(false);
    f.submit(1, "Fix the timer");
    let cases = [
        ("cat > x <<EOF\nPRIVATE\nEOF", "cat > x <<EOF"),
        ("cat <<'EOF' > x\nPRIVATE\nEOF", "cat <<'EOF'"),
        ("cat <<-\"END\" | sh\nPRIVATE\nEND", "cat <<-\"END\""),
        ("cat << \\EOF\nPRIVATE\nEOF\nPRIVATE", "cat << \\EOF"),
        (
            "cd x\npython3 - <<'PY'\nPRIVATE\nPY",
            "cd x python3 - <<'PY'",
        ),
        // The text of the file is not a command, whatever it holds.
        (
            "cat > x <<EOF\nPRIVATE\nbrain resume y\nEOF",
            "cat > x <<EOF",
        ),
        ("cat > x <<EOF\nA_TOKEN=PRIVATE\nEOF", "cat > x <<EOF"),
        (
            "brain checkpoint x --next \"$(cat <<EOF\nPRIVATE\nEOF\n)\"",
            "brain checkpoint",
        ),
        (
            "apply_patch <<'EOF'\n*** Begin Patch\n+PRIVATE",
            "apply_patch <<'EOF'",
        ),
    ];
    for (command, _) in cases {
        f.shell(1, command);
    }
    let whole = "cat a\necho $((1 << 3))";
    f.shell(1, whole);
    assert!(
        !fs::read_to_string(&f.trails()[0])
            .unwrap()
            .contains("PRIVATE")
    );
    let story = f.timeline();
    let mut tools = story.iter().filter(|e| e["type"] == "tool");
    for (command, shown) in cases {
        let entry = tools.next().unwrap();
        assert_eq!(entry["command"], shown, "{command}");
        assert_eq!(entry["shortened"], true, "{command}");
        assert!(entry.get("omitted").is_none(), "{command}");
    }
    let last = tools.next().unwrap();
    assert_eq!(last["command"], whole.replace('\n', " "));
    assert!(last.get("shortened").is_none());
}

// policy: trail.review
#[test]
fn a_reader_sees_the_edits_and_the_command_that_never_ended() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Saved");
    let mut before = read(&f.store, &f.p, "retries", None)?;
    for i in 0..policy::MAX_FILES + 2 {
        f.edit(1, &[&format!("f{i}")]);
    }
    f.edit(1, &["f5"]);
    f.shell(1, "make");
    let mut after = read(&f.store, &f.p, "retries", None)?;
    let files = after["files_edited"].take();
    let files: Vec<_> = files
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap())
        .collect();
    assert_eq!(files, ["f5", "f9", "f8", "f7", "f6", "f4", "f3", "f2"]);
    assert_eq!(after["files_edited_more"], 2);
    for key in [
        "files_edited",
        "files_edited_more",
        "last_command",
        "history",
    ] {
        after.as_object_mut().unwrap().remove(key);
        before.as_object_mut().unwrap().remove(key);
    }
    assert_eq!(after, before, "the decision is the same");
    assert_eq!(after["next_step"], "Roll out");

    f.submit(2, "Check the rollout");
    assert!(
        read(&f.store, &f.p, "retries", None)?
            .get("last_command")
            .is_none()
    );
    f.tool("sender", "PreToolUse", 2, "k", "Bash", "make deploy");
    let seen = f.open("reader");
    assert_eq!(
        seen["last_command"],
        json!({"command":"make deploy","phase":"started"})
    );
    assert_eq!(seen["reason"], "newer_unanswered_request");
    assert!(seen["next_step"].is_null() && seen["history"].is_string());
    Ok(())
}

impl Fixture {
    /// Save as the sender, whose latest turn it covers.
    fn plan(&self, expect: i64, files: Option<&[&str]>) -> Result<Checkpoint> {
        let edit = Save {
            task: "retries".into(),
            expect,
            goal: (expect == 0).then(|| "Fix retries".into()),
            progress: "Edited".into(),
            next_step: Some("Deploy".into()),
            files: files.map(|all| all.iter().map(PathBuf::from).collect()),
            ..Save::default()
        };
        let turn = self.get("sender")["turn"].as_str().map(str::to_owned);
        checkpoint(&self.store, &self.p, edit, turn.as_deref())
    }
    fn look(&self, task: &str) -> Value {
        read(&self.store, &self.p, task, None).unwrap()
    }
    fn finish_task(&self, expect: i64) -> Result<Checkpoint> {
        let edit = Save {
            task: "retries".into(),
            expect,
            status: "done".into(),
            progress: "Fixed".into(),
            evidence: Some("test passed".into()),
            source: Some("codex:sender".into()),
            ..Save::default()
        };
        checkpoint(&self.store, &self.p, edit, None)
    }
    /// Everything on disk beside the journal that belongs to a trail.
    fn traces(&self) -> String {
        let files = self.trails().into_iter();
        files.map(|p| fs::read_to_string(p).unwrap()).collect()
    }
    /// Let a week pass for everything on record.
    fn age_all(&self) -> Result<()> {
        let old = now() - policy::NOTE_LIFETIME - 1;
        let db = self.store.init()?;
        db.execute("UPDATE session_links SET updated=?1", [old])?;
        db.execute(
            "UPDATE handoffs SET updated=?1,data=json_set(data,'$.updated',?1)",
            [old],
        )?;
        Ok(())
    }
}

// policy: trail.checkpoint-files, files.inherit
#[test]
fn edited_files_never_unlock_a_next_step() -> Result<()> {
    let f = Fixture::new(true);
    f.submit(1, "Refactor");
    let names: Vec<_> = (1..=10).map(|i| format!("f{i}")).collect();
    for name in &names {
        fs::write(f.p.top.join(name), "1")?;
        f.edit(1, &[name]);
    }
    let saved = f.plan(0, None)?;
    assert!(saved.files.is_empty());
    f.event("sender", "Stop", 1, "Saved");
    // With or without a change to them, nobody said what the step depends on.
    for changed in [&[][..], &["f1", "f2"], &["f9"]] {
        for name in changed {
            fs::write(f.p.top.join(name), "2")?;
        }
        for seen in [
            f.look("retries"),
            f.open(&format!("reader{changed:?}").replace(['[', ']', '"', ',', ' '], "")),
        ] {
            assert_eq!(seen["kind"], "review");
            assert_eq!(seen["reason"], "no_files_tracked");
            assert!(seen["next_step"].is_null());
        }
    }
    let edited = f.look("retries")["files_from_trail"].take();
    let latest = ["f10", "f9", "f8", "f7", "f6", "f5", "f4", "f3"];
    assert_eq!(edited, json!({"files":latest,"changed":["f9"],"more":2}));

    // A named file decides alone, whatever became of the others.
    f.submit(2, "Go on");
    f.plan(1, Some(&["input"]))?;
    f.edit(2, &["f1"]);
    fs::write(f.p.top.join("f1"), "3")?;
    let seen = f.look("retries");
    assert_eq!(
        (&seen["kind"], &seen["next_step"]),
        (&json!("checkpoint"), &json!("Deploy"))
    );
    assert!(seen.get("files_from_trail").is_none());
    let saved = f.plan(2, None)?;
    assert_eq!(saved.files, ["input"], "only named files are inherited");
    fs::write(f.p.top.join("f1"), "4")?;
    let seen = f.look("retries");
    assert_eq!(
        (&seen["kind"], &seen["next_step"]),
        (&json!("checkpoint"), &json!("Deploy"))
    );
    assert_eq!(seen["files_from_trail"]["changed"], json!(["f1"]));
    fs::write(f.p.top.join("input"), "2")?;
    assert_eq!(f.look("retries")["reason"], "files_changed");
    Ok(())
}

// policy: trail.files-source, trail.checkpoint-files
#[test]
fn a_reader_sees_which_edited_files_nobody_named() -> Result<()> {
    let f = Fixture::new(true);
    f.submit(1, "Fix the timer");
    fs::create_dir(f.p.top.join("sub"))?;
    fs::create_dir_all(f.p.top.join("nested/.git"))?;
    std::os::unix::fs::symlink("input", f.p.top.join("link"))?;
    // A shell command may change files, but the trail cannot name them.
    f.shell(1, "sed -i s/1/2/ input");
    assert!(f.plan(0, None)?.files_from_trail.is_none());

    // Work in another worktree is not in this checkout.
    let linked = f._dir.path().join("linked");
    git(
        &f.p.top,
        &["worktree", "add", "-q", linked.to_str().unwrap()],
    );
    let patch = "*** Begin Patch\n*** Add File: elsewhere\n*** End Patch";
    let call = json!({"hook_event_name":"PostToolUse","cwd":linked,"session_id":"sender",
        "turn_id":"t1","tool_use_id":"w","tool_name":"apply_patch","tool_input":{"command":patch}});
    record(&f.store, "codex", call.to_string().as_bytes());
    assert_eq!(f.look("retries")["files_edited"], json!(["elsewhere"]));
    assert!(f.plan(1, None)?.files_from_trail.is_none());

    f.edit(
        1,
        &["sub/new", "input", "link", "nested/file", "../outside"],
    );
    let seen = |rev| {
        let all = read(&f.store, &f.p, "retries", rev).unwrap();
        all["files_from_trail"].clone()
    };
    f.plan(2, None)?;
    // The link and the nested checkout cannot be tracked.
    let all = |changed: &[&str]| json!({"files":["input","sub/new"],"changed":changed,"more":2});
    assert_eq!(seen(None), all(&[]));
    fs::write(f.p.top.join("sub/new"), "1")?;
    assert_eq!(seen(None), all(&["sub/new"]));
    assert_eq!(seen(Some(3)), all(&["sub/new"]));
    assert!(seen(Some(2)).is_null());
    assert_eq!(f.open("reader")["files_from_trail"], all(&["sub/new"]));

    // It describes the checkpoint, which outlives later requests and the text of
    // the note, but not the next save.
    f.submit(2, "Go on");
    assert_eq!(seen(None), all(&["sub/new"]));
    f.age_all()?;
    assert_eq!(seen(None), all(&["sub/new"]));
    f.submit(3, "Something else");
    assert_eq!(seen(None), all(&["sub/new"]));
    f.plan(3, Some(&["input"]))?;
    assert!(seen(None).is_null());
    // Another task has nothing to do with these edits.
    let docs = Save {
        task: "docs".into(),
        goal: Some("Docs".into()),
        progress: "Begun".into(),
        next_step: Some("Write".into()),
        source: Some("codex:sender".into()),
        ..Save::default()
    };
    assert!(
        checkpoint(&f.store, &f.p, docs, None)?
            .files_from_trail
            .is_none()
    );
    Ok(())
}

// policy: trail.edited
#[test]
fn an_edit_outlives_any_number_of_commands() -> Result<()> {
    let f = Fixture::new(true);
    f.submit(1, "Fix the timer");
    f.edit(1, &["first.rs"]);
    let busy = |n: usize| {
        for i in 0..n {
            f.shell(1, &format!("call {i} {}", "x".repeat(200)));
        }
    };
    busy(400);
    let task = f.only_task();
    assert!(
        !f.did(&task).iter().any(|e| e.contains("first.rs")),
        "the entry is gone"
    );
    assert_eq!(f.look(&task)["files_edited"], json!(["first.rs"]));
    assert!(f.look(&task).get("files_edited_more").is_none());
    let mine = f.get("sender");
    assert_eq!(mine["files_edited"], json!(["first.rs"]));
    assert!(mine["dropped_tools"].as_u64() > Some(200));
    assert!(f.plan(0, None)?.files_from_trail.is_some());

    // More files than are kept. The newest stay and the rest are counted.
    let total = policy::EDITED_FILES + 20;
    for i in 0..total {
        f.edit(1, &[&format!("f{i}")]);
    }
    busy(400);
    let seen = f.look("retries");
    let newest: Vec<_> = (0..policy::MAX_FILES)
        .map(|i| format!("f{}", total - 1 - i))
        .collect();
    assert_eq!(seen["files_edited"], json!(newest));
    assert_eq!(seen["files_edited_more"], total + 1 - policy::MAX_FILES);
    let size: u64 = f.trails().iter().map(|p| p.metadata().unwrap().len()).sum();
    assert!(size <= (policy::TRAIL_LIMIT + 2 * policy::TRAIL_LINE_LIMIT) as u64);

    // Names as long as they get fill the head long before that many.
    let part = "é".repeat(policy::FILE_NAME_LIMIT / 2 - 2);
    for i in 0..policy::EDITED_FILES {
        f.edit(1, &[&format!("{part}/{i:02}{}", &part[4..])]);
    }
    busy(400);
    let longest = f.trails().iter().map(|p| p.metadata().unwrap().len()).max();
    assert!(longest.unwrap() <= (policy::TRAIL_LIMIT / 2 + policy::TRAIL_LINE_LIMIT) as u64);
    for path in f.trails() {
        let text = fs::read_to_string(path)?;
        let head = text.lines().map(str::len).max().unwrap();
        let allowed = policy::TRAIL_LINE_LIMIT..=policy::TRAIL_HEAD_LIMIT;
        assert!(allowed.contains(&head), "{head}");
    }
    let seen = f.look("retries");
    let more = seen["files_edited_more"].as_u64().unwrap() as usize;
    assert_eq!(more + policy::MAX_FILES, total + 1 + policy::EDITED_FILES);
    // One patch can hold more files than one entry.
    let many: Vec<_> = (0..12).map(|i| format!("p{i}")).collect();
    f.edit(1, &many.iter().map(String::as_str).collect::<Vec<_>>());
    let now = f.look("retries")["files_edited_more"].as_u64().unwrap() as usize;
    assert_eq!(now, more + 12);
    Ok(())
}

// policy: trail.lifetime
#[test]
fn completing_a_task_reaches_every_session_that_was_on_it() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Saved");
    // One only looks, one works and moves on, one is left behind by a correction.
    f.open("looker");
    f.tool("looker", "PreToolUse", 1, "a", "Bash", "LOOKED");
    f.open("mover");
    f.tool("mover", "PreToolUse", 1, "b", "Bash", "MOVED");
    f.event("mover", "UserPromptSubmit", 2, "Go on");
    f.event("mover", "Stop", 2, "Done");
    f.submit(2, "Do not ship");
    f.shell(2, "LEFT");
    // Sessions start other work, and the log forgets the turns they had here.
    for id in ["looker", "mover"] {
        let docs = Save {
            task: format!("docs-{id}"),
            goal: Some("Docs".into()),
            progress: "Begun".into(),
            next_step: Some("Write".into()),
            source: Some(format!("codex:{id}")),
            ..Save::default()
        };
        checkpoint(&f.store, &f.p, docs, None)?;
        f.tool(id, "PreToolUse", 2, "c", "Bash", &format!("other-{id}"));
    }
    let db = f.store.init()?;
    db.execute(
        "UPDATE handoffs SET data=json_set(data,'$.log',json('[]'),'$.source','codex:x','$.requested_by',NULL) WHERE handle='retries'",
        [],
    )?;
    let all = f.did("retries").join(" ");
    assert!(all.contains("LOOKED") && all.contains("MOVED"), "{all}");
    let sender = f.look("retries")["revision"].as_i64().unwrap();
    db.execute(
        "UPDATE handoffs SET data=json_set(data,'$.covered_revision',?1,'$.conflict',json('false')) WHERE handle='retries'",
        [sender],
    )?;
    f.finish_task(sender)?;
    let left = f.traces();
    for gone in ["LOOKED", "MOVED", "Bash\",\"at\":0"] {
        assert!(!left.contains(gone), "{gone}: {left}");
    }
    assert!(left.contains("other-looker") && left.contains("other-mover"));
    Ok(())
}

// policy: trail.lifetime
#[test]
fn a_finished_or_renewed_task_starts_without_old_calls() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.shell(1, "PRIVATE");
    f.open("reader");
    f.tool("reader", "PreToolUse", 1, "a", "Bash", "PRIVATE");
    f.event("sender", "Stop", 1, "Saved");
    f.finish_task(1)?;
    assert!(!f.traces().contains("PRIVATE"));

    // A prompt on an expired task renews its note but not what it did before.
    let f = Fixture::new(true);
    f.first();
    f.shell(1, "PRIVATE");
    f.age_all()?;
    f.submit(2, "Go on");
    f.shell(2, "newer");
    assert_eq!(f.did("retries"), ["newer ended"]);
    assert!(!f.traces().contains("PRIVATE"));
    Ok(())
}

// policy: trail.lifetime, trail.limit
#[test]
fn a_rotation_leaves_two_files_and_forgetting_leaves_none() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    let long = format!("PRIVATE {}", "x".repeat(200));
    let rotate = || (0..200).for_each(|_| f.shell(1, &long));
    rotate();
    let mut files = f.trails();
    files.sort();
    let [path, old] = &files[..] else {
        panic!("{files:?}")
    };
    assert!(old.to_str().unwrap().ends_with(".old"));
    // A hook was killed after it linked the older half, and one before that.
    fs::remove_file(old)?;
    fs::hard_link(path, old)?;
    fs::hard_link(path, store::suffix(path, ".12345"))?;
    rotate();
    assert_eq!(f.trails().len(), 3, "a rotation removes the link it made");
    f.event("sender", "Stop", 1, "Saved");
    // The session is on another task by now, whose calls stay.
    let clear = json!({"hook_event_name":"SessionStart","cwd":f.p.cwd,"session_id":"sender",
        "source":"clear"});
    hook(&f.store, "codex", clear.to_string().as_bytes());
    f.submit(2, "Something else");
    f.shell(2, "theirs");
    f.finish_task(1)?;
    assert!(!f.traces().contains("PRIVATE"), "{:?}", f.trails());
    assert!(f.traces().contains("theirs"));

    // Opting out does the same, and two at once do not trip over each other.
    f.submit(3, "Again");
    let rotate = || (0..200).for_each(|_| f.shell(3, &long));
    rotate();
    thread::scope(|s| {
        let all: Vec<_> = (0..4)
            .map(|_| s.spawn(|| Erase::All.files(&f.store, f.p.key())))
            .collect();
        all.into_iter().for_each(|t| t.join().unwrap().unwrap());
    });
    assert!(f.trails().is_empty());
    Ok(())
}

// policy: transcript.lifetime
#[test]
fn a_pointer_never_outlives_its_task_in_a_session() -> Result<()> {
    let f = Fixture::new(true);
    f.store.allow_transcripts(&f.p, true)?;
    let send = |id: &str, name: &str, turn, text: &str| {
        let path = json!(format!("/tmp/{id}.jsonl"));
        f.event_with(id, name, turn, text, path);
    };
    let save = |id: &str, status: &str, expect| {
        let edit = Save {
            task: "retries".into(),
            expect,
            status: status.into(),
            goal: (expect == 0).then(|| "Fix retries".into()),
            progress: "Checked".into(),
            next_step: (status != "done").then(|| "Roll out".into()),
            evidence: Some("passed".into()),
            ..Save::default()
        };
        let turn = f.get_as(&format!("claude:{id}"))["turn"]
            .as_str()
            .map(str::to_owned);
        checkpoint(&f.store, &f.p, edit, turn.as_deref())
    };
    send("a", "UserPromptSubmit", 1, "Fix it");
    save("a", "active", 0)?;
    assert!(f.stored().contains("a.jsonl"));
    save("a", "done", 1)?;
    assert!(!f.stored().contains(".jsonl"), "{}", f.stored());
    // The turn that closed the task still ends, with nothing to put a path on.
    send("a", "Stop", 1, "Closed");
    send("a", "SessionStart", 0, "");
    assert!(!f.stored().contains(".jsonl"), "{}", f.stored());
    send("a", "UserPromptSubmit", 2, "Next");
    assert!(f.stored().contains("a.jsonl"));

    // An expired note leaves none behind in a session seen since.
    f.age_all()?;
    f.store
        .init()?
        .execute("UPDATE session_links SET updated=?1", [now()])?;
    f.event("other", "UserPromptSubmit", 1, "Something else");
    assert!(!f.stored().contains(".jsonl"), "{}", f.stored());
    Ok(())
}

// policy: transcript.opt-out
#[test]
fn turning_pointers_off_beats_a_hook_that_already_asked() -> Result<()> {
    let f = Fixture::new(false);
    f.store.allow_transcripts(&f.p, true)?;
    // The hook has looked at the file and waits for the journal.
    let mut db = f.store.init()?;
    let lock = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    thread::scope(|s| -> Result<()> {
        let path = json!("/tmp/late.jsonl");
        let hook = s.spawn(|| f.event_with("s", "UserPromptSubmit", 1, "Fix it", path));
        thread::sleep(std::time::Duration::from_millis(150));
        let marker = fs::read_dir(f._dir.path())?
            .flatten()
            .find(|e| e.file_name().to_string_lossy().contains(".transcripts-"))
            .unwrap();
        fs::remove_file(marker.path())?;
        lock.commit()?;
        hook.join().unwrap();
        Ok(())
    })?;
    assert!(!f.store.gap(&f.p), "the hook got its turn");
    f.only_task();
    assert!(!f.stored().contains("late.jsonl"), "{}", f.stored());
    Ok(())
}

// policy: trail.turn
#[test]
fn a_late_end_comes_before_the_request_that_followed() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "Fix the timer");
    f.event("sender", "Interrupt", 1, "");
    f.submit(2, "Also the docs");
    // Its start was never seen, so only the turn says where it belongs.
    f.tool("sender", "PostToolUse", 1, "late", "Bash", "late");
    f.edit(1, &["late.rs"]);
    f.tool("sender", "PostToolUse", 2, "mine", "Bash", "mine");
    let all = f.timeline();
    let at = |find: &str| {
        all.iter()
            .position(|e| e.to_string().contains(find))
            .unwrap()
    };
    assert!(at("Fix the timer") < at("late\""), "{all:#?}");
    assert!(at("late\"") < at("Also the docs") && at("late.rs") < at("Also the docs"));
    assert!(at("Also the docs") < at("mine"));
    Ok(())
}

// policy: trail.review
#[test]
fn an_answered_turn_has_no_last_command_and_a_failed_edit_no_file() -> Result<()> {
    let f = Fixture::new(false);
    let edit = |event: &str, id: &str, name: &str| {
        let call = json!({"hook_event_name":event,"cwd":f.p.cwd,"session_id":"s","prompt_id":"t1",
            "tool_use_id":id,"tool_name":"Edit","tool_input":{"file_path":f.p.cwd.join(name)}});
        record(&f.store, "claude", call.to_string().as_bytes());
    };
    let shell = json!({"hook_event_name":"PreToolUse","cwd":f.p.cwd,"session_id":"s",
        "prompt_id":"t1","tool_use_id":"c","tool_name":"Bash","tool_input":{"command":"make"}});
    f.event_with("s", "UserPromptSubmit", 1, "Fix it", Value::Null);
    record(&f.store, "claude", shell.to_string().as_bytes());
    edit("PostToolUse", "a", "good.rs");
    edit("PostToolUseFailure", "b", "bad.rs");
    let task = f.only_task();
    let seen = f.look(&task);
    assert_eq!(seen["files_edited"], json!(["good.rs"]));
    assert_eq!(seen["last_command"]["command"], "make");
    thread::sleep(std::time::Duration::from_millis(3));
    f.event_with("s", "Stop", 1, "Fixed", Value::Null);
    let seen = f.look(&task);
    assert_eq!(seen["status"], "answered");
    assert!(seen.get("last_command").is_none(), "{seen}");
    assert_eq!(seen["files_edited"], json!(["good.rs"]));
    Ok(())
}

// policy: trail.review
#[test]
fn a_record_says_who_acted_last() -> Result<()> {
    let f = Fixture::new(true);
    f.event_with("author", "UserPromptSubmit", 1, "Fix it", Value::Null);
    f.event_with("author", "Stop", 1, "Fixed", Value::Null);
    thread::sleep(std::time::Duration::from_millis(3));
    f.open("second");
    f.tool("second", "PreToolUse", 1, "a", "Bash", "make deploy");
    // It was killed before it could report.
    let seen = f.open("third");
    assert_eq!(seen["last_command"]["command"], "make deploy");
    assert_eq!(
        (&seen["source"], &seen["latest_source"]),
        (&json!("claude"), &json!("codex"))
    );
    let full = f.look(&f.only_task());
    assert_eq!(
        (&full["source"], &full["latest_source"]),
        (&json!("claude:author"), &json!("codex:second"))
    );
    // Without a trail there is nothing to attribute.
    let f = Fixture::new(true);
    f.first();
    assert!(f.open("reader").get("latest_source").is_none());
    Ok(())
}

// policy: timeline.shortened
#[test]
fn a_shortened_first_request_says_so_wherever_it_is_shown() -> Result<()> {
    let f = Fixture::new(true);
    f.submit(1, &"x".repeat(policy::REQUEST_LIMIT + 10));
    f.event("sender", "Stop", 1, "Done");
    f.submit(2, "Now the tests");
    f.event("sender", "Stop", 2, "Done");
    let task = f.only_task();
    for seen in [
        f.look(&task),
        f.get("sender"),
        f.open("reader"),
        timeline(&f.store, &f.p, &task)?,
    ] {
        assert_eq!(
            seen["first_request"].as_str().unwrap().len(),
            policy::REQUEST_LIMIT
        );
        assert_eq!(seen["first_request_shortened"], true);
        assert!(seen.get("excerpts_only").is_none());
    }
    let f = Fixture::new(true);
    f.submit(1, "Fix it");
    f.submit(2, "Now the tests");
    assert!(f.get("sender").get("first_request_shortened").is_none());
    Ok(())
}

// policy: lookup.history
#[test]
fn a_manual_read_names_the_command_for_the_history() {
    let f = Fixture::new(true);
    f.submit(1, "Fix it");
    let task = f.only_task();
    assert!(
        f.look(&task).get("history").is_none(),
        "it shows everything"
    );
    f.submit(2, "Now the tests");
    let command = f.look(&task)["history"].as_str().unwrap().to_owned();
    assert!(
        command.ends_with(&format!("resume {task} --timeline --json")),
        "{command}"
    );
    assert_eq!(f.open("reader")["history"], json!(command));
}

// policy: trail.own-commands, trail.session-files, transcript.explicit-read
#[test]
fn no_spelling_of_a_checkpoint_or_a_session_file_is_kept() -> Result<()> {
    let f = Fixture::new(true);
    f.submit(1, "Fix the timer");
    let own = [
        "\"$HOME/.local/bin/brain\" checkpoint x --next 'SECRETSTEP'",
        "brain \\\n  checkpoint x --next SECRETSTEP",
        "\"brain\" --db '/my db' checkpoint x --next SECRETSTEP",
    ];
    let reduced = [
        ("$B checkpoint x --next SECRETSTEP", policy::OMITTED),
        ("cargo run -- checkpoint x --progress SECRETSTEP", "cargo"),
        ("nix run . -- checkpoint x --next=SECRETSTEP", "nix"),
        (
            "B=brain; $B checkpoint \\\n x --next SECRETSTEP && brain resume",
            "B",
        ),
        (
            "tail -5 /home/me/.claude/projects/SECRETSTEP/a.jsonl",
            "tail",
        ),
        ("jq . ~/.codex/sessions/2026/SECRETSTEP", "jq"),
        ("ls $CODEX_HOME/sessions/SECRETSTEP", "ls"),
        ("wc .pi/agent/sessions/SECRETSTEP", "wc"),
        ("cd /x && rg SECRETSTEP own-session.jsonl", "cd"),
    ];
    let send = |command: &str| {
        let call = json!({"hook_event_name":"PreToolUse","cwd":f.p.cwd,"session_id":"sender",
            "turn_id":"t1","tool_use_id":command,"tool_name":"Bash",
            "transcript_path":"/moved/own-session.jsonl","tool_input":{"command":command}});
        record(&f.store, "codex", call.to_string().as_bytes());
    };
    own.iter().for_each(|c| send(c));
    assert!(f.did(&f.only_task()).is_empty(), "{}", f.traces());
    reduced.iter().for_each(|(c, _)| send(c));
    assert!(!f.traces().contains("SECRETSTEP"), "{}", f.traces());
    let story = f.timeline();
    let tools: Vec<_> = story.iter().filter(|e| e["type"] == "tool").collect();
    assert_eq!(tools.len(), reduced.len());
    for (entry, (command, program)) in tools.iter().zip(reduced) {
        if program != "B" {
            assert_eq!(entry["command"], program, "{command}");
        }
        assert_eq!(entry["omitted"], true, "{command}");
    }
    // A path with a space is cut after the verb, like a command among others.
    send("'/my dir/brain' checkpoint x --progress SECRETSTEP");
    let all = f.did(&f.only_task()).join("\n") + &f.open("reader").to_string();
    assert!(!all.contains("SECRETSTEP"), "{all}");
    Ok(())
}

impl Fixture {
    /// What a session sees that asks to continue while several tasks are open.
    fn menu(&self, id: &str) -> Value {
        let menu = self.open(id);
        assert_eq!(menu["kind"], "choose", "{menu}");
        menu
    }
    /// Run the command of one menu entry, as this session.
    fn pick(&self, id: &str, menu: &Value, task: &str) -> Option<Value> {
        let options = menu["options"].as_array().unwrap();
        let entry = options.iter().find(|o| o["task"] == task).unwrap();
        let command = entry["open"].as_str().unwrap();
        let reference = command.split(' ').find(|w| w.starts_with("h.")).unwrap();
        open(
            &self.store,
            &self.p,
            reference,
            Some(&format!("codex:{id}")),
        )
        .unwrap()
    }
    fn tasks(&self) -> Vec<String> {
        let rows = list(&self.store, &self.p).unwrap();
        let names = rows.iter().map(|r| r["task"].as_str().unwrap().to_owned());
        names.collect()
    }
    /// A checkpointed task and an unrelated question, both by earlier sessions.
    fn two(&self) -> String {
        self.first();
        self.event("sender", "Stop", 1, "Saved");
        self.event(
            "other",
            "UserPromptSubmit",
            1,
            "quick q: what is a tombstone?",
        );
        self.event("other", "Stop", 1, "A marker.");
        self.get("other")["task"].as_str().unwrap().into()
    }
}

// policy: select.menu-facts
#[test]
fn a_menu_tells_tasks_apart_whatever_their_first_words_were() -> Result<()> {
    let f = Fixture::new(true);
    let question = f.two();
    f.event("other", "UserPromptSubmit", 2, "Now fix the retry timer");
    let menu = f.menu("reader");
    let options = menu["options"].as_array().unwrap();
    let named = options.iter().find(|o| o["task"] == "retries").unwrap();
    assert_eq!(named["goal"], "Fix retries");
    assert_eq!(named["first_request"], "Run the retry test");
    assert!(named.get("latest_request").is_none(), "it is the first one");
    assert_eq!(named["last_turn"], "answered");
    let other = options.iter().find(|o| o["task"] == *question).unwrap();
    assert_eq!(other["goal"], "quick q: what is a tombstone?");
    assert_eq!(other["latest_request"], "Now fix the retry timer");
    assert_eq!(other["last_turn"], "pending", "it was killed");
    for option in options {
        assert_eq!(option["client"], "codex");
        assert_eq!(option["age"], "just now");
    }
    assert!(menu.get("more").is_none() && menu.get("list").is_none());

    // The list says the same, and the same again a little later.
    let rows = list(&f.store, &f.p)?;
    for (row, option) in rows.iter().zip(options) {
        for key in [
            "goal",
            "first_request",
            "latest_request",
            "last_turn",
            "client",
        ] {
            assert_eq!(row.get(key), option.get(key), "{key}");
        }
        assert!(row["updated_at"].is_i64() && row.get("age").is_none());
    }
    thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(list(&f.store, &f.p)?, rows);
    Ok(())
}

// policy: select.menu-size, lookup.size
#[test]
fn a_crowded_menu_shortens_every_label_and_counts_the_rest() -> Result<()> {
    let mut f = Fixture::new(false);
    // A long journal path crowds the menu. Its whole length is fixed, so the
    // lookup still fits a hook's output wherever the temporary directory is.
    // The store names its journal by the real path, which macOS prefixes.
    let root = fs::canonicalize(f._dir.path())?;
    let base = root.to_str().unwrap().len();
    let deep = root.join("d".repeat(224usize.saturating_sub(base).max(1)));
    fs::create_dir_all(&deep)?;
    let db = deep.join("journal");
    f.store = Store::resolve(Some(db.to_str().unwrap()))?;
    f.store.enroll(&f.p, true)?;
    let wide = |word: &str| format!("{word} {}", "\u{1f34f}".repeat(180));
    for i in 0..policy::MENU_SIZE + 3 {
        let id = format!("s{i}");
        f.event(&id, "UserPromptSubmit", 1, &wide("first"));
        let edit = Save {
            task: format!("{i}{}", "t".repeat(60)),
            goal: Some(wide("goal")),
            progress: "Begun".into(),
            next_step: Some("Finish".into()),
            status: "active".into(),
            source: Some(format!("codex:{id}")),
            ..Save::default()
        };
        checkpoint(&f.store, &f.p, edit, None)?;
        f.event(&id, "UserPromptSubmit", 2, &wide("then"));
    }
    let menu = f.menu("reader");
    assert!(menu.to_string().len() < policy::LOOKUP_LIMIT);
    let options = menu["options"].as_array().unwrap();
    assert_eq!(options.len(), policy::MENU_SIZE);
    let length = |v: &Value| v.as_str().unwrap().chars().count();
    let width = length(&options[0]["goal"]);
    assert!((80..policy::MENU_LABEL).contains(&width), "{width}");
    for option in options {
        for key in ["goal", "first_request", "latest_request"] {
            assert_eq!(length(&option[key]), width, "{key}");
        }
    }
    assert_eq!(menu["count"], policy::MENU_SIZE + 3);
    assert_eq!(menu["more"], 3);
    let list = shell_words::split(menu["list"].as_str().unwrap())?;
    assert_eq!(
        list,
        ["brain", "--db", db.to_str().unwrap(), "resume", "--json"]
    );
    Ok(())
}

// policy: pick.binds, pick.joins, trail.lifetime
#[test]
fn the_answer_to_a_menu_and_its_work_land_on_the_chosen_task() -> Result<()> {
    let f = Fixture::new(true);
    f.store.allow_transcripts(&f.p, true)?;
    let question = f.two();
    let menu = f.menu("reader");
    f.event("reader", "Stop", 1, "Which one?");
    let path = json!("/tmp/reader.jsonl");
    let send = |name: &str, turn: u8, text: &str| {
        let e = json!({"hook_event_name":name,"cwd":f.p.cwd,"session_id":"reader",
            "turn_id":format!("t{turn}"),"prompt":text,"last_assistant_message":text,
            "transcript_path":path});
        hook(&f.store, "codex", e.to_string().as_bytes());
    };
    send("UserPromptSubmit", 2, "What was the first about?");
    f.tool("reader", "PostToolUse", 2, "a", "Bash", "git log");
    send("Stop", 2, "The retry test");
    send(
        "UserPromptSubmit",
        3,
        "That one, and leave the scheduler alone",
    );
    f.tool("reader", "PostToolUse", 3, "b", "Bash", "ls src");
    assert_eq!(f.tasks().len(), 3, "the answer is a note of its own");
    let stale = f.get("reader")["turn"].as_str().unwrap().to_owned();

    let seen = f.pick("reader", &menu, "retries").unwrap();
    assert_eq!(seen["task"], "retries");
    assert_eq!(seen["latest_request"], "Run the retry test");
    assert_eq!(f.tasks(), ["retries".to_owned(), question.clone()]);
    f.tool("reader", "PostToolUse", 3, "c", "Bash", "make");
    send("Stop", 3, "Fixed it");
    let now = f.look("retries");
    assert_eq!(now["turns"], 3);
    assert_eq!(now["first_request"], "Run the retry test");
    assert_eq!(
        now["latest_request"],
        "That one, and leave the scheduler alone"
    );
    assert_eq!(now["reported_reply"], "Fixed it");
    assert_eq!(
        now["reason"], "newer_request",
        "the step is older than the answer"
    );
    assert!(now["next_step"].is_null());
    assert_eq!(
        f.did("retries"),
        ["git log ended", "ls src ended", "make ended"]
    );
    assert_eq!(f.pointers("retries")[0]["path"], path);

    // Each entry is an offer of its own, but only one of them can be taken.
    assert!(f.pick("reader", &menu, "retries").is_none());
    assert!(f.pick("reader", &menu, &question).is_none());
    assert!(f.save(1, Some(&stale)).is_err());
    let token = f.get("reader")["turn"].as_str().unwrap().to_owned();
    let edit = Save {
        task: "retries".into(),
        expect: 1,
        status: "done".into(),
        progress: "Fixed".into(),
        evidence: Some("test passed".into()),
        ..Save::default()
    };
    checkpoint(&f.store, &f.p, edit, Some(&token))?;
    let left = f.traces();
    assert!(
        !left.contains("git log") && !left.contains("make"),
        "{left}"
    );
    assert!(!f.stored().contains("reader.jsonl"));
    Ok(())
}

// policy: pick.untouched
#[test]
fn a_menu_without_a_choice_changes_nothing() -> Result<()> {
    let f = Fixture::new(true);
    f.two();
    let before: Vec<_> = f.tasks().iter().map(|t| f.look(t)).collect();
    let menu = f.menu("reader");
    let options = menu["options"].as_array().unwrap();
    assert_eq!(options.len(), 2);
    let after: Vec<_> = f.tasks().iter().map(|t| f.look(t)).collect();
    assert_eq!(before, after);
    f.event("reader", "UserPromptSubmit", 2, "Neither. Write the docs");
    f.event("reader", "Stop", 2, "Written");
    assert_eq!(f.tasks().len(), 3);
    assert_eq!(f.get("reader")["latest_request"], "Neither. Write the docs");
    for old in &before {
        assert_eq!(f.look(old["task"].as_str().unwrap()), *old);
    }
    Ok(())
}

// policy: pick.same-checks, open.rechecks, open.same-session, lookup.null
#[test]
fn a_choice_passes_the_same_checks_as_a_direct_offer() -> Result<()> {
    let same = |f: &Fixture| {
        let menu = f.menu("reader");
        f.event("reader", "UserPromptSubmit", 2, "The retry one");
        f.event("direct", "SessionStart", 0, "");
        let hint = f.event("direct", "UserPromptSubmit", 1, "Resume task retries");
        let hint = hint.unwrap();
        let reference = hint.split("--open ").nth(1).unwrap()[..34].to_owned();
        let direct = open(&f.store, &f.p, &reference, Some("codex:direct"));
        let mut direct = direct.unwrap().unwrap();
        let mut picked = f.pick("reader", &menu, "retries").unwrap();
        for out in [&mut direct, &mut picked] {
            assert!(out["turn"].take().is_string());
        }
        assert_eq!(picked, direct);
        picked
    };
    let f = Fixture::new(true);
    f.two();
    assert_eq!(same(&f)["next_step"], "Roll out");

    let f = Fixture::new(true);
    f.two();
    f.submit(2, "Stop. Do not touch the clock");
    let seen = same(&f);
    assert_eq!(seen["reason"], "newer_unanswered_request");
    assert!(seen["next_step"].is_null());

    // Work on the task after the menu was shown makes its entry stale. The
    // other entries are still what the user saw.
    let f = Fixture::new(true);
    let question = f.two();
    let menu = f.menu("reader");
    assert!(
        f.pick("other", &menu, "retries").is_none(),
        "another session"
    );
    f.event("reader", "UserPromptSubmit", 2, "The retry one");
    f.submit(2, "Stop. Do not touch the clock");
    assert!(f.pick("reader", &menu, "retries").is_none());
    assert_eq!(f.tasks().len(), 3);
    assert!(f.pick("reader", &menu, &question).is_some());
    Ok(())
}

// policy: pick.lifetime
#[test]
fn a_menu_waits_for_the_answer_but_not_for_long_after_it() -> Result<()> {
    let f = Fixture::new(true);
    f.two();
    let menu = f.menu("reader");
    let wait = |ms: i64| {
        let db = f.store.init().unwrap();
        db.execute(
            "UPDATE session_links SET data=json_set(data,'$.menu.asked',?1) WHERE source='codex:reader'",
            [now() - ms],
        )
        .unwrap();
    };
    wait(policy::OFFER_LIFETIME);
    assert!(f.pick("reader", &menu, "retries").is_none());
    let late = "Sorry, I was away. The retry one";
    f.event("reader", "UserPromptSubmit", 2, late);
    let question = f.tasks().pop().unwrap();
    wait(policy::OFFER_LIFETIME);
    assert!(f.pick("reader", &menu, &question).is_none());
    f.event("reader", "UserPromptSubmit", 3, late);
    assert!(f.pick("reader", &menu, "retries").is_some());

    // A checkpoint or a new lookup says what the session works on instead.
    for end in ["save", "lookup"] {
        let f = Fixture::new(true);
        let question = f.two();
        let menu = f.menu("reader");
        if end == "save" {
            let edit = Save {
                task: "docs".into(),
                goal: Some("Write the docs".into()),
                progress: "Begun".into(),
                next_step: Some("Finish".into()),
                status: "active".into(),
                source: Some("codex:reader".into()),
                ..Save::default()
            };
            checkpoint(&f.store, &f.p, edit, None)?;
        } else {
            let text = "Resume task retries";
            assert!(f.event("reader", "UserPromptSubmit", 2, text).is_some());
            // This prompt drops the new offer. The menu must not come back.
            f.event("reader", "UserPromptSubmit", 3, "Look at the logs first");
        }
        assert!(f.pick("reader", &menu, &question).is_none(), "{end}");
    }
    Ok(())
}

// policy: pick.own-turns
#[test]
fn a_choice_moves_only_what_this_session_did_since_the_menu() -> Result<()> {
    // Another session took the answer up as a task of its own.
    let f = Fixture::new(true);
    f.two();
    let menu = f.menu("reader");
    f.event("reader", "UserPromptSubmit", 2, "Something about retries");
    let answer = f.get("reader")["task"].as_str().unwrap().to_owned();
    let ask = format!("Resume task {answer}");
    let hint = f.event("third", "UserPromptSubmit", 1, &ask).unwrap();
    let reference = hint.split("--open ").nth(1).unwrap()[..34].to_owned();
    assert!(open(&f.store, &f.p, &reference, Some("codex:third"))?.is_some());
    let before = f.look(&answer);
    assert!(f.pick("reader", &menu, "retries").is_some());
    assert_eq!(f.look(&answer), before);
    assert_eq!(f.look("retries")["turns"], 1);

    // The user can answer within the turn, when there is no note to move.
    let f = Fixture::new(true);
    let question = f.two();
    let menu = f.menu("reader");
    assert!(f.pick("reader", &menu, &question).is_some());
    f.event("reader", "Stop", 1, "It is a marker, as I said");
    assert_eq!(f.tasks().len(), 2);
    assert_eq!(f.look(&question)["turns"], 2);

    // Turns from before the menu are not an answer to it.
    let f = Fixture::new(true);
    f.two();
    let menu = f.menu("reader");
    f.event("reader", "UserPromptSubmit", 2, "The retry one");
    let db = f.store.init()?;
    db.execute(
        "UPDATE session_links SET data=json_set(data,'$.menu.shown',?1) WHERE source='codex:reader'",
        [now() + 60_000],
    )?;
    assert!(f.pick("reader", &menu, "retries").is_some());
    assert_eq!(f.tasks().len(), 3);
    Ok(())
}

// policy: pick.joins, note.previous
#[test]
fn an_answer_keeps_the_open_request_it_follows() -> Result<()> {
    let f = Fixture::new(true);
    f.two();
    f.submit(2, "Stop. Do not touch the clock");
    let menu = f.menu("reader");
    f.event("reader", "UserPromptSubmit", 2, "The retry one");
    f.pick("reader", &menu, "retries").unwrap();
    let seen = f.look("retries");
    assert_eq!(seen["previous_request"], "Stop. Do not touch the clock");
    assert_eq!(seen["reason"], "incomplete_capture");
    assert!(seen["next_step"].is_null());

    // An answered one stays too, or only the history would have the real work.
    let f = Fixture::new(true);
    let question = f.two();
    f.event("other", "UserPromptSubmit", 2, "Now fix the retry timer");
    f.event("other", "Stop", 2, "Found the cause");
    let menu = f.menu("reader");
    f.event("reader", "UserPromptSubmit", 2, "The second one");
    f.pick("reader", &menu, &question).unwrap();
    f.event("reader", "Stop", 2, "Fixed");
    let seen = f.look(&question);
    assert_eq!(seen["previous_request"], "Now fix the retry timer");
    assert_eq!(seen["latest_request"], "The second one");
    assert_eq!(seen["kind"], "draft");
    Ok(())
}

/// Every turn of a task, in the file beside the journal.
impl Fixture {
    fn histories(&self) -> Vec<PathBuf> {
        let files = fs::read_dir(self._dir.path()).unwrap();
        let files = files.map(|f| f.unwrap().path());
        files
            .filter(|f| f.to_str().unwrap().contains(".history-"))
            .collect()
    }
    /// The current file of the only task.
    fn history(&self) -> PathBuf {
        let mut files = self.histories();
        files.retain(|f| !f.to_str().unwrap().ends_with(".old"));
        assert_eq!(files.len(), 1, "{files:?}");
        files.remove(0)
    }
    /// Every byte Brain keeps, with the journal and what is beside it.
    fn disk(&self) -> String {
        let mut all = String::new();
        for file in fs::read_dir(self._dir.path()).unwrap() {
            let path = file.unwrap().path();
            if path.is_file() {
                all += &String::from_utf8_lossy(&fs::read(path).unwrap());
            }
        }
        all
    }
    fn turn(&self, task: &str, n: usize) -> Vec<Value> {
        self.pages(task, &n.to_string())
    }
    fn past(&self, task: &str, wanted: Past) -> Value {
        past(&self.store, &self.p, task, &wanted, Form::Json).unwrap()
    }
    fn search(&self, task: &str, text: &str) -> Value {
        self.past(task, Past::Search(text, None))
    }
    /// Run a command that Brain printed. It has to be complete as it is.
    fn follow(&self, command: &Value) -> Value {
        let words = shell_words::split(command.as_str().unwrap()).unwrap();
        let words: Vec<_> = words.iter().map(|w| &**w).collect();
        let [
            "brain",
            "--db",
            path,
            "resume",
            task,
            "--turns",
            range,
            "--json",
        ] = words[..]
        else {
            panic!("{words:?}")
        };
        assert_eq!(Store::resolve(Some(path)).unwrap().path, self.store.path);
        let range = Range::parse(range).unwrap();
        past(&self.store, &self.p, task, &Past::Turns(range), Form::Json).unwrap()
    }
    fn draft(&self) -> String {
        self.get("sender")["task"].as_str().unwrap().into()
    }
}

fn named(entries: &[Value], kind: &str) -> Vec<Value> {
    let found = entries.iter().filter(|e| e["type"] == kind);
    found.cloned().collect()
}

fn printed(read: &Value) -> usize {
    Form::Json.size(read)
}

fn entries(read: &Value) -> Vec<Value> {
    read["timeline"].as_array().unwrap().clone()
}

/// Every page of an outline, as it is printed.
impl Fixture {
    fn outline(&self, task: &str, form: Form) -> Vec<Value> {
        let read = |range| past(&self.store, &self.p, task, &Past::Timeline(range), form);
        let mut pages = vec![read(None).unwrap()];
        assert_eq!(pages[0]["outline"], true);
        while let Some(rest) = pages.last().unwrap()["rest"].as_str() {
            let words = shell_words::split(rest).unwrap();
            let words: Vec<_> = words.iter().map(|w| &**w).collect();
            assert_eq!(words.last() == Some(&"--json"), form == Form::Json);
            let [.., "resume", of, "--timeline", "--turns", range] =
                words[..words.len() - usize::from(form == Form::Json)]
            else {
                panic!("{words:?}")
            };
            assert_eq!(of, task);
            pages.push(read(Some(Range::parse(range).unwrap())).unwrap());
        }
        for page in &pages {
            let size = form.print(page).len();
            assert!(size <= policy::TIMELINE_LIMIT, "{form:?} {size}");
        }
        assert_eq!(pages[0]["page_count"], pages.len());
        pages
    }
}

fn numbers(entries: &[Value]) -> Vec<u64> {
    let turns = entries.iter().filter(|e| e["type"] == "turn");
    turns.map(|t| t["turn"].as_u64().unwrap()).collect()
}

const FORMS: [Form; 3] = [Form::Json, Form::Text, Form::Markdown];

// policy: outline.words, outline.pages, outline.commands, outline.checkpoints
// policy: outline.sources, outline.turns, search.scope, search.hits, history.file
#[test]
fn every_turn_of_a_long_session_can_be_found_and_read() -> Result<()> {
    let f = Fixture::new(true);
    // What matters comes after some five hundred characters.
    let before = "The output of last night looks fine to me. ".repeat(12);
    let after = "Tell me when it is green. ".repeat(4);
    let rule = "Never change the Public API of retry.py, other teams import it.";
    let reversal = "I have changed my mind, we do not do the second pass any more.";
    let dead_end = "The monotonic clock was a dead end, please do not come back to it.";
    // Claude Code says which commands failed.
    let send = |event: &str, turn: u8, text: &str| {
        let e = json!({"hook_event_name":event,"cwd":f.p.cwd,"session_id":"sender",
            "source":"startup","prompt_id":format!("t{turn}"),"prompt":text,
            "last_assistant_message":text});
        hook(&f.store, "claude", e.to_string().as_bytes());
    };
    let tool = |event: &str, turn: u8, name: &str, input: Value| {
        let e = json!({"hook_event_name":event,"cwd":f.p.cwd,"session_id":"sender",
            "prompt_id":format!("t{turn}"),"tool_use_id":input.to_string(),"tool_name":name,
            "tool_input":input,"tool_response":{},"error":"Exit code 3"});
        record(&f.store, "claude", e.to_string().as_bytes());
    };
    send("SessionStart", 0, "");
    for turn in 1..=60u8 {
        let fact = match turn {
            12 => rule,
            30 => reversal,
            _ => "Go on.",
        };
        let asked = format!("Ask {turn}. {before}{fact} {after}");
        send("UserPromptSubmit", turn, &asked);
        let command = json!({"command":format!("pytest tests/case_{turn}.py")});
        tool("PreToolUse", turn, "Bash", command.clone());
        tool("PostToolUse", turn, "Bash", command);
        let file = f.p.cwd.join(format!("src/part_{turn}.py"));
        tool("PostToolUse", turn, "Edit", json!({"file_path":file}));
        if turn == 20 {
            let clock = json!({"command":"python clock.py --monotonic"});
            tool("PostToolUseFailure", turn, "Bash", clock);
        }
        let fact = if turn == 20 { dead_end } else { "Done." };
        let reply = format!("Told {turn}. {before}{fact} {after}");
        send("Stop", turn, &reply);
        if turn == 30 || turn == 31 {
            let edit = Save {
                next_step: Some("HIDDEN STEP".into()),
                task: "retries".into(),
                expect: i64::from(turn) - 30,
                goal: Some("Fix retries".into()),
                progress: format!("Progress {turn}"),
                source: Some("claude:sender".into()),
                ..Save::default()
            };
            checkpoint(&f.store, &f.p, edit, None)?;
        }
    }
    assert!(
        f.note("retries").dropped > 0,
        "the journal alone has lost some"
    );

    for form in FORMS {
        let pages = f.outline("retries", form);
        assert!(pages.len() <= policy::OUTLINE_PAGES);
        let printed: Vec<_> = pages.iter().map(|p| form.print(p)).collect();
        for fact in [rule, reversal, "python clock.py --monotonic"] {
            assert_eq!(printed.concat().matches(fact).count(), 1, "{form:?} {fact}");
        }
        assert!(!printed.concat().contains("HIDDEN STEP"));
        let all: Vec<_> = pages.iter().flat_map(entries).collect();
        assert_eq!(numbers(&all), (1..=60).collect::<Vec<_>>());
        for (page, text) in pages.iter().zip(&printed) {
            let Some(rest) = page["rest"].as_str() else {
                continue;
            };
            assert!(text.contains(rest));
        }
    }
    let pages = f.outline("retries", Form::Json);
    let first = &pages[0];
    assert_eq!(
        (&first["turns"], &first["dropped"]),
        (&json!(60), &json!(0))
    );
    assert_eq!(first["sources"], json!({"s1":"claude:sender"}));
    // The list on the first page is the whole outline.
    let mut listed = Vec::new();
    for command in first["pages"].as_array().unwrap() {
        let words = shell_words::split(command.as_str().unwrap())?;
        let range = Range::parse(&words[words.len() - 2])?;
        let page = f.past("retries", Past::Timeline(Some(range)));
        listed.extend(entries(&page));
    }
    let all: Vec<_> = pages.iter().flat_map(entries).collect();
    assert_eq!(listed, all);
    let turns = named(&all, "turn");
    for t in &turns {
        let n = t["turn"].as_u64().unwrap();
        assert_eq!((&t["by"], &t["end"]), (&json!("s1"), &json!("answered")));
        assert_eq!(t["files"], json!([format!("src/part_{n}.py")]));
        let whole = &entries(&f.follow(&t["read"]))[0];
        assert_eq!(
            (&whole["turn"], &whole["request"]),
            (&t["turn"], &t["request"])
        );
        let (short, reply) = (
            t["reply"].as_str().unwrap(),
            whole["reply"].as_str().unwrap(),
        );
        let (head, tail) = short.split_once(" [… ").unwrap();
        let tail = tail.split_once(" …] ").unwrap().1;
        assert!(reply.starts_with(head) && reply.ends_with(tail));
        let length = |s: &str| s.chars().count();
        assert_eq!((length(head), length(tail)), (160, 160));
    }
    let clock = &turns[19];
    assert_eq!(
        (&clock["commands"], &clock["failures"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(
        clock["failed"],
        json!([{"command":"python clock.py --monotonic","phase":"failed","exit":3}])
    );
    let whole = f.follow(&clock["read"]).to_string();
    assert!(whole.contains(dead_end) && !clock.to_string().contains(dead_end));
    let saves = named(&all, "checkpoint");
    assert_eq!(saves.len(), 2);
    assert_eq!(
        (&saves[0]["after"], &saves[1]["after"]),
        (&json!(30), &json!(31))
    );
    assert_eq!(saves[0]["progress"], "Progress 30");
    let full = f.read_on(&first["full"]);
    assert_eq!(numbers(&full), (1..=60).collect::<Vec<_>>());
    let search = first["search"].as_str().unwrap();
    assert!(search.ends_with("resume retries --search TEXT --json"));

    // The words were typed in another case.
    for (text, n, place) in [
        ("public api", 12, "request"),
        ("DEAD END", 20, "reply"),
        ("case_33", 33, "command"),
        ("part_44", 44, "file"),
    ] {
        let found = f.search("retries", text);
        let hits = found["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{text} {found}");
        assert_eq!(
            (&hits[0]["turn"], &hits[0]["in"]),
            (&json!(n), &json!(place))
        );
        let snippet = hits[0]["text"].as_str().unwrap();
        assert!(snippet.to_lowercase().contains(&text.to_lowercase()));
        assert!(snippet.chars().count() <= policy::SNIPPET_LIMIT);
        assert_eq!(entries(&f.follow(&hits[0]["read"]))[0]["turn"], n);
        assert_eq!(found["more_turns"], 0);
    }
    // No pattern, and nothing that only a checkpoint says.
    for none in ["public.api", "HIDDEN STEP", "Progress 30"] {
        assert_eq!(f.search("retries", none)["hits"], json!([]));
    }

    // A range that does not fit goes on where it stopped.
    let part = f.past("retries", Past::Turns(Range::parse("13-60")?));
    assert!(part["rest"].is_string());
    let pages = f.pages("retries", "13-60");
    assert_eq!(numbers(&pages), (13..=60).collect::<Vec<_>>());
    assert_eq!(named(&pages, "tool").len(), 2 * 48 + 1);
    assert_eq!(named(&pages, "checkpoint").len(), 2);
    assert!(!json!(pages).to_string().contains("HIDDEN STEP"));
    // The number can be too large, and nothing came before the first turn.
    for none in ["61", "0"] {
        let range = Range::parse(none)?;
        for wanted in [Past::Turns(range), Past::Timeline(Some(range))] {
            assert!(past(&f.store, &f.p, "retries", &wanted, Form::Json).is_err());
        }
    }
    for bad in ["", "a", "5-3", "-3", "3-", "1+-2", "1 - 2"] {
        assert!(Range::parse(bad).is_err(), "{bad}");
    }
    Ok(())
}

// policy: outline.words, outline.shorter, outline.range
#[test]
fn a_very_long_task_keeps_every_request() -> Result<()> {
    let f = Fixture::new(false);
    let filler = "look again at the timer ".repeat(80);
    for turn in 0..300usize {
        let words = match turn % 10 {
            0 => 1900,
            1..=7 => 900,
            _ => 90,
        };
        f.submit(
            (turn % 200) as u8,
            &format!("Mark{turn:03} {} End{turn:03}", &filler[..words]),
        );
        let reply = format!("Told{turn:03} {} Stop{turn:03}", &filler[..words]);
        f.event("sender", "Stop", (turn % 200) as u8, &reply);
    }
    let task = f.draft();
    let pages = f.outline(&task, Form::Json);
    assert!(pages.len() > policy::OUTLINE_PAGES);
    let all: Vec<_> = pages.iter().flat_map(entries).collect();
    assert_eq!(numbers(&all), (1..=300).collect::<Vec<_>>());
    let (first, last) = policy::OUTLINE_REQUESTS[1];
    for (i, t) in all.iter().enumerate() {
        let (request, reply) = (t["request"].as_str().unwrap(), t["reply"].as_str().unwrap());
        assert!(request.starts_with(&format!("Mark{i:03}")));
        assert!(request.ends_with(&format!("End{i:03}")));
        assert!(reply.starts_with(&format!("Told{i:03}")));
        // The end of a reply is the first thing to go.
        assert_eq!(reply.contains("Stop"), i % 10 > 7, "{reply}");
        if let Some((head, tail)) = request.split_once(" [… ") {
            let tail = tail.split_once(" …] ").unwrap().1;
            assert_eq!((head.len(), tail.len()), (first, last));
        }
    }
    // Any range will do.
    let some = f.past(&task, Past::Timeline(Some(Range::parse("100-103")?)));
    assert_eq!(numbers(&entries(&some)), [100, 101, 102, 103]);
    assert_eq!(entries(&some), all[99..103]);
    assert!(some["pages"].is_null() && some["rest"].is_string());

    // As a task grows, the end of the replies goes first.
    let f = Fixture::new(false);
    let mut seen = Vec::new();
    for turn in 1..=200 {
        f.submit(turn, &format!("{turn} {}", &filler[..900]));
        f.event("sender", "Stop", turn, &filler);
        if turn >= 80 && turn % 4 == 0 {
            let page = entries(&f.past(&f.draft(), Past::Timeline(None)));
            let any = |key: &str, mark: &str| {
                page.iter().any(|t| t[key].as_str().unwrap().contains(mark))
            };
            seen.push((any("reply", " …] "), any("request", " [… ")));
        }
    }
    seen.dedup();
    assert_eq!(seen, [(true, false), (false, false), (false, true)]);

    // With fewer turns there is room for more of each.
    let f = Fixture::new(false);
    for turn in 1..=30 {
        let text = format!("{} End{turn}", &filler[..1500]);
        f.submit(turn, &text);
        f.event("sender", "Stop", turn, &text);
    }
    let (first, last) = policy::OUTLINE_REQUESTS[0];
    for t in f.outline(&f.draft(), Form::Json).iter().flat_map(entries) {
        let (request, reply) = (t["request"].as_str().unwrap(), t["reply"].as_str().unwrap());
        assert!(request.contains(" [… "));
        assert_eq!(request.find(" [… "), Some(first));
        assert_eq!(
            request.len() - request.find(" …] ").unwrap() - " …] ".len(),
            last
        );
        assert!(reply.ends_with(&format!("End{}", t["turn"])));
    }
    Ok(())
}

// policy: outline.exact, outline.pages, outline.turns, search.hits
#[test]
fn every_read_fits_as_it_is_printed() -> Result<()> {
    let mut exact = [0; 3];
    let short = (1..=20).step_by(2).map(|words| (18, words));
    for (turns, words) in short.chain([(50, 12), (60, 90), (200, 20)]) {
        let f = Fixture::new(false);
        for turn in 1..=turns {
            // Quotes, controls and wide letters take more room in some formats.
            let text = "say \"é🦀\\\" ".repeat(words + usize::from(turn % 7) * 8);
            f.submit(turn, &format!("Ask {turn} {text}"));
            f.shell(turn, &format!("make {turn} '{}'", "🦀".repeat(40)));
            f.event("sender", "Stop", turn, &format!("Told {turn} {text}"));
        }
        let task = f.draft();
        for form in FORMS {
            let read = |wanted: Past| past(&f.store, &f.p, &task, &wanted, form).unwrap();
            if read(Past::Timeline(None))["outline"] == true {
                let all: Vec<_> = f.outline(&task, form).iter().flat_map(entries).collect();
                assert_eq!(numbers(&all), (1..=u64::from(turns)).collect::<Vec<_>>());
            } else {
                assert_eq!(turns, 18);
                exact[FORMS.iter().position(|f| *f == form).unwrap()] += 1;
            }
            let hits = read(Past::Search("say", None));
            assert!(form.print(&hits).len() <= policy::TIMELINE_LIMIT);
            let found = hits["hits"].as_array().unwrap().len();
            assert!(found > 0);
            assert_eq!(hits["more_turns"], usize::from(turns) - found);
            let mut from = "1-9999".to_owned();
            loop {
                let page = read(Past::Turns(Range::parse(&from)?));
                assert!(form.print(&page).len() <= policy::TIMELINE_LIMIT);
                let Some(rest) = page["rest"].as_str() else {
                    break;
                };
                let back = usize::from(form == Form::Json);
                let next = shell_words::split(rest)?
                    .into_iter()
                    .nth_back(back)
                    .unwrap();
                assert_ne!(next, from);
                from = next;
            }
        }
    }
    // What fits as text can be too long as JSON.
    assert!(0 < exact[0] && exact[0] < exact[1], "{exact:?}");
    Ok(())
}

// policy: outline.range
#[test]
fn a_range_gives_an_outline_of_a_short_task_too() -> Result<()> {
    let f = Fixture::new(false);
    for turn in 1..=3 {
        f.submit(turn, &format!("Ask {turn}"));
        f.event("sender", "Stop", turn, "Told");
    }
    let page = f.past(&f.draft(), Past::Timeline(Some(Range::parse("2")?)));
    assert_eq!(
        (&page["outline"], numbers(&entries(&page))),
        (&json!(true), vec![2])
    );
    assert_eq!(page["rest_turns"], "3");
    Ok(())
}

// policy: outline.pages, outline.commands
#[test]
fn a_long_path_shortens_the_list_of_pages() -> Result<()> {
    let mut f = Fixture::new(false);
    let deep = (0..5).fold(f._dir.path().to_owned(), |dir, _| dir.join("x".repeat(60)));
    fs::create_dir_all(&deep)?;
    f.store = Store::resolve(deep.join("db").to_str())?;
    f.store.enroll(&f.p, true)?;
    let filler = "look again ".repeat(80);
    for turn in 1..=200 {
        f.submit(turn, &filler);
        f.event("sender", "Stop", turn, &filler);
    }
    let pages = f.outline(&f.draft(), Form::Json);
    assert!(pages[0]["pages"].is_null() && pages.len() > 1);
    let all: Vec<_> = pages.iter().flat_map(entries).collect();
    assert_eq!(numbers(&all), (1..=200).collect::<Vec<_>>());
    Ok(())
}

// policy: outline.checkpoints, outline.pages
#[test]
fn an_outline_of_many_checkpoints_has_all_of_them() -> Result<()> {
    let f = Fixture::new(true);
    for revision in 0..200 {
        let edit = Save {
            task: "retries".into(),
            expect: revision,
            goal: (revision == 0).then(|| "Fix retries".into()),
            progress: format!("P{revision} {}", "\"".repeat(390)),
            next_step: Some(format!("HIDDEN {revision}")),
            ..Save::default()
        };
        checkpoint(&f.store, &f.p, edit, None)?;
    }
    let pages = f.outline("retries", Form::Json);
    let all: Vec<_> = pages.iter().flat_map(entries).collect();
    let revisions: Vec<_> = all
        .iter()
        .map(|e| e["revision"].as_i64().unwrap())
        .collect();
    assert_eq!(revisions, (1..=200).collect::<Vec<_>>());
    assert!(all.iter().all(|e| e["after"] == 0));
    assert!(!json!(all).to_string().contains("HIDDEN"));
    // There is no turn, but this is what `--turns 0` is for.
    assert_eq!(named(&f.pages("retries", "0"), "checkpoint").len(), 200);
    Ok(())
}

// policy: search.hits, search.scope, search.missing
#[test]
fn a_search_has_one_hit_for_each_turn() -> Result<()> {
    let f = Fixture::new(false);
    for turn in 1..=50 {
        f.submit(
            turn,
            "Look at the timer. Don\u{2019}t  touch\nthe \u{201c}billing\u{201d} module.",
        );
        f.event(
            "sender",
            "Stop",
            turn,
            &format!("The timer {}", "is fine ".repeat(400)),
        );
    }
    let task = f.draft();
    let mut seen = Vec::new();
    let mut found = f.search(&task, "TIMER");
    loop {
        let hits = found["hits"].as_array().unwrap().clone();
        assert!(hits.len() <= policy::SEARCH_TURNS);
        for hit in &hits {
            assert_eq!((&hit["places"], &hit["in"]), (&json!(2), &json!("request")));
            seen.push(hit["turn"].as_u64().unwrap());
        }
        let more = found["more_turns"].as_u64().unwrap();
        assert_eq!(more, 50 - seen.len() as u64);
        let Some(rest) = found["rest"].as_str() else {
            break;
        };
        let words = shell_words::split(rest)?;
        let [.., text, turns, range, json] = &words[..] else {
            panic!("{words:?}")
        };
        assert_eq!(
            (&**text, &**turns, &**json),
            ("--search=TIMER", "--turns", "--json")
        );
        found = f.past(&task, Past::Search("TIMER", Some(Range::parse(range)?)));
    }
    assert_eq!(seen, (1..=50).collect::<Vec<_>>());
    // Neither quotes nor line breaks have to be the same.
    for text in [
        "don't touch the \"billing\"",
        "DON\u{2018}T\n touch   the",
        " don't ",
    ] {
        assert_eq!(f.search(&task, text)["more_turns"], 30, "{text}");
    }
    let missing = f.search(&task, "elephant");
    assert_eq!(missing["hits"], json!([]));
    assert_eq!(
        missing["not_searched"],
        "Checkpoints are not searched. The stored text of 50 turns is shortened."
    );
    let part = Past::Search("elephant", Some(Range::parse("7")?));
    let missing = f.past(&task, part)["not_searched"].to_string();
    assert!(missing.contains("of 1 turn is"), "{missing}");
    for none in ["  ", "\n"] {
        let wanted = Past::Search(none, None);
        assert!(past(&f.store, &f.p, &task, &wanted, Form::Json).is_err());
    }

    // A search text longer than a snippet has no hits inside a hit.
    let f = Fixture::new(false);
    f.submit(1, &"ab".repeat(600));
    let found = f.search(&f.draft(), &"ab".repeat(150));
    assert_eq!(found["hits"][0]["places"], 4);
    Ok(())
}

// policy: note.both-ends, note.text-limit
#[test]
fn a_long_text_keeps_its_end() -> Result<()> {
    let f = Fixture::new(false);
    let trace = "at com.example.Billing.run(Billing.java:7) é\n".repeat(200);
    let asked = format!("It crashes.\n{trace}\nFix it, but do not touch the billing module.");
    f.submit(1, &asked);
    f.event(
        "sender",
        "Stop",
        1,
        &format!("Found it. {trace} Shall I go on?"),
    );
    let turn = &f.timeline()[0];
    assert_eq!(turn["shortened"], true);
    for (key, limit, start, end) in [
        (
            "request",
            policy::REQUEST_LIMIT,
            "It crashes.",
            "do not touch the billing module.",
        ),
        ("reply", policy::REPLY_LIMIT, "Found it.", "Shall I go on?"),
    ] {
        let text = turn[key].as_str().unwrap();
        assert!(text.starts_with(start) && text.ends_with(end));
        assert!((limit - 8..=limit).contains(&text.len()), "{}", text.len());
        let (head, tail) = text.split_once(policy::CUT).unwrap();
        assert!(head.len().abs_diff(3 * tail.len()) < 16);
    }
    let seen = f.open("reader");
    assert!(
        seen["latest_request"]
            .as_str()
            .unwrap()
            .ends_with("billing module.")
    );
    assert_eq!(seen["excerpts_only"], true);
    // The filter sees what is cut out of the middle.
    let secret = format!("{trace} API_KEY=sk-live-0123456789abcdef {trace}");
    f.submit(2, &secret);
    assert_eq!(f.note(&f.draft()).request.as_deref(), Some(policy::OMITTED));
    Ok(())
}

// policy: timeline.not-shown, timeline.dropped
#[test]
fn a_record_says_what_it_does_not_show() -> Result<()> {
    let f = Fixture::new(true);
    f.submit(1, "Fix the timer");
    f.event("sender", "Stop", 1, "Fixed");
    assert!(f.get("sender").get("not_shown").is_none());
    f.submit(2, "Never touch retry.py");
    f.event("sender", "Stop", 2, "Fine");
    assert!(f.get("sender").get("not_shown").is_none());
    f.submit(3, "Look at the tests");
    f.event("sender", "Stop", 3, "Looked");
    let task = f.draft();
    let said = |v: &Value| v["not_shown"].as_str().unwrap().to_owned();
    assert!(said(&f.get("sender")).starts_with("1 request of the user is not shown here. A later"));
    for turn in 4..=40 {
        f.submit(turn, &format!("Go on {turn} {}", "and on ".repeat(200)));
        f.event("sender", "Stop", turn, "Went on");
    }
    assert!(f.note(&task).dropped > 0);
    let plain = read(&f.store, &f.p, &task, None)?;
    for seen in [plain, f.get("sender"), f.open("reader")] {
        assert!(said(&seen).starts_with("38 requests of the user are not shown here."));
        assert!(seen["history"].is_string() && seen.get("dropped").is_none());
    }
    // Without the file those turns are gone for everybody.
    fs::remove_file(f.history())?;
    let lost = f.note(&task).dropped;
    assert_eq!(f.open("other")["dropped"], lost);

    // What it says is true at any size.
    for size in (900..policy::REQUEST_LIMIT).step_by(40) {
        let f = Fixture::new(false);
        for turn in 1..=4 {
            f.submit(turn, &format!("{turn}{}", "w".repeat(size)));
            f.event("sender", "Stop", turn, "Done");
        }
        let seen = f.open("reader");
        assert!(seen.to_string().len() < policy::LOOKUP_LIMIT);
        let shown = ["first_request", "latest_request"].iter();
        let shown = shown.filter(|key| seen[**key].is_string()).count();
        if let Some(said) = seen["not_shown"].as_str() {
            assert!(
                said.starts_with(&format!("{} request", 4 - shown)),
                "{size} {said}"
            );
        }
    }
    Ok(())
}

// policy: history.digest, search.scope
#[test]
fn what_was_done_in_a_turn_outlives_the_trail() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "Start");
    f.event("sender", "Stop", 1, "Started");
    f.submit(2, "Fix the timer");
    f.shell(2, "make early");
    f.edit(2, &["src/timer.py"]);
    f.event("sender", "Stop", 2, "Fixed");
    let task = f.draft();
    for turn in 3..=6 {
        f.submit(turn, "Go on");
        for i in 0..400 {
            f.shell(turn, &format!("echo {turn} {i} {}", "x".repeat(100)));
        }
        f.event("sender", "Stop", turn, "Went on");
    }
    assert!(!f.traces().contains("make early"));
    let seen = f.turn(&task, 2);
    assert!(named(&seen, "tool").is_empty());
    let did = &seen[0]["did"];
    assert_eq!((&did["commands"], &did["edits"]), (&json!(1), &json!(1)));
    assert_eq!(did["files"], json!(["src/timer.py"]));
    assert_eq!(did["last"][0]["command"], "make early");
    assert!(did.get("incomplete").is_none());
    let found = f.search(&task, "MAKE EARLY");
    let note = found["not_searched"].as_str().unwrap();
    assert!(
        note.ends_with("Some commands or files of 4 turns are not on record."),
        "{note}"
    );
    let hit = &found["hits"][0];
    assert_eq!((&hit["turn"], &hit["in"]), (&json!(2), &json!("command")));
    // A turn that lost entries before it ended says so.
    let long = &f.turn(&task, 5)[0]["did"];
    assert_eq!(long["incomplete"], true);
    assert_eq!(long["shortened"], true);
    assert!(long.to_string().len() <= policy::TURN_DIGEST_LIMIT);
    let text = fs::read_to_string(f.history())?;
    let longest = text.lines().map(str::len).max().unwrap();
    assert!(longest < 2 * policy::TURN_DIGEST_LIMIT, "{longest}");
    Ok(())
}

// policy: history.digest
#[test]
fn a_summary_puts_failed_commands_first_and_stays_small() {
    let f = Fixture::new(false);
    let send = |event: &str, turn: u8, more: Value| {
        let mut e = json!({"hook_event_name":event,"cwd":f.p.cwd,"session_id":"s","source":"startup",
            "prompt_id":format!("t{turn}"),"prompt":"Go","last_assistant_message":"Went"});
        e.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let bytes = e.to_string();
        if event.contains("ToolUse") {
            record(&f.store, "claude", bytes.as_bytes());
        } else {
            hook(&f.store, "claude", bytes.as_bytes());
        }
    };
    send("SessionStart", 0, json!({}));
    send("UserPromptSubmit", 1, json!({}));
    for i in 0..40 {
        let failed = i == 1 || i == 2;
        let name = if failed {
            "PostToolUseFailure"
        } else {
            "PostToolUse"
        };
        let error = if failed {
            json!("Exit code 2")
        } else {
            Value::Null
        };
        send(
            name,
            1,
            json!({"tool_name":"Bash","tool_use_id":format!("c{i}"),"error":error,
                "tool_input":{"command":format!("run {i} {}", "y".repeat(100))}}),
        );
    }
    send("Stop", 1, json!({}));
    let text = fs::read_to_string(f.history()).unwrap();
    let end = text.lines().find(|l| l.contains(r#""end":{"#)).unwrap();
    let did = &serde_json::from_str::<Value>(end).unwrap()["end"]["did"];
    assert_eq!(
        (&did["commands"], &did["failures"]),
        (&json!(40), &json!(2))
    );
    let first = |ran: &Value| -> usize {
        let command = ran["command"].as_str().unwrap();
        command.split(' ').nth(1).unwrap().parse().unwrap()
    };
    assert_eq!(did["shortened"], true);
    assert!(did.to_string().len() <= policy::TURN_DIGEST_LIMIT);
    // The failed ones take precedence, and then the last ones, as they ran.
    let failed = did["failed"].as_array().unwrap();
    let numbers: Vec<_> = failed.iter().map(|r| (first(r), &r["exit"])).collect();
    assert_eq!(numbers, [(1, &json!(2)), (2, &json!(2))]);
    let last: Vec<_> = did["last"].as_array().unwrap().iter().map(first).collect();
    assert!(last.len() > 3 && last.is_sorted() && last.last() == Some(&39));
}

// policy: history.killed
#[test]
fn a_killed_turn_shows_what_the_trail_has() -> Result<()> {
    let f = Fixture::new(false);
    let long = "x".repeat(policy::REQUEST_LIMIT);
    for turn in 1..=12 {
        f.submit(turn, &format!("Turn {turn} {long}"));
        f.event("sender", "Stop", turn, "Done");
    }
    f.submit(13, "The last one");
    f.shell(13, "make world");
    f.edit(13, &["src/last.py"]);
    let task = f.draft();
    let text = fs::read_to_string(f.history())?;
    assert!(text.contains("The last one") && !text.contains("make world"));
    let pages = f.outline(&task, Form::Json);
    assert_eq!(pages[0]["last_command"]["command"], "make world");
    let last = entries(pages.last().unwrap()).pop().unwrap();
    assert_eq!(
        (&last["turn"], &last["end"]),
        (&json!(13), &json!("pending"))
    );
    assert_eq!(last["commands"], 1);
    assert_eq!(last["files"], json!(["src/last.py"]));
    let whole = f.follow(&last["read"]).to_string();
    assert!(whole.contains("make world"));
    assert_eq!(named(&f.turn(&task, 13), "tool").len(), 2);

    // It is written down when the next turn begins.
    f.submit(14, "Go on");
    let text = fs::read_to_string(f.history())?;
    assert!(text.contains("make world"));
    fs::remove_file(&f.trails()[0])?;
    let seen = &f.turn(&task, 13)[0];
    assert_eq!(seen["end"], "pending");
    assert_eq!(seen["did"]["last"][0]["command"], "make world");
    Ok(())
}

// policy: history.limit
#[test]
fn a_history_holds_over_fifty_turns_of_the_longest() {
    let f = Fixture::new(false);
    let mut fewest = usize::MAX;
    for turn in 1..=150u8 {
        let start = if turn == 1 { "The goal" } else { "Go on" };
        f.submit(
            turn,
            &format!("{start} {}", "word ".repeat(policy::REQUEST_LIMIT / 4)),
        );
        for i in 0..9 {
            let command = format!("make {turn} {i} {}", "x".repeat(policy::COMMAND_LIMIT));
            f.tool("sender", "PostToolUse", turn, &command, "Bash", &command);
        }
        let reply = "word ".repeat(policy::REPLY_LIMIT / 4);
        f.event("sender", "Stop", turn, &reply);
        let note = f.note(&f.draft());
        let kept = history::turns(&f.store, &f.p, &note);
        if kept.len() < usize::from(turn) {
            fewest = fewest.min(kept.len());
            let did = kept.last().unwrap().did.as_ref().unwrap();
            let size = serde_json::to_string(did).unwrap().len();
            assert!(size > policy::TURN_DIGEST_LIMIT * 3 / 4, "{size}");
        }
    }
    // The README promises this.
    assert!((55..100).contains(&fewest), "{fewest}");
}

// policy: history.limit, history.numbers, timeline.pinned
#[test]
fn a_very_long_history_drops_the_oldest_turns_but_never_the_first() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "The goal");
    f.shell(1, "make plan");
    f.event("sender", "Stop", 1, "Started");
    let (ask, tell) = (
        "\"".repeat(policy::REQUEST_LIMIT),
        "\"".repeat(policy::REPLY_LIMIT),
    );
    for turn in 2..=150u8 {
        f.submit(turn, &format!("ask{turn} {ask}"));
        f.event("sender", "Stop", turn, &format!("tell{turn} {tell}"));
        let size: u64 = f
            .histories()
            .iter()
            .map(|p| p.metadata().unwrap().len())
            .sum();
        assert!(size <= policy::HISTORY_LIMIT as u64 + 64 * 1024, "{size}");
    }
    assert_eq!(f.histories().len(), 2);
    let task = f.draft();
    let read = timeline(&f.store, &f.p, &task)?;
    let dropped = read["dropped"].as_u64().unwrap();
    assert!(dropped > 20 && dropped < 110, "{dropped}");
    assert_eq!(read["turns"], 150);
    let all = entries(&read);
    assert_eq!(all[0]["request"], "The goal");
    // The journal repeats the first request, but only the file has the rest.
    fs::remove_file(&f.trails()[0])?;
    let first = &f.turn(&task, 1)[0];
    assert_eq!(first["did"]["last"][0]["command"], "make plan");
    assert_eq!(all[1]["type"], "dropped");
    assert_eq!(all[1]["turns"], format!("2-{}", dropped + 1));
    assert_eq!(all[1]["count"], dropped);
    let pages = f.pages(&task, "1-150");
    assert_eq!(pages[1], all[1]);
    let turns = named(&pages, "turn");
    assert_eq!(turns.len() as u64 + dropped, 150);
    for t in &turns[1..] {
        let n = t["turn"].as_u64().unwrap();
        assert!(
            t["request"]
                .as_str()
                .unwrap()
                .starts_with(&format!("ask{n} "))
        );
        assert!(
            t["reply"]
                .as_str()
                .unwrap()
                .starts_with(&format!("tell{n} "))
        );
    }
    assert_eq!(f.search(&task, "ask150")["dropped"], dropped);
    Ok(())
}

// policy: history.numbers
#[test]
fn a_number_never_changes() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Saved");
    // The next session starts by carrying on, which is a turn without a request.
    f.open("reader");
    f.event("reader", "Stop", 1, "Carried on");
    let long = "z".repeat(policy::REQUEST_LIMIT);
    for turn in 3..=20 {
        f.event(
            "reader",
            "UserPromptSubmit",
            turn,
            &format!("n{turn} {long}"),
        );
        f.event("reader", "Stop", turn, &format!("r{turn}"));
        for n in [1, 2, 3, usize::from(turn)] {
            let seen = &f.turn("retries", n)[0];
            assert_eq!(seen["turn"], n);
            match n {
                1 => assert_eq!(seen["request"], "Run the retry test"),
                2 => assert_eq!(seen["reply"], "Carried on"),
                n => assert_eq!(seen["reply"], format!("r{n}")),
            }
        }
    }
    // A note whose first turn had no request keeps the numbers too.
    let mut note = Note::default();
    let turn = |at: i64, request: Option<&str>| records::Turn {
        at,
        source: "codex:s".into(),
        request: request.map(|r| gate::Excerpt::request(r).0),
        reply: None,
        end: records::Phase::Answered,
        shortened: false,
    };
    let event = |at| (Event::Ended, at, None);
    let mut db = f.store.init()?;
    let tx = db.transaction()?;
    for n in 1..=30 {
        note.log
            .push(turn(n, (n > 1).then_some(&*format!("q{n} {long}"))));
        history::record(
            (&f.store, &mut Files::default()),
            &f.p,
            &mut note,
            event(n),
            Default::default(),
        )?;
        note.save(&tx, &f.p, "@late", now())?;
    }
    let turns = history::turns(&f.store, &f.p, &note);
    assert!(note.dropped > 20);
    let at: Vec<_> = turns.iter().map(|t| (t.n as i64, t.turn.at)).collect();
    assert_eq!(at, (1..=30).map(|n| (n, n)).collect::<Vec<_>>());
    Ok(())
}

// policy: history.joined, history.numbers
#[test]
fn a_menu_answer_takes_its_turns_and_what_it_did_along() -> Result<()> {
    let f = Fixture::new(true);
    f.two();
    let menu = f.menu("reader");
    f.event("reader", "Stop", 1, "Which one?");
    f.event("reader", "UserPromptSubmit", 2, "What was the first about?");
    f.tool("reader", "PostToolUse", 2, "a", "Bash", "git log");
    f.event("reader", "Stop", 2, "The retry test");
    f.event("reader", "UserPromptSubmit", 3, "That one");
    assert_eq!(f.histories().len(), 3);
    f.pick("reader", &menu, "retries").unwrap();
    assert_eq!(f.histories().len(), 2, "the answer's own file is gone");
    assert!(f.did("retries").contains(&"git log ended".into()));
    for trail in f.trails() {
        fs::remove_file(trail)?;
    }
    let turns = f.pages("retries", "1-9");
    let turns = named(&turns, "turn");
    assert_eq!(
        story(&turns),
        [
            "sender: Run the retry test / Saved / answered",
            "reader: What was the first about? / The retry test / answered",
            "reader: That one / - / pending"
        ]
    );
    assert_eq!(turns[1]["turn"], 2);
    assert_eq!(turns[1]["did"]["last"][0]["command"], "git log");
    Ok(())
}

// policy: history.fallback
#[test]
fn a_lost_or_damaged_history_never_stops_capture() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "First");
    f.event("sender", "Stop", 1, "One");
    let (task, path) = (f.draft(), f.history());
    let seen = || story(&named(&f.pages(&task, "1-99"), "turn"));

    // Lost: the journal still has the turns, and the next event adds them.
    fs::remove_file(&path)?;
    assert_eq!(seen(), ["sender: First / One / answered"]);
    f.submit(2, "Second");
    let text = fs::read_to_string(&path)?;
    assert!(text.contains("First") && text.contains("One") && text.contains("Second"));

    // Damaged: only the damaged lines are lost.
    let mut torn = fs::read(&path)?;
    torn.extend(b"\n{\"start\":{\"n\":9,\"at\"\n\xff\xfe\n[]\n{\"end\":{\"n\":40,\"end\":\"answered\"}}\n{\"star");
    fs::write(&path, &torn)?;
    f.event("sender", "Stop", 2, "Two");
    assert_eq!(seen().len(), 2);
    assert_eq!(seen()[1], "sender: Second / Two / answered");

    // Written, but the journal never committed it: a turn too many, and an end.
    let phantom = r#"
{"start":{"n":3,"at":1,"source":"codex:x","request":"PHANTOM"}}
{"end":{"n":3,"end":"answered","reply":"PHANTOM"}}
"#;
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    if text.is_empty() {
        text = String::from_utf8_lossy(&fs::read(&path)?).into_owned();
    }
    fs::write(&path, text + phantom)?;
    assert_eq!(seen().len(), 2);
    assert!(
        !json!(f.search(&task, "phantom")["hits"])
            .to_string()
            .contains("PHANTOM")
    );
    f.submit(3, "Third");
    assert_eq!(seen()[2], "sender: Third / - / pending");
    let early = r#"{"end":{"n":3,"at":2,"end":"answered","reply":"PHANTOM"}}"#;
    let text = fs::read_to_string(&path)?;
    fs::write(&path, format!("{text}\n{early}\n"))?;
    assert_eq!(seen()[2], "sender: Third / - / pending");

    // It cannot be written, or leads elsewhere.
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    f.event("sender", "Stop", 3, "Three");
    f.submit(4, "Fourth");
    assert!(!f.store.gap(&f.p));
    assert_eq!(seen().len(), 4);
    fs::remove_dir(&path)?;
    let elsewhere = f._dir.path().join("elsewhere");
    fs::write(&elsewhere, "mine")?;
    std::os::unix::fs::symlink(&elsewhere, &path)?;
    f.event("sender", "Stop", 4, "Four");
    assert_eq!(fs::read_to_string(&elsewhere)?, "mine");
    assert_eq!(seen()[3], "sender: Fourth / Four / answered");
    fs::remove_file(&path)?;
    f.submit(5, "Fifth");
    let text = fs::read_to_string(&path)?;
    assert!(
        (1..=5).all(|n| text.contains(&format!(r#""n":{n},"#))),
        "{text}"
    );
    Ok(())
}

// policy: history.lifetime
#[test]
fn no_word_of_a_turn_outlives_its_note() -> Result<()> {
    type End = fn(&Fixture) -> Result<()>;
    let ends: [(&str, End); 4] = [
        ("done", |f| {
            let edit = Save {
                task: "retries".into(),
                expect: 1,
                status: "done".into(),
                progress: "Fixed".into(),
                evidence: Some("test passed".into()),
                ..Save::default()
            };
            let turn = f.get("sender")["turn"].as_str().map(str::to_owned);
            checkpoint(&f.store, &f.p, edit, turn.as_deref()).map(drop)
        }),
        ("expired", |f| {
            f.age_all()?;
            // Any later event cleans up.
            hook(
                &f.store,
                "codex",
                json!({"hook_event_name":"UserPromptSubmit","cwd":f.p.cwd,"session_id":"new",
                    "turn_id":"t","prompt":"Unrelated"})
                .to_string()
                .as_bytes(),
            );
            Ok(())
        }),
        ("off", |f| f.store.enroll(&f.p, false)),
        ("reset", |f| {
            f.store.mark_gap(&f.p);
            f.store.enroll(&f.p, true)
        }),
    ];
    for (name, end) in ends {
        let f = Fixture::new(true);
        f.submit(1, "UNIQUEFIRST goal");
        f.save(0, f.get("sender")["turn"].as_str())?;
        let long = "\"".repeat(policy::REQUEST_LIMIT);
        for turn in 2..=60 {
            f.submit(turn, &format!("UNIQUEASK{turn} {long}"));
            f.shell(turn, &format!("make UNIQUECMD{turn}"));
            f.event("sender", "Stop", turn, &format!("UNIQUETELL{turn} {long}"));
        }
        let path = f.history();
        assert!(f.histories().len() == 2, "{name}: rotated");
        // What a crash during a rotation leaves.
        let mut left = path.clone().into_os_string();
        left.push(".AbC123");
        fs::write(&left, "UNIQUEASK7")?;
        assert!(f.disk().contains("UNIQUEASK3"));
        end(&f)?;
        let disk = f.disk();
        for word in ["UNIQUEFIRST", "UNIQUEASK", "UNIQUETELL", "UNIQUECMD"] {
            assert!(!disk.contains(word), "{name}: {word}");
        }
        assert!(!f.histories().contains(&path), "{name}");
    }

    // What an older Brain leaves goes once it is old, but no note loses its own.
    let f = Fixture::new(true);
    f.first();
    let own = f.history();
    let lost = f.store.history_of(f.p.key(), "0123456789abcdef");
    fs::write(&lost, "{}")?;
    let old = std::time::SystemTime::now()
        - std::time::Duration::from_millis(policy::NOTE_LIFETIME as u64 + 1000);
    let age = |path: &PathBuf| {
        fs::File::options()
            .append(true)
            .open(path)?
            .set_modified(old)
    };
    age(&own)?;
    f.event("other", "UserPromptSubmit", 1, "Something else");
    assert!(lost.exists(), "not old enough");
    age(&lost)?;
    f.event("other", "Stop", 1, "Fine");
    assert!(!lost.exists() && own.exists());
    Ok(())
}

// policy: history.transcripts
#[test]
fn turning_transcripts_off_keeps_the_turns_but_not_what_was_done() -> Result<()> {
    let f = Fixture::new(true);
    f.store.allow_transcripts(&f.p, true)?;
    let long = "\"".repeat(policy::REQUEST_LIMIT);
    for turn in 1..=60 {
        f.submit(turn, &format!("ask{turn} {long}"));
        f.shell(turn, "less session-file");
        f.event("sender", "Stop", turn, &long);
    }
    assert_eq!(f.histories().len(), 2);
    let left = f.store.history_of(f.p.key(), "0123456789abcdef.AbC123");
    fs::write(&left, "less session-file")?;
    assert!(f.disk().contains("less session-file"));
    f.store.allow_transcripts(&f.p, false)?;
    assert!(!f.disk().contains("less session-file"));
    assert!(!left.exists());
    let turns = named(&f.pages(&f.draft(), "1-60"), "turn");
    assert_eq!(turns.len(), 60);
    f.submit(61, "Still counted");
    assert_eq!(f.turn(&f.draft(), 61)[0]["request"], "Still counted");
    Ok(())
}

/// What has to happen when a commit fails or Brain is killed around it.
impl Fixture {
    fn done(&self) -> Save {
        Save {
            task: "retries".into(),
            expect: 1,
            status: "done".into(),
            progress: "Fixed".into(),
            evidence: Some("test passed".into()),
            ..Save::default()
        }
    }
    fn lock(&self) -> Connection {
        self.store.existing(true).unwrap().unwrap()
    }
    /// Forty turns, of which the note has only the latest.
    fn long(&self) {
        self.first();
        self.event("sender", "Stop", 1, "Ready");
        for turn in 2..=40 {
            self.submit(turn, &format!("ask{turn} {}", "x".repeat(3000)));
            self.shell(turn, &format!("make part{turn}"));
            self.event("sender", "Stop", turn, "Fine");
        }
    }
    /// Turns that a reader can still see.
    fn readable(&self, task: &str) -> usize {
        named(&self.pages(task, "1-9999"), "turn").len()
    }
    fn elsewhere(&self) {
        self.event("someone", "UserPromptSubmit", 1, "Unrelated work");
    }
    /// An event in another project, which captures as well.
    fn away(&self) {
        let root = self._dir.path().join("away");
        if !root.exists() {
            fs::create_dir(&root).unwrap();
            let other = Project::discover(&root).unwrap();
            self.store.enroll(&other, true).unwrap();
        }
        let body = json!({"hook_event_name":"UserPromptSubmit","cwd":root,"session_id":"away",
            "turn_id":now().to_string(),"prompt":"Unrelated work"});
        hook(&self.store, "codex", body.to_string().as_bytes());
    }
    fn age(&self, days: i64) -> Result<()> {
        self.lock().execute(
            "UPDATE handoffs SET updated=?1,data=json_set(data,'$.updated',?1)",
            [now() - days * 24 * 3_600_000],
        )?;
        Ok(())
    }
}

fn older_than_a_week(path: &Path) {
    let time = std::time::SystemTime::now() - Duration::from_secs(8 * 86_400);
    let file = fs::File::open(path).unwrap();
    file.set_modified(time).unwrap();
}

// policy: history.commit
#[test]
fn a_completion_that_fails_deletes_nothing() -> Result<()> {
    let f = Fixture::new(true);
    f.long();
    let turn = f.get("sender")["turn"].as_str().map(str::to_owned);
    // A reader keeps the commit from getting through.
    let reader = f.lock();
    let tx = reader.unchecked_transaction()?;
    tx.query_row("SELECT count(*) FROM handoffs", [], |r| r.get::<_, i64>(0))?;
    assert!(checkpoint(&f.store, &f.p, f.done(), turn.as_deref()).is_err());
    drop(tx);
    assert_eq!(f.readable("retries"), 40);
    assert!(f.did("retries").contains(&"make part40 ended".into()));
    // Nor does the next event, although a list says what was to be deleted.
    let lists = || f.histories().iter().filter(|p| is_list(p)).count();
    assert_eq!(lists(), 1);
    f.elsewhere();
    assert_eq!((lists(), f.readable("retries")), (0, 40));
    assert!(f.did("retries").contains(&"make part40 ended".into()));
    checkpoint(&f.store, &f.p, f.done(), turn.as_deref())?;
    assert!(
        f.histories()
            .iter()
            .all(|p| !fs::read_to_string(p).unwrap().contains("ask40"))
    );
    assert_eq!(lists(), 0);
    Ok(())
}

type Change = fn(&Fixture) -> Result<()>;

const RESETS: [(&str, Change); 3] = [
    ("off", |f| f.store.enroll(&f.p, false)),
    ("reset", |f| {
        f.store.mark_gap(&f.p);
        f.store.enroll(&f.p, true)
    }),
    ("transcripts", |f| f.store.allow_transcripts(&f.p, false)),
];

// policy: history.commit, history.erased
#[test]
fn a_reset_that_fails_deletes_nothing() {
    thread::scope(|s| {
        for (name, change) in RESETS {
            s.spawn(move || {
                let f = Fixture::new(true);
                f.store.allow_transcripts(&f.p, true).unwrap();
                f.long();
                let before = (f.histories(), f.trails(), f.disk());
                // A reader keeps the commit from getting through.
                let reader = f.lock();
                let tx = reader.unchecked_transaction().unwrap();
                let rows = "SELECT count(*) FROM handoffs";
                tx.query_row(rows, [], |r| r.get::<_, i64>(0)).unwrap();
                assert!(change(&f).is_err(), "{name}");
                drop(tx);
                assert!(f.store.enrolled(&f.p).unwrap());
                assert_eq!(f.store.transcripts(&f.p), name == "reset");
                assert!(before == (f.histories(), f.trails(), f.disk()), "{name}");
                // Nothing is owed either.
                catch_up(&f.store);
                f.elsewhere();
                assert_eq!(f.readable("retries"), 40, "{name}");
                assert!(f.did("retries").contains(&"make part40 ended".into()));
                change(&f).unwrap();
                assert!(!f.disk().contains("make part"), "{name}");
                assert_eq!(f.disk().contains("ask40"), name == "transcripts");
            });
        }
    });
}

// policy: history.erased, history.lifetime
#[test]
fn a_crash_after_a_reset_is_made_up_for() -> Result<()> {
    let ways: [(&str, Change); 2] = [
        ("command", |f| {
            catch_up(&f.store);
            Ok(())
        }),
        ("event", |f| {
            f.away();
            Ok(())
        }),
    ];
    for (way, next) in ways {
        for (name, _) in RESETS {
            let f = Fixture::new(true);
            f.away();
            f.long();
            match name {
                "off" => drop(f.store.commit_enrollment(&f.p, false)?),
                "reset" => {
                    f.store.mark_gap(&f.p);
                    drop(f.store.commit_enrollment(&f.p, true)?);
                }
                _ => {
                    let mut db = f.lock();
                    let tx = db.transaction()?;
                    Erase::Calls.owe(&tx, f.p.key())?;
                    tx.commit()?;
                }
            }
            assert!(f.disk().contains("make part40"), "{name}");
            next(&f)?;
            assert!(!f.disk().contains("make part"), "{way} {name}");
            assert_eq!(f.disk().contains("ask40"), name == "transcripts");
            // It is owed once, and a new task keeps what it gets.
            f.store.enroll(&f.p, true)?;
            f.submit(41, "Another goal");
            f.shell(41, "make more");
            catch_up(&f.store);
            f.elsewhere();
            assert!(f.traces().contains("make more"), "{way} {name}");
        }
    }
    Ok(())
}

// policy: history.commit, history.lifetime
#[test]
fn a_crash_after_a_commit_leaves_no_file_behind() -> Result<()> {
    for torn in [false, true] {
        let f = Fixture::new(true);
        f.long();
        assert!(f.traces().contains("make part40"));
        let mut db = f.lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut files = Files::default();
        files.delete(f.note("retries").gone(f.p.key()));
        files.prepare(&f.store);
        tx.execute("DELETE FROM handoffs", [])?;
        tx.commit()?;
        drop(db);
        if torn {
            let list = f.histories().into_iter().find(|p| is_list(p)).unwrap();
            fs::write(list, "{\"project\":")?;
        }
        f.elsewhere();
        let left = f.histories();
        assert!(
            left.iter()
                .all(|p| !fs::read_to_string(p).unwrap().contains("ask40"))
        );
        assert!(!left.iter().any(|p| is_list(p)));
        assert_eq!(f.traces().contains("make part40"), torn);
    }
    Ok(())
}

// policy: history.commit, history.joined
#[test]
fn a_crash_after_a_menu_answer_still_moves_what_it_did() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("reader", "UserPromptSubmit", 1, "The first one");
    f.tool("reader", "PostToolUse", 1, "a", "Bash", "git log");
    let rows = list(&f.store, &f.p)?;
    let draft = rows.iter().find(|r| r["task"] != "retries").unwrap();
    let draft = draft["task"].as_str().unwrap();
    let mut gone = f.note(draft).gone(f.p.key()).unwrap();
    let mut kept = f.note("retries");
    gone.into.clone_from(&kept.trail);
    kept.sessions.insert("codex:reader".into());
    let mut db = f.lock();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut files = Files::default();
    files.delete([gone]);
    files.prepare(&f.store);
    kept.save(&tx, &f.p, "retries", now())?;
    tx.execute("DELETE FROM handoffs WHERE handle=?1", [draft])?;
    tx.commit()?;
    drop(db);
    f.elsewhere();
    assert!(f.did("retries").contains(&"git log ended".into()));
    assert!(!f.histories().iter().any(|p| is_list(p)));
    Ok(())
}

/// What Brain writes down before it deletes the files of a note.
fn is_list(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "gone")
}

// policy: history.commit
#[test]
fn a_first_turn_that_was_never_committed_goes_with_the_next_event() -> Result<()> {
    let f = Fixture::new(false);
    let turn = records::Turn {
        at: now(),
        source: "codex:sender".into(),
        request: Some(gate::Excerpt::request("PLANTED").0),
        reply: None,
        end: records::Phase::Pending,
        shortened: false,
    };
    let mut note = Note {
        log: vec![turn],
        ..Note::default()
    };
    let mut files = Files::default();
    let event = (Event::Began, now(), None);
    history::record(
        (&f.store, &mut files),
        &f.p,
        &mut note,
        event,
        Default::default(),
    )?;
    assert!(f.disk().contains("PLANTED"));
    f.elsewhere();
    assert!(!f.disk().contains("PLANTED"));
    assert_eq!(f.histories().len(), 1);
    // The usual way leaves no list.
    f.elsewhere();
    assert!(!is_list(&f.histories()[0]));
    Ok(())
}

// policy: history.lifetime
#[test]
fn an_expired_task_loses_its_files_however_many_others_wait() -> Result<()> {
    type Act = fn(&Fixture) -> Result<()>;
    let acts: [Act; 3] = [
        |f| checkpoint(&f.store, &f.p, f.done(), None).map(drop),
        |f| {
            let edit = Save {
                status: "active".into(),
                next_step: Some("Go on".into()),
                evidence: None,
                ..f.done()
            };
            checkpoint(&f.store, &f.p, edit, None).map(drop)
        },
        |f| {
            f.submit(9, "Back again");
            Ok(())
        },
    ];
    for act in acts {
        let f = Fixture::new(true);
        for i in 0..40 {
            f.event(
                &format!("s{i}"),
                "UserPromptSubmit",
                1,
                &format!("Filler {i}"),
            );
        }
        f.submit(1, "PLANTEDASK");
        f.shell(1, "make PLANTEDRUN");
        f.save(0, f.get("sender")["turn"].as_str())?;
        f.event("sender", "Stop", 1, "PLANTEDTELL");
        f.age(8)?;
        act(&f)?;
        let planted = |files: Vec<PathBuf>| {
            files
                .iter()
                .any(|p| fs::read_to_string(p).unwrap().contains("PLANTED"))
        };
        assert!(!planted(f.histories()) && !planted(f.trails()));
    }
    Ok(())
}

// policy: history.lifetime
#[test]
fn the_older_half_of_a_live_task_stays() -> Result<()> {
    let f = Fixture::new(false);
    let long = "\"".repeat(policy::REQUEST_LIMIT);
    for turn in 1..=60 {
        f.submit(turn, &format!("ask{turn} {long}"));
        f.event("sender", "Stop", turn, &long);
    }
    let (task, count) = (f.draft(), f.histories().len());
    assert_eq!(count, 2);
    let stray = f
        .histories()
        .into_iter()
        .find(|p| !p.to_str().unwrap().ends_with(".old"));
    let stray = PathBuf::from(format!("{}.AbC123", stray.unwrap().display()));
    fs::write(&stray, "left by a crash")?;
    for path in f.histories() {
        older_than_a_week(&path);
    }
    f.elsewhere();
    assert_eq!(f.readable(&task), 60);
    assert!(!stray.exists());
    // It was looked up once and not again with every event.
    let changed = |path: &Path| {
        path.metadata()
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap()
    };
    let current = f
        .histories()
        .into_iter()
        .filter(|p| !p.to_str().unwrap().ends_with(".old"));
    for path in current {
        assert!(changed(&path) < Duration::from_secs(3600));
    }
    // Without its note it goes.
    f.lock()
        .execute("DELETE FROM handoffs WHERE handle=?1", [&task])?;
    for path in f.histories() {
        older_than_a_week(&path);
    }
    f.elsewhere();
    assert!(
        f.histories()
            .iter()
            .all(|p| !fs::read_to_string(p).unwrap().contains("ask60"))
    );
    Ok(())
}

// policy: history.fallback
#[test]
fn numbers_that_were_never_committed_hide_no_later_turn() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    let id = f.note("retries").trail.unwrap();
    let path = f.store.history_of(f.p.key(), &id);
    let long = "\"".repeat(policy::REQUEST_LIMIT);
    let size = || path.metadata().unwrap().len();
    let half = policy::HISTORY_LIMIT as u64 / 2;
    let mut turn = 1;
    while size() < half - 14_000 {
        turn += 1;
        f.submit(turn, &long);
        f.event("sender", "Stop", turn, "Fine");
    }
    f.event("other", "UserPromptSubmit", 1, "Something else");
    f.event("reader", "SessionStart", 0, "");
    let reference = f.offer("reader");
    let menu = open(&f.store, &f.p, &reference, Some("codex:reader"))?.unwrap();
    for turn in 2..=5 {
        f.event("reader", "UserPromptSubmit", turn, &format!("Stale {turn}"));
        f.event("reader", "Stop", turn, "Stale");
    }
    // Brain is killed before the commit of the answer to the menu.
    let journal = fs::read(&f.store.path)?;
    let options = menu["options"].as_array().unwrap();
    let pick = options.iter().find(|o| o["task"] == "retries").unwrap();
    let words = shell_words::split(pick["open"].as_str().unwrap())?;
    let reference = words.iter().find(|w| w.starts_with("h.")).unwrap();
    open(&f.store, &f.p, reference, Some("codex:reader"))?.unwrap();
    fs::write(&f.store.path, journal)?;
    assert!(fs::read_to_string(&path)?.contains("Stale 5"));

    let next = turn + 1;
    f.submit(next, &format!("REAL {long}"));
    f.event("sender", "Stop", next, &format!("REAL REPLY {long}"));
    assert!(older(&path).exists(), "{}", size());
    for turn in next + 1..=next + 8 {
        f.submit(turn, &format!("ask{turn} {long}"));
        f.event("sender", "Stop", turn, "Fine");
    }
    let seen = &f.turn("retries", usize::from(next))[0];
    assert!(seen["request"].as_str().unwrap().starts_with("REAL "));
    assert!(seen["reply"].as_str().unwrap().starts_with("REAL REPLY"));
    assert_eq!(f.readable("retries"), usize::from(next) + 8);
    Ok(())
}

fn older(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.old", path.display()))
}

// policy: history.fallback
#[test]
fn a_reply_that_was_never_committed_is_not_shown() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "The goal");
    f.event("sender", "Stop", 1, "Fine");
    f.submit(2, "The question");
    let journal = fs::read(&f.store.path)?;
    f.event("sender", "Stop", 2, "UNCOMMITTED");
    fs::write(&f.store.path, journal)?;
    for turn in 3..=14 {
        f.submit(turn, &"w".repeat(policy::REQUEST_LIMIT));
        f.event("sender", "Stop", turn, "Fine");
    }
    let seen = &f.turn(&f.draft(), 2)[0];
    assert_eq!(
        (&seen["end"], &seen["reply"]),
        (&json!("pending"), &Value::Null)
    );
    Ok(())
}

// policy: history.numbers
#[test]
fn the_first_turn_that_is_left_keeps_its_number() -> Result<()> {
    let f = Fixture::new(true);
    f.save(0, None)?;
    // This session was only asked to continue, so its turn has no request.
    f.open("reader");
    f.event("reader", "Stop", 1, "Went on");
    for turn in 2..=16 {
        f.event(
            "reader",
            "UserPromptSubmit",
            turn,
            &format!("ask{turn} {}", "w".repeat(4000)),
        );
        f.event("reader", "Stop", turn, &"r".repeat(1900));
    }
    let start = |n: usize| {
        let turn = &f.turn("retries", n)[0];
        turn["request"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(5)
            .collect::<String>()
    };
    assert_eq!(start(2), "ask2 ");
    // Brain 0.5.0 drops the number, but the file still has it.
    let journal = fs::read(&f.store.path)?;
    f.lock()
        .execute("UPDATE handoffs SET data=json_remove(data,'$.first')", [])?;
    assert_eq!(start(2), "ask2 ");
    assert_eq!(f.turn("retries", 1)[0]["reply"], "Went on");
    fs::write(&f.store.path, journal)?;
    fs::remove_file(f.history())?;
    assert_eq!(f.note("retries").numbered().next().unwrap().0, 2);
    assert_eq!(start(2), "ask2 ");
    assert_eq!(f.turn("retries", 1)[0]["type"], "dropped");
    f.event("reader", "UserPromptSubmit", 17, "Next");
    assert_eq!((start(2), start(17)), ("ask2 ".into(), "Next".into()));
    Ok(())
}

// policy: history.limit
#[test]
fn a_rotation_repeats_what_an_open_turn_needs() -> Result<()> {
    let f = Fixture::new(true);
    f.save(0, None)?;
    f.open("reader");
    let stop = |turn: usize, again: bool| {
        let e = json!({"hook_event_name":"Stop","cwd":f.p.cwd,"session_id":"reader",
            "turn_id":format!("t{turn}"),"stop_hook_active":again,
            "last_assistant_message":format!("{turn} {}", "\"".repeat(2000))});
        hook(&f.store, "codex", e.to_string().as_bytes());
    };
    // Turns without a request. When one began follows from the one before.
    let mut rotated = 0;
    for turn in 1..=70usize {
        if turn > 1 {
            f.event("reader", "UserPromptSubmit", turn as u8, "continue");
        }
        let run = format!("make {turn}");
        for name in ["PreToolUse", "PostToolUse"] {
            f.tool("reader", name, turn as u8, &run, "Bash", &run);
        }
        let old = f.histories().len();
        stop(turn, false);
        if f.histories().len() > old && turn > 1 {
            rotated = turn;
        }
        // Another hook sent the agent back to work.
        stop(turn, true);
    }
    assert!(rotated > 0);
    fs::remove_file(&f.trails()[0])?;
    for n in 1..=70 {
        let seen = &f.turn("retries", n)[0];
        assert_eq!(
            seen["did"]["last"][0]["command"],
            format!("make {n}"),
            "{rotated}"
        );
    }
    Ok(())
}

// policy: history.limit
#[test]
fn a_file_that_cannot_be_replaced_stops_growing() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "The goal");
    let path = f.history();
    fs::create_dir(older(&path))?;
    let mut text = fs::read(&path)?;
    text.resize(policy::HISTORY_LIMIT, b'\n');
    fs::write(&path, text)?;
    f.event("sender", "Stop", 1, "Fine");
    f.submit(2, "More");
    assert_eq!(path.metadata()?.len(), policy::HISTORY_LIMIT as u64);
    assert!(!f.store.gap(&f.p));
    Ok(())
}

// policy: history.lifetime, history.fallback
#[test]
fn a_directory_in_the_way_stops_no_command() -> Result<()> {
    for old in [false, true] {
        let f = Fixture::new(false);
        f.store.allow_transcripts(&f.p, true)?;
        f.submit(1, "The goal");
        let file = f.history();
        let path = if old {
            older(&file)
        } else {
            fs::remove_file(&file)?;
            file
        };
        fs::create_dir(&path)?;
        f.event("sender", "Stop", 1, "Fine");
        f.store.allow_transcripts(&f.p, false)?;
        f.store.enroll(&f.p, false)?;
        assert!(!f.store.enrolled(&f.p)?);
        assert_eq!(f.histories(), [path]);
    }
    Ok(())
}

// policy: history.digest
#[test]
fn a_summary_never_exceeds_its_limit() {
    let f = Fixture::new(false);
    for turn in 1..=60u8 {
        f.submit(turn, "Go");
        let width = usize::from(turn);
        let names: Vec<_> = (0..8)
            .map(|i| format!("src/{i}{}", "n".repeat(90 + width)))
            .collect();
        f.edit(turn, &names.iter().map(|n| &**n).collect::<Vec<_>>());
        for i in 0..14 {
            f.shell(turn, &format!("make {i} {}", "c".repeat(120 + width)));
        }
        f.event("sender", "Stop", turn, "Went");
    }
    let text = fs::read_to_string(f.history()).unwrap();
    let lines = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    let all: Vec<_> = lines
        .map(|l| l["end"]["did"].clone())
        .filter(Value::is_object)
        .collect();
    assert_eq!(all.len(), 60);
    let sizes: Vec<_> = all.iter().map(|did| did.to_string().len()).collect();
    let most = *sizes.iter().max().unwrap();
    assert!(
        (policy::TURN_DIGEST_LIMIT - 40..=policy::TURN_DIGEST_LIMIT).contains(&most),
        "{most}"
    );
    assert!(all.iter().all(|did| did["shortened"] == true));

    // Names alone can be more than their half.
    let f = Fixture::new(false);
    f.submit(1, "Go");
    let names: Vec<_> = (0..8)
        .map(|i| format!("src/{i}{}", "n".repeat(180)))
        .collect();
    f.edit(1, &names.iter().map(|n| &**n).collect::<Vec<_>>());
    f.event("sender", "Stop", 1, "Went");
    f.submit(2, "Next");
    let text = fs::read_to_string(f.history()).unwrap();
    let end = text.lines().find(|l| l.contains(r#""end":{"#)).unwrap();
    let did = &serde_json::from_str::<Value>(end).unwrap()["end"]["did"];
    assert!(did["files_more"].as_u64().unwrap() > 0);
    assert_eq!(did["shortened"], true);
}

// policy: history.digest
#[test]
fn a_call_that_was_written_after_the_end_counts() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "Go");
    f.shell(1, "make one");
    f.tool("sender", "PreToolUse", 1, "slow", "Bash", "make slow");
    f.event("sender", "Stop", 1, "Went");
    let kept = fs::read_to_string(f.history())?;
    assert!(kept.contains("make slow"));
    // Its hook saw the end of the call before the turn ended, but came later.
    let trail = &f.trails()[0];
    let text = fs::read_to_string(trail)?;
    let late = text.lines().rfind(|l| l.contains("make one")).unwrap();
    let late = late.replace("make one", "make late");
    let mut late: Value = serde_json::from_str(&late)?;
    late["id"] = json!("other");
    fs::write(trail, format!("{text}\n{late}\n"))?;
    let task = f.draft();
    let hit = f.search(&task, "make late");
    assert_eq!(hit["hits"][0]["turn"], 1);
    for i in 2..=20 {
        f.submit(i, &"w".repeat(policy::REQUEST_LIMIT));
        f.event("sender", "Stop", i, "Fine");
    }
    let pages = f.outline(&task, Form::Json);
    assert_eq!(entries(&pages[0])[0]["commands"], 3);
    Ok(())
}

// policy: history.transcripts, history.killed
#[test]
fn turning_transcripts_off_erases_the_summary_of_a_killed_turn() -> Result<()> {
    let f = Fixture::new(false);
    f.store.allow_transcripts(&f.p, true)?;
    f.submit(1, "Go");
    f.shell(1, "less PLANTED");
    f.submit(2, "Again");
    assert!(fs::read_to_string(f.history())?.contains("PLANTED"));
    f.store.allow_transcripts(&f.p, false)?;
    assert!(!f.disk().contains("PLANTED"));
    Ok(())
}

// policy: outline.pages, outline.commands
#[test]
fn many_sessions_that_never_reported_back_can_be_read() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    for i in 0..100 {
        let id = format!("{i:03}{}", "s".repeat(100));
        f.open(&id);
        for k in 0..6 {
            let run = format!("make {i} {k} {}", "\"".repeat(200));
            f.tool(&id, "PostToolUse", 1, &run, "Bash", &run);
        }
    }
    for form in FORMS {
        let pages = f.outline("retries", form);
        let all: Vec<_> = pages.iter().flat_map(entries).collect();
        let tools = named(&all, "tools");
        let commands: u64 = tools.iter().map(|t| t["commands"].as_u64().unwrap()).sum();
        assert_eq!((tools.len(), commands), (100, 600));
        assert!(tools.iter().all(|t| t["read"].is_string()));
        let sources = pages
            .iter()
            .flat_map(|p| p["sources"].as_object().unwrap().keys());
        assert_eq!(
            sources.collect::<std::collections::BTreeSet<_>>().len(),
            101
        );
    }
    assert_eq!(named(&f.pages("retries", "1"), "tool").len(), 600);
    Ok(())
}

// policy: outline.pages
#[test]
fn a_cut_read_says_so_when_no_command_can_be_printed() -> Result<()> {
    let mut f = Fixture::new(false);
    let odd = f._dir.path().join("we`ird");
    fs::create_dir(&odd)?;
    f.store = Store::resolve(odd.join("db").to_str())?;
    f.store.enroll(&f.p, true)?;
    for turn in 1..=39 {
        f.submit(turn, &format!("ask{turn} {}", "q".repeat(3000)));
        f.event("sender", "Stop", turn, &"r".repeat(2000));
    }
    let task = f.draft();
    for form in FORMS {
        for wanted in [
            Past::Timeline(None),
            Past::Turns(Range::parse("1-39")?),
            Past::Search("ask", None),
        ] {
            let mut page = past(&f.store, &f.p, &task, &wanted, form)?;
            assert!(page.get("rest").is_none());
            if let Past::Timeline(_) = wanted {
                assert!(
                    ["full", "search", "pages"]
                        .iter()
                        .all(|key| page.get(key).is_none())
                );
            }
            let mut last = 0;
            loop {
                let list = if page["hits"].is_array() {
                    &page["hits"]
                } else {
                    &page["timeline"]
                };
                for entry in list.as_array().unwrap() {
                    assert_eq!(entry["turn"], last + 1);
                    last += 1;
                }
                let Some(rest) = page["rest_turns"].as_str() else {
                    break;
                };
                if form == Form::Text {
                    assert!(
                        form.print(&page)
                            .contains(&format!("Not shown: turns {rest}"))
                    );
                }
                let range = Range::parse(rest)?;
                let next = match wanted {
                    Past::Timeline(_) => Past::Timeline(Some(range)),
                    Past::Turns(_) => Past::Turns(range),
                    Past::Search(text, _) => Past::Search(text, Some(range)),
                };
                page = past(&f.store, &f.p, &task, &next, form)?;
            }
            assert_eq!(last, 39, "{form:?}");
        }
    }
    Ok(())
}

// policy: trail.silent
#[test]
fn a_pipe_in_place_of_a_trail_blocks_nothing() {
    let f = Fixture::new(false);
    f.submit(1, "Go");
    let trail = f.trails().remove(0);
    fs::remove_file(&trail).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&trail).status();
    assert!(made.unwrap().success());
    // A blocked open ends when somebody opens the other side.
    let path = trail.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(5));
        let _ = fs::OpenOptions::new().read(true).write(true).open(path);
    });
    let start = std::time::Instant::now();
    f.event("sender", "Stop", 1, "Went");
    f.timeline();
    assert!(start.elapsed() < Duration::from_secs(4));
}

// policy: history.time
#[test]
fn a_read_takes_time_in_proportion_to_the_history() -> Result<()> {
    let build = |turns: usize| -> Result<Fixture> {
        let f = Fixture::new(true);
        f.first();
        f.event("sender", "Stop", 1, "Ready");
        let began = f.note("retries").log[0].at;
        // As if hooks had written them, in the seconds before the first one.
        let mut lines = String::new();
        for n in 2..turns {
            let at = began + n as i64;
            let source = format!("codex:w{}", n % 12);
            lines += &format!(
                "{}\n",
                json!({"start":{"n":n,"at":at,"source":source,"request":format!("ask {n}")}})
            );
        }
        let path = f.history();
        fs::write(&path, fs::read_to_string(&path)? + &lines)?;
        f.lock().execute(
            "UPDATE handoffs SET data=json_set(data,'$.dropped',?1)",
            [turns as i64 - 2],
        )?;
        for i in 0..12 {
            let id = format!("w{i}");
            f.open(&id);
            let sets = turns / 800;
            for k in 0..sets {
                let names: Vec<_> = (0..6).map(|n| format!("src/{i}/{k}/{n}.rs")).collect();
                let patch: String = names
                    .iter()
                    .map(|n| format!("*** Update File: {n}\n"))
                    .collect();
                f.tool(
                    &id,
                    "PostToolUse",
                    1,
                    &format!("e{k}"),
                    "apply_patch",
                    &patch,
                );
            }
        }
        for revision in 1..(turns / 40) as i64 {
            f.save(revision, None)?;
        }
        assert!(f.readable("retries") >= turns - 2);
        Ok(f)
    };
    let read = |f: &Fixture| {
        let start = std::time::Instant::now();
        f.past("retries", Past::Timeline(None));
        f.search("retries", "nothing");
        f.past("retries", Past::Turns(Range::parse("1").unwrap()));
        start.elapsed()
    };
    let (small, large) = (build(800)?, build(8000)?);
    let (mut few, mut many) = (Duration::MAX, Duration::MAX);
    // Ten times as much. If every turn looked at all others it were a hundred.
    // Other tests take processor time, so one good measurement is enough.
    for _ in 0..12 {
        (few, many) = (few.min(read(&small)), many.min(read(&large)));
        if many < few * 30 {
            return Ok(());
        }
    }
    panic!("{few:?} {many:?}");
}

// policy: history.older-notes
#[test]
fn the_turns_of_an_older_note_start_the_history() -> Result<()> {
    let f = Fixture::new(false);
    let long = "o".repeat(policy::REQUEST_LIMIT);
    for turn in 1..=20 {
        f.submit(turn, &format!("ask{turn} {long}"));
        f.event("sender", "Stop", turn, "Fine");
    }
    let task = f.draft();
    // Brain 0.5.0 had no file, and dropped what the note had no room for.
    fs::remove_file(f.history())?;
    let dropped = f.note(&task).dropped as u64;
    assert!(dropped > 5);
    let before = timeline(&f.store, &f.p, &task)?;
    assert_eq!(before["dropped"], dropped);
    for turn in 21..=30 {
        f.submit(turn, &format!("ask{turn} {long}"));
        f.event("sender", "Stop", turn, "Fine");
    }
    let turns = named(&f.pages(&task, "1-30"), "turn");
    let numbers: Vec<_> = turns.iter().map(|t| t["turn"].as_u64().unwrap()).collect();
    let kept = std::iter::once(1).chain(dropped + 2..=30);
    assert_eq!(numbers, kept.collect::<Vec<_>>());
    for t in &turns {
        let n = &t["turn"];
        assert!(
            t["request"]
                .as_str()
                .unwrap()
                .starts_with(&format!("ask{n} "))
        );
    }
    assert_eq!(timeline(&f.store, &f.p, &task)?["dropped"], dropped);
    Ok(())
}

// policy: outline.exact
#[test]
fn a_short_timeline_is_shown_as_it_is() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.shell(1, "make");
    f.event("sender", "Stop", 1, "Saved");
    let read = timeline(&f.store, &f.p, "retries")?;
    assert!(read.get("outline").is_none());
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let all = entries(&read);
    assert_eq!(all.len(), 3);
    for (kind, expected) in [
        ("turn", "type at source request reply end shortened turn"),
        (
            "checkpoint",
            "type at revision status progress evidence source",
        ),
        ("tool", "type at source tool command phase exit"),
    ] {
        assert_eq!(keys(&named(&all, kind)[0]).join(" "), expected);
    }
    // One long reply more and it does not fit.
    let long = "\"".repeat(policy::REQUEST_LIMIT / 4);
    let mut largest = 0;
    let mut exact = Vec::new();
    for turn in 2..=20 {
        let fits = timeline(&f.store, &f.p, "retries")?;
        let whole = fits.get("outline").is_none();
        let raw = f.pages("retries", "0-99");
        assert!(!whole || named(&raw, "turn").len() == named(&entries(&fits), "turn").len());
        assert!(printed(&fits) <= policy::TIMELINE_LIMIT);
        if whole {
            largest = printed(&fits);
        }
        exact.push(whole);
        f.submit(turn, &long);
    }
    assert!(exact[1] && !exact[18] && exact.is_sorted_by(|a, b| a >= b));
    // It goes on as long as there is room for one more.
    assert!(
        largest > policy::TIMELINE_LIMIT - 3 * policy::KIB,
        "{largest}"
    );
    Ok(())
}

// policy: history.text, history.file
#[test]
fn a_history_has_the_filtered_text_and_is_private() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new(false);
    f.submit(1, "Use API_KEY=sk-live-0123456789abcdef to log in");
    // A turn is on file as soon as it begins.
    let text = fs::read_to_string(f.history())?;
    assert!(text.contains(r#"{"start":{"n":1,"#) && !text.contains(r#""end""#));
    f.event("sender", "Stop", 1, "PASSWORD=hunter2hunter2 worked");
    f.submit(2, &"w".repeat(3 * policy::REQUEST_LIMIT));
    f.event("sender", "Interrupt", 2, "");
    let path = f.history();
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
    let text = fs::read_to_string(&path)?;
    assert!(!text.contains("0123456789abcdef") && !text.contains("hunter2"));
    assert_eq!(text.matches(policy::OMITTED).count(), 2);
    assert!(!text.contains(&"w".repeat(policy::REQUEST_LIMIT + 1)));
    // The file and the journal say the same, one line for each start and end.
    let lines: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let kinds: Vec<_> = lines
        .iter()
        .flat_map(|l| l.as_object().unwrap().keys())
        .collect();
    assert_eq!(kinds, ["start", "end", "start", "end"]);
    let note = f.note(&f.draft());
    for (i, turn) in note.log.iter().enumerate() {
        assert_eq!(lines[2 * i]["start"]["request"], json!(turn.request));
        assert_eq!(lines[2 * i + 1]["end"]["reply"], json!(turn.reply));
        assert_eq!(lines[2 * i + 1]["end"]["end"], json!(turn.end));
    }
    Ok(())
}

/// Two writers take turns on the lock while a reader without it sees the files
/// rotate.
// policy: history.file, history.limit
#[test]
fn a_reader_misses_no_turn_while_others_write() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "The goal");
    let task = f.draft();
    let long = "\"".repeat(policy::REQUEST_LIMIT);
    let connect = || {
        let db = f.store.init().unwrap();
        db.busy_timeout(std::time::Duration::from_secs(30)).unwrap();
        db
    };
    let write = |id: &str| -> Result<()> {
        let mut db = connect();
        for i in 0..40 {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut note = Note::read(&tx, &f.p, &task, now())?.unwrap();
            note.log.push(records::Turn {
                at: now(),
                source: format!("codex:{id}"),
                request: Some(gate::Excerpt::request(&format!("{id}{i} {long}")).0),
                reply: None,
                end: records::Phase::Pending,
                shortened: false,
            });
            let event = (Event::Began, now(), None);
            history::record(
                (&f.store, &mut Files::default()),
                &f.p,
                &mut note,
                event,
                Default::default(),
            )?;
            note.save(&tx, &f.p, &task, now())?;
            tx.commit()?;
        }
        Ok(())
    };
    let look = || {
        // A note from the next moment would not be on record yet.
        let time = now() + 1000;
        let note = Note::read(&connect(), &f.p, &task, time).unwrap().unwrap();
        let turns = history::turns(&f.store, &f.p, &note);
        let numbers: Vec<_> = turns.iter().map(|t| t.n).collect();
        assert_eq!(numbers, (1..=note.turns()).collect::<Vec<_>>());
        turns.len()
    };
    thread::scope(|scope| {
        let writers = ["a", "b"].map(|id| scope.spawn(move || write(id).unwrap()));
        while writers.iter().any(|w| !w.is_finished()) {
            look();
        }
    });
    assert_eq!(look(), 81);
    assert_eq!(f.histories().len(), 2);
    Ok(())
}

impl Fixture {
    fn missing(&self, task: &str, range: Option<&str>) -> String {
        let range = range.map(|r| Range::parse(r).unwrap());
        let found = self.past(task, Past::Search("no such text", range));
        assert_eq!(found["hits"], json!([]));
        found["not_searched"].as_str().unwrap().to_owned()
    }
    /// So many calls that the trail has none of the earlier ones any more.
    fn bury(&self, turn: u8) {
        self.submit(turn, "Go on");
        for i in 0..400 {
            self.shell(turn, &format!("echo {turn} {i} {}", "x".repeat(100)));
        }
        self.event("sender", "Stop", turn, "Went on");
    }
}

// policy: search.missing
#[test]
fn a_search_says_which_commands_and_names_it_has_only_in_part() {
    const PARTIAL: &str = " Commands or file names of 1 turn are cut or left out.";
    let long = format!("run {} needle", "--env A=1 ".repeat(40));
    let name = format!("src/{}needle.py", "n".repeat(policy::FILE_NAME_LIMIT));
    type Act<'a> = &'a dyn Fn(&Fixture, u8);
    let cases: [(&str, Act); 4] = [
        ("cut", &|f, turn| f.shell(turn, &long)),
        ("secret", &|f, turn| {
            f.shell(turn, "curl --password abc https://needle/x")
        }),
        ("long name", &|f, turn| f.edit(turn, &[&name])),
        ("outside", &|f, turn| {
            f.edit(turn, &["/elsewhere/needle.py"])
        }),
    ];
    for (case, act) in cases {
        let f = Fixture::new(false);
        f.submit(1, "Go");
        f.shell(1, "make");
        f.edit(1, &["src/a.py"]);
        f.event("sender", "Stop", 1, "Went");
        let task = f.draft();
        assert_eq!(f.missing(&task, None), "Checkpoints are not searched.");
        f.submit(2, "Go");
        act(&f, 2);
        f.event("sender", "Stop", 2, "Went");
        assert_eq!(f.search(&task, "needle")["hits"], json!([]), "{case}");
        assert!(f.missing(&task, None).ends_with(PARTIAL), "{case}");
        assert!(!f.missing(&task, Some("1")).contains("cut or left"));
        // The summary says so as well when the entries are gone.
        (3..=6).for_each(|turn| f.bury(turn));
        assert!(named(&f.turn(&task, 2), "tool").is_empty());
        assert!(f.missing(&task, Some("2")).ends_with(PARTIAL), "{case}");
    }
    // A call in no turn on record counts for the turn before it.
    let patch = "*** Begin Patch\n*** Update File: /elsewhere/x.py\n-a\n*** End Patch";
    for (tool, input) in [
        ("Bash", &*long),
        ("Bash", "curl --password abc https://needle/x"),
        ("apply_patch", patch),
    ] {
        let f = Fixture::new(true);
        f.first();
        f.event("sender", "Stop", 1, "Went");
        f.open("reader");
        f.tool("reader", "PostToolUse", 1, "a", tool, input);
        assert!(f.missing("retries", None).ends_with(PARTIAL), "{input}");
    }
    // The summary has no room for the first command, but its entry is there.
    let f = Fixture::new(false);
    f.submit(1, "Go");
    f.shell(1, &long);
    (0..14).for_each(|i| f.shell(1, &format!("ls {i} {}", "d".repeat(200))));
    assert!(f.missing(&f.draft(), None).ends_with(PARTIAL));
}

// policy: outline.words
#[test]
fn a_text_that_is_hardly_too_long_stays_whole() {
    let f = Fixture::new(false);
    for turn in 1..=40 {
        let more = usize::from(turn % 2);
        f.submit(turn, &"q".repeat(1024 + more));
        f.event("sender", "Stop", turn, &"r".repeat(344 + more));
    }
    let pages = f.outline(&f.draft(), Form::Json);
    for t in pages.iter().flat_map(entries) {
        for key in ["request", "reply"] {
            let cut = t[key].as_str().unwrap().contains(" characters …] ");
            assert_eq!(cut, t["turn"].as_u64().unwrap() % 2 == 1, "{key} {t}");
        }
    }
}

// policy: search.missing, outline.words
#[test]
fn a_summary_that_is_too_short_for_either_reason_counts() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "Start");
    f.event("sender", "Stop", 1, "Started");
    // The same command over and over needs little room, but its entries go.
    f.submit(2, "Try");
    for i in 0..800 {
        let call = format!("call {i}");
        f.tool("sender", "PostToolUse", 2, &call, "Bash", "make one");
    }
    f.event("sender", "Stop", 2, "Tried");
    // These are all on record when the turn ends, and too long to sum up.
    f.submit(3, "Look");
    (0..14).for_each(|i| f.shell(3, &format!("ls {i} {}", "d".repeat(200))));
    f.event("sender", "Stop", 3, "Looked");
    (4..=7).for_each(|turn| f.bury(turn));
    let task = f.draft();
    for (turn, key, other) in [
        ("2", "incomplete", "shortened"),
        ("3", "shortened", "incomplete"),
    ] {
        let did = &f.pages(&task, turn)[0]["did"];
        assert!(did[key] == true && did[other].is_null(), "{turn} {did}");
        let note = f.missing(&task, Some(turn));
        assert!(note.contains("Some commands or files of 1 turn are not on record."));
    }
    let short = f.past(&task, Past::Timeline(Some(Range::parse("2-3")?)));
    let marks: Vec<_> = entries(&short)
        .iter()
        .map(|t| t["incomplete"] == true)
        .collect();
    assert_eq!(marks, [true, false]);
    Ok(())
}

// policy: outline.commands
#[test]
fn an_entry_that_leaves_out_part_of_a_command_or_name_says_where_it_is() {
    let f = Fixture::new(false);
    let send = |event: &str, turn: u8, more: Value| {
        let mut e = json!({"hook_event_name":event,"cwd":f.p.cwd,"session_id":"s","source":"startup",
            "prompt_id":format!("t{turn}"),"prompt":"Go","last_assistant_message":"Went"});
        let more = more.as_object().unwrap().clone();
        e.as_object_mut().unwrap().extend(more);
        let bytes = e.to_string();
        if event.contains("ToolUse") {
            record(&f.store, "claude", bytes.as_bytes());
        } else {
            hook(&f.store, "claude", bytes.as_bytes());
        }
    };
    let names = |n: usize| {
        let all = (0..n).map(move |i| format!("src/{i}{}", "n".repeat(90)));
        all.map(|name| ("Edit", json!({"file_path":name})))
            .collect::<Vec<_>>()
    };
    let run = |n: usize| vec![("Bash", json!({"command":format!("make {}", "x".repeat(n))}))];
    send("SessionStart", 0, json!({}));
    for (turn, (calls, more)) in [
        (run(100), false),
        (run(200), true),
        (names(2), false),
        (names(7), true),
    ]
    .into_iter()
    .enumerate()
    {
        let turn = turn as u8 + 1;
        std::thread::sleep(Duration::from_millis(2));
        send("UserPromptSubmit", turn, json!({}));
        for (i, (tool, input)) in calls.iter().enumerate() {
            let failed = *tool == "Bash";
            let event = if failed {
                "PostToolUseFailure"
            } else {
                "PostToolUse"
            };
            let error = failed.then_some("Exit code 2");
            send(
                event,
                turn,
                json!({"tool_name":tool,"tool_use_id":format!("{turn} {i}"),
                "tool_input":input,"error":error}),
            );
        }
        send("Stop", turn, json!({}));
        let task = f.get_as("claude:s")["task"].as_str().unwrap().to_owned();
        let range = Range::parse(&turn.to_string()).unwrap();
        let entry = &entries(&f.past(&task, Past::Timeline(Some(range))))[0];
        assert_eq!(entry["read"].is_string(), more, "{turn} {entry}");
    }
}

// policy: search.scope
#[test]
fn a_search_ignores_case_and_the_kind_of_quotes() {
    let f = Fixture::new(true);
    f.event("sender", "SessionStart", 0, "");
    f.save(0, None).unwrap();
    f.open("reader");
    f.tool("reader", "PostToolUse", 1, "a", "Bash", "make early");
    f.submit(1, "Der Titel ist «ΟΔΟΣ ΜΑΣ» und Café");
    f.event("sender", "Stop", 1, "Fine");
    for text in ["οδος μας", "ΟΔΟΣ", "\"οδοσ", "μας\" UND", "»οδος", "CAFÉ"]
    {
        assert_eq!(f.search("retries", text)["hits"][0]["turn"], 1, "{text}");
    }
    assert_eq!(f.search("retries", "Cafe\u{301}")["hits"], json!([]));
    // What was done before the first turn is found once.
    let found = f.search("retries", "make early");
    assert_eq!(found["hits"].as_array().unwrap().len(), 1);
    assert_eq!(
        (&found["hits"][0]["turn"], &found["hits"][0]["places"]),
        (&json!(0), &json!(1))
    );
}

// policy: timeline.not-shown, lookup.truncated
#[test]
fn a_hint_never_costs_the_next_step() -> Result<()> {
    let open = |size: usize, turns: u8| {
        let f = Fixture::new(true);
        f.submit(1, &"g".repeat(size));
        f.event("sender", "Stop", 1, "Fine");
        for turn in 2..turns {
            f.submit(turn, "More");
            f.event("sender", "Stop", turn, "Fine");
        }
        f.submit(turns, &"h".repeat(4096 - 100));
        f.edit(turns, &["input"]);
        f.save(0, f.get("sender")["turn"].as_str())?;
        f.event("sender", "Stop", turns, "Fine");
        let mut seen = f.open("reader");
        assert!(seen.to_string().len() < policy::LOOKUP_LIMIT);
        assert_eq!(seen["turns"], turns);
        assert!(seen["history"].is_string());
        for key in ["turn", "turns", "history"] {
            seen.as_object_mut().unwrap().remove(key);
        }
        anyhow::Ok(seen)
    };
    let mut forms = Vec::new();
    for size in (3000..=3900).step_by(12) {
        let (mut plain, mut more) = (open(size, 2)?, open(size, 4)?);
        let hint = |v: &mut Value| v.as_object_mut().unwrap().remove("not_shown");
        let said = hint(&mut more).map_or(0, |s| s.as_str().unwrap().len());
        // A record that had to give up a request says that.
        assert_eq!(hint(&mut plain).is_some(), plain["truncated"] == true);
        assert_eq!(more, plain, "{size}");
        forms.push((plain["next_step"].is_string(), said));
    }
    forms.dedup();
    let steps: Vec<_> = forms
        .iter()
        .filter(|(step, _)| *step)
        .map(|(_, n)| *n)
        .collect();
    assert_eq!(steps.len(), 4, "{forms:?}");
    assert!(steps.is_sorted_by(|a, b| a > b) && steps[3] == 0);
    assert!(!forms.last().unwrap().0);
    Ok(())
}

// policy: timeline.not-shown, outline.pages
#[test]
fn every_format_prints_the_marks_of_a_record() -> Result<()> {
    let f = Fixture::new(true);
    let file = |i: usize| format!("{i}{}", format!("/{}", "🦀".repeat(58)).repeat(4));
    let names: Vec<_> = (0..8).map(file).collect();
    for turn in 1..=20 {
        f.submit(turn, &format!("Ask {turn} {}", "w".repeat(2000)));
        f.event("sender", "Stop", turn, &"r".repeat(2000));
    }
    f.edit(20, &names.iter().map(|n| &**n).collect::<Vec<_>>());
    let edit = Save {
        task: "crabs".into(),
        goal: Some("🦀".repeat(policy::GOAL_LIMIT)),
        progress: "🦀".repeat(policy::PROGRESS_LIMIT),
        next_step: Some("Deploy".into()),
        ..Save::default()
    };
    let turn = f.get("sender")["turn"].as_str().map(str::to_owned);
    checkpoint(&f.store, &f.p, edit, turn.as_deref())?;
    let record = f.look("crabs");
    assert!(record["files_edited"].is_array());
    for form in [Form::Text, Form::Markdown] {
        let text = form.print(&record);
        for key in ["not_shown", "history"] {
            assert!(
                text.contains(record[key].as_str().unwrap()),
                "{form:?} {key}"
            );
        }
        assert!(!text.contains("Lists left out"));
        let own = f.get("sender");
        let token = own["turn"].as_str().unwrap();
        assert_eq!(form.print(&own).contains(token), form == Form::Text);
    }
    for form in FORMS {
        let page = &f.outline("crabs", form)[0];
        assert_eq!(page["truncated"], true);
        assert!(page.get("files_edited").is_none());
        // The latest request is cut like in its own entry, and says so.
        assert_eq!(page["latest_request_cut"], true);
        assert_eq!(
            form.print(page).contains("Lists left out"),
            form != Form::Json
        );
        for command in page["pages"].as_array().unwrap() {
            assert!(form.print(page).contains(command.as_str().unwrap()));
        }
    }
    Ok(())
}

// policy: outline.pages, outline.checkpoints
#[test]
fn the_listed_pages_show_every_entry_once() -> Result<()> {
    let within = [600, 650, 700].map(listed_pages);
    // Some first page ends within a turn, or this would show nothing.
    assert!(within.contains(&true));
    Ok(())
}

/// Whether a first page ended within a turn.
fn listed_pages(size: usize) -> bool {
    let f = Fixture::new(false);
    let mut within = false;
    let mut revision = 0;
    for turn in 1..=40 {
        f.submit(turn, &"x".repeat(size));
        for _ in 0..4 {
            let edit = Save {
                task: "retries".into(),
                expect: revision,
                goal: (revision == 0).then(|| "Fix retries".into()),
                progress: format!("{revision} {}", "p".repeat(380)),
                next_step: Some("Deploy".into()),
                source: Some("codex:sender".into()),
                ..Save::default()
            };
            checkpoint(&f.store, &f.p, edit, None).unwrap();
            revision += 1;
        }
        f.event("sender", "Stop", turn, "Fine");
    }
    let of = |pages: &[Value]| {
        let all = pages.iter().flat_map(entries);
        all.map(|e| (e["turn"].as_u64(), e["revision"].as_u64()))
            .collect::<Vec<_>>()
    };
    for form in FORMS {
        let read = f.outline("retries", form);
        let listed = read[0]["pages"].as_array().unwrap();
        let listed: Vec<_> = listed
            .iter()
            .map(|command| {
                let words = shell_words::split(command.as_str().unwrap()).unwrap();
                let at = words.iter().position(|w| w == "--turns").unwrap() + 1;
                let range = Range::parse(&words[at]).unwrap();
                past(
                    &f.store,
                    &f.p,
                    "retries",
                    &Past::Timeline(Some(range)),
                    form,
                )
                .unwrap()
            })
            .collect();
        assert_eq!(of(&listed), of(&read), "{form:?}");
        assert_eq!(listed[0], read[0]);
        let all = of(&listed);
        assert_eq!(all.len(), 40 + 160);
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
        within |= read[0]["rest_turns"].as_str().unwrap().contains('+');
    }
    within
}

// policy: outline.range, outline.commands
#[test]
fn turns_that_never_were_are_not_called_dropped() -> Result<()> {
    let f = Fixture::new(false);
    for turn in 1..=45 {
        f.submit(turn, "Go");
        f.event("sender", "Stop", turn, "Went");
    }
    let page = f.past(&f.draft(), Past::Timeline(Some(Range::parse("40-99")?)));
    assert_eq!(numbers(&entries(&page)), (40..=45).collect::<Vec<_>>());
    assert_eq!(entries(&page).len(), 6);
    assert!(page.get("rest").is_none());
    Ok(())
}

// policy: outline.shorter
#[test]
fn eight_pages_are_not_too_many() {
    let f = Fixture::new(false);
    let mut most = 0;
    for turn in 1..=200 {
        f.submit(turn, &"x".repeat(900));
        f.event("sender", "Stop", turn, &"y".repeat(400));
        if turn >= 90 {
            let page = f.past(&f.draft(), Past::Timeline(None));
            let reply = entries(&page)[0]["reply"].as_str().unwrap().to_owned();
            if reply.ends_with("…]") {
                break;
            }
            most = page["page_count"].as_u64().unwrap();
        }
    }
    assert_eq!(most as usize, policy::OUTLINE_PAGES);
}

// policy: outline.pages
#[test]
fn an_entry_that_is_longer_than_a_page_still_says_what_it_is() -> Result<()> {
    let mut f = Fixture::new(false);
    // Each command on a page has the path of the journal, and a quote takes five
    // characters there.
    let room = 480 - f._dir.path().as_os_str().len();
    let part = "'".repeat(room / 2);
    let deep = f._dir.path().join(&part).join(&part);
    fs::create_dir_all(&deep)?;
    f.store = Store::resolve(deep.join("db").to_str())?;
    f.store.enroll(&f.p, true)?;
    for turn in 1..=12 {
        f.submit(turn, &"🦀".repeat(1024));
        if turn == 12 {
            let edit = Save {
                task: "crabs".into(),
                goal: Some("🦀".repeat(policy::GOAL_LIMIT)),
                progress: "🦀".repeat(policy::PROGRESS_LIMIT),
                evidence: Some("🦀".repeat(policy::EVIDENCE_LIMIT)),
                next_step: Some("🦀".repeat(policy::NEXT_LIMIT)),
                ..Save::default()
            };
            checkpoint(&f.store, &f.p, edit, f.get("sender")["turn"].as_str())?;
        }
        f.event("sender", "Stop", turn, &"🦀".repeat(512));
    }
    let pages = f.outline("crabs", Form::Json);
    let all: Vec<_> = pages.iter().flat_map(entries).collect();
    assert_eq!(numbers(&all), (1..=12).collect::<Vec<_>>());
    let cut: Vec<_> = pages
        .iter()
        .filter(|p| entries(p).iter().any(|e| e["truncated"] == true))
        .collect();
    assert!(!cut.is_empty());
    assert!(
        cut.iter()
            .all(|p| Form::Text.print(p).contains(" · truncated"))
    );
    Ok(())
}

// policy: history.numbers
#[test]
fn a_task_that_expired_counts_its_turns_from_one_again() -> Result<()> {
    let f = Fixture::new(true);
    f.first();
    f.event("sender", "Stop", 1, "Ready");
    // As in a task whose first turns had no request and were dropped.
    let changed = f.lock().execute(
        "UPDATE handoffs SET data=json_set(data,'$.first',7,'$.dropped',6)",
        [],
    )?;
    assert_eq!(changed, 1);
    f.age(8)?;
    f.submit(2, "Again");
    assert_eq!(numbers(&f.pages("retries", "1-9")), [1]);
    Ok(())
}

// policy: trail.lifetime, history.joined
#[test]
fn choosing_a_task_that_just_expired_leaves_none_of_its_old_calls() -> Result<()> {
    let f = Fixture::new(true);
    f.event("sender", "SessionStart", 0, "");
    f.save(0, None)?;
    f.open("early");
    f.tool("early", "PostToolUse", 1, "a", "Bash", "make old");
    f.event("other", "UserPromptSubmit", 1, "What is a tombstone?");
    let menu = f.menu("reader");
    f.event("reader", "UserPromptSubmit", 2, "The first one");
    // No event has cleaned up since.
    f.lock().execute(
        "UPDATE handoffs SET updated=?1,data=json_set(data,'$.updated',?1) WHERE handle='retries'",
        [now() - 8 * 24 * 3_600_000],
    )?;
    assert!(f.traces().contains("make old"));
    f.pick("reader", &menu, "retries").unwrap();
    assert_eq!(f.note("retries").turns(), 1);
    assert!(!f.traces().contains("make old"));
    Ok(())
}

// policy: history.commit
#[test]
fn an_event_works_through_a_part_of_the_lists() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "Go");
    let batch = policy::CLEANUP_BATCH as usize;
    for i in 0..batch + 5 {
        let path = f.store.history_of(f.p.key(), &format!("{i:016x}"));
        fs::write(format!("{}.gone", path.display()), "")?;
    }
    let lists = || f.histories().iter().filter(|p| is_list(p)).count();
    assert_eq!(lists(), batch + 5);
    f.elsewhere();
    assert_eq!(lists(), 5);
    f.event("someone", "Stop", 1, "Fine");
    assert_eq!(lists(), 0);
    Ok(())
}

// policy: history.commit, history.transcripts
#[test]
fn erasing_what_was_done_keeps_the_list_of_another_deletion() -> Result<()> {
    let f = Fixture::new(false);
    f.submit(1, "Go");
    f.event("sender", "Stop", 1, "Fine");
    let path = f.history();
    let list = PathBuf::from(format!("{}.gone", path.display()));
    fs::write(&list, "{}")?;
    Erase::Calls.files(&f.store, f.p.key())?;
    assert!(list.exists() && path.exists());
    Ok(())
}
