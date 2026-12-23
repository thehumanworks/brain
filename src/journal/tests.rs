use super::*;
use crate::project::tests::git;
use rusqlite::TransactionBehavior;
use serde_json::json;
use std::{fs, os::unix::fs::symlink};
use tempfile::tempdir;

fn edit(task: &str) -> Save {
    Save {
        task: task.into(),
        goal: Some("Fix retries".into()),
        progress: "Started".into(),
        next_step: Some("Check".into()),
        ..Save::default()
    }
}

fn append(db: &mut Connection, project: &Project, edit: &Save) -> Result<Checkpoint> {
    let seen = observe(db, project, edit)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = save(&tx, project, edit, seen, 2000)?;
    tx.commit()?;
    Ok(row)
}

#[test]
fn an_unrecognized_journal_is_left_untouched() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE revisions (name TEXT); INSERT INTO revisions VALUES ('keep');")?;
    assert!(init(&db).is_err());
    let name: String = db.query_row("SELECT name FROM revisions", [], |row| row.get(0))?;
    assert_eq!(name, "keep");
    Ok(())
}

// policy: record.revisions, files.fingerprint, files.inherit, files.missing
#[test]
fn python_journal_round_trips_without_rewriting_existing_rows() -> Result<()> {
    let tmp = tempdir()?;
    let project = Project::discover(tmp.path())?;
    fs::create_dir(project.top.join("π"))?;
    fs::write(project.top.join("π/ä.txt"), b"legacy\x00\xff")?;
    fs::write(project.top.join("blank"), b"")?;
    let mut db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("legacy.sql"))?;
    db.execute("UPDATE revisions SET project = ?", [project.key()])?;
    let raw = |db: &Connection| {
        db.query_row("SELECT files FROM revisions WHERE revision = 1", [], |r| {
            r.get::<_, String>(0)
        })
    };
    let old_json = raw(&db)?;
    init(&db)?;
    let old = read(&db, &project, "retry", None)?.unwrap();
    assert_eq!(
        serde_json::to_value(&old)?,
        json!({
            "task": "retry", "revision": 1, "status": "active", "goal": "Fix retries",
            "progress": "First report", "next_step": "Check", "evidence": null,
            "source": "claude:fixture", "recorded_at": 1234, "head": null,
            "files": ["π/ä.txt", "a missing.txt", "blank"], "head_changed": null, "changed_files": null
        })
    );
    let mut checked = old.clone();
    verify(&mut checked, &project);
    assert_eq!(checked.changed_files, Some(vec![]));
    assert_eq!(checked.head_changed, None);
    let mut update = edit("retry");
    update.goal = None;
    update.source = Some("pi:receiver".into());
    update.expect = 1;
    let new = append(&mut db, &project, &update)?;
    assert_eq!(new.revision, 2);
    assert_eq!(new.files, old.files);
    assert_eq!(new.hashes, old.hashes);
    assert_eq!(raw(&db)?, old_json);
    assert_eq!(read(&db, &project, "retry", Some(1))?, Some(old));
    assert_eq!(list(&db, &project)?, vec![new]);
    Ok(())
}

// policy: project.worktrees, project.no-merge, continue.case
// policy: verify.receiver, files.missing
#[test]
fn linked_worktrees_share_tasks_but_check_their_own_files_and_head() -> Result<()> {
    let tmp = tempdir()?;
    let main = tmp.path().join("project");
    let other = tmp.path().join("another/project");
    let linked = tmp.path().join("sibling worktree");
    fs::create_dir_all(main.join("src"))?;
    fs::create_dir_all(&other)?;
    git(&main, &["init", "-q"]);
    git(&other, &["init", "-q"]);
    let mut db = Connection::open_in_memory()?;
    init(&db)?;
    let sender = Project::discover(&main.join("src"))?;
    let mut unborn = append(&mut db, &sender, &edit("before"))?;
    assert_eq!(unborn.head, None);
    fs::write(main.join("src/a"), "file contents")?;
    git(&main, &["add", "src/a"]);
    git(&main, &["commit", "-qm", "base"]);
    verify(&mut unborn, &sender);
    assert_eq!(unborn.head_changed, Some(true));
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ],
    );

    let receiver = Project::discover(&linked)?;
    assert_ne!(receiver.top, sender.top);
    assert_eq!(receiver.key(), sender.key());
    assert_eq!(receiver.identity()?, sender.identity()?);
    let mut first = edit("Retry");
    first.files = Some(vec!["a".into(), "b".into(), "./a".into()]);
    let saved = append(&mut db, &sender, &first)?;
    assert_eq!(saved.files, ["src/a", "src/b"]);
    assert!(read(&db, &receiver, "retry", None)?.is_none());
    assert!(list(&db, &Project::discover(&other)?)?.is_empty());

    let mut current = read(&db, &receiver, "Retry", None)?.unwrap();
    verify(&mut current, &receiver);
    assert_eq!(current.changed_files, Some(vec![]));
    assert_eq!(current.head_changed, Some(false));
    fs::write(linked.join("src/a"), "changed")?;
    fs::write(linked.join("src/b"), "")?;
    verify(&mut current, &receiver);
    assert_eq!(
        current.changed_files.as_deref().unwrap(),
        ["src/a", "src/b"]
    );
    assert_eq!(current.head_changed, Some(false));
    git(&linked, &["commit", "-qam", "changed"]);
    verify(&mut current, &receiver);
    assert_eq!(current.head_changed, Some(true));
    verify(&mut current, &sender);
    assert_eq!(current.changed_files, Some(vec![]));
    assert_eq!(current.head_changed, Some(false));
    let mut update = edit("Retry");
    update.expect = 1;
    let mut next = append(&mut db, &receiver, &update)?;
    verify(&mut next, &sender);
    assert_eq!(next.changed_files.as_deref().unwrap(), ["src/a", "src/b"]);
    assert_eq!(next.head_changed, Some(true));
    Ok(())
}

// policy: files.limits, files.excluded
#[test]
fn unsafe_paths_are_rejected_on_save_and_reported_as_changed_on_verification() -> Result<()> {
    use rustix::fs::{CWD, Mode, mkfifoat};

    let tmp = tempdir()?;
    let root = tmp.path().join("repo");
    fs::create_dir(&root)?;
    let project = Project::discover(&root)?;
    let mut db = Connection::open_in_memory()?;
    init(&db)?;
    let mut create = edit("retry");
    create.files = Some(vec![
        "link".into(),
        "child/file".into(),
        "nested/new".into(),
    ]);
    let first = append(&mut db, &project, &create)?;
    symlink(tmp.path().join("missing"), root.join("link"))?;
    symlink(tmp.path(), root.join("child"))?;
    fs::create_dir_all(root.join("nested/.git"))?;
    fs::File::create(root.join("large"))?.set_len((4 << 20) + 1)?;
    mkfifoat(CWD, root.join("pipe"), Mode::RUSR)?;
    let mut checked = first.clone();
    verify(&mut checked, &project);
    assert_eq!(checked.changed_files.as_ref(), Some(&first.files));

    let mut update = edit("retry");
    update.expect = 1;
    assert!(append(&mut db, &project, &update).is_err()); // inherited paths rechecked
    for name in [
        "link",
        "child/file",
        "nested/new",
        "../file",
        "missing/../file",
        ".git/config",
        "missing/.git/HEAD",
        "large",
        "pipe",
        "nested",
        ".",
        "new\nline",
        &"x".repeat(241),
    ] {
        update.files = Some(vec![name.into()]);
        assert!(append(&mut db, &project, &update).is_err(), "{name:?}");
    }
    update.files = Some(vec![tmp.path().join("sibling")]);
    assert!(append(&mut db, &project, &update).is_err());
    update.files = Some((0..9).map(|i| i.to_string().into()).collect());
    assert!(append(&mut db, &project, &update).is_err());
    assert_eq!(list(&db, &project)?, vec![first]);
    Ok(())
}

// policy: task.id, task.goal, save.limits, save.source
#[test]
fn exact_ids_text_bounds_and_immutable_goals() -> Result<()> {
    let tmp = tempdir()?;
    let project = Project::discover(tmp.path())?;
    let mut db = Connection::open_in_memory()?;
    init(&db)?;
    assert!(valid_task(&"a".repeat(64)));
    for invalid in ["", ".private", "_x", "-x", "a/b", "ñ", &"a".repeat(65)] {
        assert!(!valid_task(invalid));
    }
    assert!(valid_source(&format!(
        "{}:{}",
        "a".repeat(32),
        "界".repeat(128)
    )));
    for invalid in [
        "",
        ":abc",
        "x:",
        "a:b:c",
        "a:b c",
        &format!("a:{}", "a".repeat(129)),
    ] {
        assert!(!valid_source(invalid));
    }
    let mut create = edit("r.2-x_y");
    create.progress = "  part  \u{1c} one\n    part\ttwo ".to_owned();
    let first = append(&mut db, &project, &create)?;
    assert_eq!(first.progress, "part one part two");
    let update = Save {
        expect: 1,
        ..create
    };
    for bad in [
        Save {
            goal: Some("different".into()),
            ..update.clone()
        },
        Save {
            progress: "x".repeat(401),
            ..update.clone()
        },
        Save {
            progress: "\x1b".into(),
            ..update.clone()
        },
        Save {
            next_step: Some("  ".into()),
            ..update.clone()
        },
        Save {
            next_step: Some("x".repeat(241)),
            ..update.clone()
        },
        Save {
            evidence: Some("x".repeat(301)),
            ..update.clone()
        },
        Save {
            source: Some("bad".into()),
            ..update.clone()
        },
    ] {
        assert!(append(&mut db, &project, &bad).is_err());
    }
    assert!(
        append(
            &mut db,
            &project,
            &Save {
                goal: None,
                ..edit("missing")
            }
        )
        .is_err()
    );
    assert!(
        append(
            &mut db,
            &project,
            &Save {
                goal: Some("x".repeat(201)),
                ..edit("long")
            }
        )
        .is_err()
    );
    assert!(read(&db, &project, "r.2-x_y", Some(0)).is_err());
    assert_eq!(list(&db, &project)?, vec![first]);
    let max = Save {
        progress: "界".repeat(400),
        ..update
    };
    let seen = observe(&db, &project, &max)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_eq!(save(&tx, &project, &max, seen, 2001)?.revision, 2);
    tx.rollback()?;
    assert_eq!(read(&db, &project, &max.task, None)?.unwrap().revision, 1);
    Ok(())
}

const PHASES: [&str; 3] = ["active", "blocked", "done"];

fn proposal(task: &str, status: &str, expect: i64) -> Save {
    Save {
        expect,
        status: status.to_owned(),
        next_step: (status != "done").then(|| "test".into()),
        evidence: Some("checked".into()),
        ..edit(task)
    }
}

// policy: save.next, save.expect, done.terminal, task.first-revision
#[test]
fn all_96_checkpoint_transitions() -> Result<()> {
    let tmp = tempdir()?;
    let project = Project::discover(tmp.path())?;
    let mut db = Connection::open_in_memory()?;
    init(&db)?;
    let mut cases = 0;
    for old in [None, Some("active"), Some("blocked"), Some("done")] {
        for new in PHASES {
            for mask in 0..8 {
                let task = format!("task-{cases}");
                cases += 1;
                let initial = old
                    .map(|state| append(&mut db, &project, &proposal(&task, state, 0)))
                    .transpose()?;
                let revision = i64::from(old.is_some());
                let stale = mask & 1 != 0;
                let step = mask & 2 != 0;
                let evidence = mask & 4 != 0;
                let write = Save {
                    expect: revision + i64::from(stale),
                    status: new.into(),
                    progress: "second".into(),
                    next_step: step.then(|| "go".into()),
                    evidence: evidence.then(|| "passed".into()),
                    ..edit(&task)
                };
                let allowed = !stale
                    && old != Some("done")
                    && if new == "done" {
                        !step && evidence
                    } else {
                        step
                    };
                let result = append(&mut db, &project, &write);
                assert_eq!(result.is_ok(), allowed, "{old:?} -> {write:?}");
                let current = read(&db, &project, &task, None)?;
                if allowed {
                    let saved = result?;
                    assert_eq!(saved.revision, revision + 1);
                    assert_eq!(saved.status, new);
                    assert_eq!(current, Some(saved));
                } else {
                    assert_eq!(current, initial);
                }
                if initial.is_some() {
                    assert_eq!(read(&db, &project, &task, Some(1))?, initial);
                }
            }
        }
    }
    assert_eq!(cases, 96);
    Ok(())
}

// policy: save.expect
#[test]
fn six_writers_have_one_winner_per_revision() -> Result<()> {
    use std::{sync::Barrier, thread, time::Duration};
    let tmp = tempdir()?;
    let path = tmp.path().join("journal.tasks");
    let project = Project::discover(tmp.path())?;
    let db = Connection::open(&path)?;
    init(&db)?;
    for expect in 0..2 {
        let ready = Barrier::new(6);
        let results = thread::scope(|scope| {
            let mut writers = vec![];
            for i in 0..6 {
                let mut connection = Connection::open(&path).unwrap();
                connection.busy_timeout(Duration::from_secs(5)).unwrap();
                let (barrier, p) = (&ready, &project);
                writers.push(scope.spawn(move || {
                    let write = Save {
                        expect,
                        progress: format!("writer-{i}"),
                        ..edit("retry")
                    };
                    barrier.wait();
                    append(&mut connection, p, &write)
                }));
            }
            writers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut winners = vec![];
        for result in results {
            match result {
                Ok(winner) => winners.push(winner),
                Err(e) => assert!(e.to_string().contains("is at revision"), "{e}"),
            }
        }
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].revision, expect + 1);
        assert_eq!(list(&db, &project)?, winners);
    }
    Ok(())
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(48))]
    // policy: record.revisions, save.replaces
    #[test]
    fn interleaved_histories_are_append_only(
        actions in proptest::collection::vec((0..2usize, 0..3usize, proptest::bool::ANY), 1..20)
    ) {
        check_interleavings(actions).unwrap();
    }
}

fn check_interleavings(actions: Vec<(usize, usize, bool)>) -> Result<()> {
    let tmp = tempdir()?;
    let project = Project::discover(tmp.path())?;
    let mut db = Connection::open_in_memory()?;
    init(&db)?;
    let mut model: [Vec<(&str, String)>; 2] = Default::default();
    for (index, (key, status, stale)) in actions.into_iter().enumerate() {
        let task = key.to_string();
        let log = &mut model[key];
        let mut edit = proposal(&task, PHASES[status], log.len() as i64 + i64::from(stale));
        edit.progress = index.to_string();
        let result = append(&mut db, &project, &edit);
        if !stale && log.last().is_none_or(|(prev, _)| *prev != "done") {
            log.push((PHASES[status], edit.progress));
            assert_eq!(result?.revision, log.len() as i64);
        } else {
            assert!(result.is_err());
        }
        let latest = list(&db, &project)?;
        assert_eq!(
            latest.len(),
            model.iter().filter(|log| !log.is_empty()).count()
        );
        for row in latest {
            let log = &model[row.task.parse::<usize>().unwrap()];
            assert_eq!(row.revision, log.len() as i64);
            assert_eq!(&(row.status.as_str(), row.progress), log.last().unwrap());
        }
    }
    for (key, log) in model.into_iter().enumerate() {
        for (index, pair) in log.into_iter().enumerate() {
            let row = read(&db, &project, &key.to_string(), Some(index as i64 + 1))?.unwrap();
            assert_eq!((row.status.as_str(), row.progress), pair);
        }
    }
    Ok(())
}

// policy: files.inherit
#[test]
fn supplying_files_replaces_the_tracked_set() -> Result<()> {
    let tmp = tempdir()?;
    let project = Project::discover(tmp.path())?;
    let mut db = Connection::open_in_memory()?;
    init(&db)?;
    let mut write = edit("retry");
    for (expect, files, tracked) in [(0, Some("a"), "a"), (1, None, "a"), (2, Some("b"), "b")] {
        write.expect = expect;
        write.files = files.map(|f| vec![f.into()]);
        assert_eq!(append(&mut db, &project, &write)?.files, [tracked]);
    }
    Ok(())
}
