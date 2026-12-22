//! Rust-side interleavings corresponding to formal/Handover.tla. The store and
//! hook parser are real. open_with supplies a deterministic scheduling point.
use super::*;
use crate::{policy, project::tests::git};
use proptest::prelude::*;
use std::{fs, io::Read, sync::Barrier, thread};
use tempfile::TempDir;

fn hook(store: &Store, harness: &str, input: impl Read) -> Option<String> {
    super::hook(store, harness, input).map(|out| out.to_string())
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
    s.offer.as_mut().unwrap().created -= OFFER_LIFETIME + 100;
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
        // The excerpt ends with a whole character. The lookup never cuts it again.
        let stored = v[key].as_str().unwrap();
        assert!(long(start).starts_with(stored));
        assert!((policy::REQUEST_LIMIT - 3..=policy::REQUEST_LIMIT).contains(&stored.len()));
        missing |= lookup.get(key).is_none();
        assert!(lookup.get(key).is_none_or(|text| text == stored));
    }
    assert_eq!(lookup["truncated"] == true, missing);
    let stored = 3 * (policy::REQUEST_LIMIT - 3);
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
    let dropped = seen["dropped"].as_u64().unwrap();
    assert!(dropped > 20);
    assert_eq!(seen["turns"], 30);
    let all = timeline(&f.store, &f.p, seen["task"].as_str().unwrap())?;
    assert_eq!(all["dropped"], dropped);
    assert_eq!(
        all["timeline"].as_array().unwrap().len() as u64 + dropped,
        30
    );
    assert_eq!(f.open("reader")["dropped"], dropped);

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
        let seen = view::compact(full.clone(), false, Some("brain history".into()))?;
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
    }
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
        for new in ["first_request", "turns", "dropped", "history"] {
            assert!(seen.get(new).is_none(), "{new}");
        }
        assert!(f.timeline().is_empty());
        if answered {
            // Its own session can still answer. No turn is on record to answer.
            f.event("sender", "Stop", 1, "Both paths arm it");
            let done = f.get("sender");
            assert_eq!(done["reported_reply"], "Both paths arm it");
            assert_eq!(done["kind"], "draft");
            assert_eq!(
                story(&f.timeline()),
                ["sender: - / Both paths arm it / answered"]
            );
        } else {
            f.submit(2, "Fix it");
            let next = f.get("sender");
            assert_eq!(next["previous_request"], "Find the cause");
            assert_eq!(next["turns"], 1);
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
    f.store.allow_transcripts(&f.p, false)?;
    hidden();
    assert_eq!(f.get_as("claude:s")["turns"], 1, "the text stays");
    send(4);
    hidden();
    f.store.allow_transcripts(&f.p, true)?;
    assert!(f.pointers(&f.only_task()).is_empty(), "nothing comes back");

    f.store.enroll(&f.p, false)?;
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
