"""Retrieval-only probes built from SWE Context Bench. No issue solutions or target patches.

Run with the three Parquet files from the pinned revision described in the README.
Use a temporary archive and print counts only. No downloaded code is executed.
"""

import argparse
import hashlib
import json
import os
import re
import tempfile
from collections import Counter, defaultdict
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import UTC, datetime
from itertools import groupby
from pathlib import Path
from unittest.mock import patch

import duckdb

from brain import Brain, recall
from brain.retrieval import _terms

FILES = {
    "Experience": "e10d452123257fabc604e77985e34184ad7504788106ee3ac3e7e8f621303610",
    "Related": "394ce86dbf8e5b7471264625ad4879d70c676a5b43dd16e4d7416592547c8892",
    "Relationship": "f59b1a0fd021c6608bd185f15113cbbd26f804c20494da6d4827adb9ea70edb5",
}


def table(folder, name):
    file = folder / f"SWEContextBench_{name}.parquet"
    if hashlib.sha256(file.read_bytes()).hexdigest() != FILES[name]:
        raise ValueError(f"{file.name} differs from the pinned dataset")
    return duckdb.read_parquet(str(file))


@dataclass(frozen=True)
class Report:
    repo: str
    id: str
    created: str
    title: str
    body: str


def reports(folder, name):
    rows = table(folder, name).project("repo, instance_id, created_at, problem_statement")
    for repo, sid, date, text in rows.fetchall():
        if not re.fullmatch(r"[A-Za-z0-9_.-]+", sid):
            raise ValueError("unexpected report identifier")
        title, _, body = text.strip().partition("\n")
        stamp = datetime.fromisoformat(date)
        if stamp.tzinfo is None:
            stamp = stamp.replace(tzinfo=UTC)
        yield Report(repo.lower(), sid, stamp.astimezone(UTC).isoformat(), title.strip(), body.strip())


def related_cases(folder, rows):
    """Use unambiguous links to distinct, strictly earlier reports in the same repo."""
    target = list(reports(folder, "Related"))
    queries = {q.id: q for q in target}
    links = table(folder, "Relationship")
    records = links.project("related_instance_id, experience_instance_id, related_pr_url, "
                            "experience_pr_url, related_issue_url, experience_issue_url").fetchall()
    counts, occurrences = Counter(row[0] for row in records), Counter(q.id for q in target)
    for q, h, pr, earlier_pr, issue, earlier_issue in records:
        if counts[q] != 1 or occurrences[q] != 1 or q not in queries or h not in rows:
            continue
        if not (pr and earlier_pr and issue and earlier_issue) or pr == earlier_pr or issue == earlier_issue:
            continue
        query, earlier = queries[q], rows[h]
        if query.repo == earlier.repo and earlier.created < query.created and query.id != earlier.id:
            yield query, h


@contextmanager
def archive():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        project = root / "project"
        (project / ".git").mkdir(parents=True)
        directory = root / "cc" / "projects" / "project"
        directory.mkdir(parents=True)
        env = {"CLAUDE_CONFIG_DIR": str(root / "cc"), "PI_CODING_AGENT_DIR": str(root / "pi"),
               "CODEX_HOME": str(root / "codex"), "COPILOT_HOME": str(root / "retired"),
               "CLAUDE_CODE_SESSION_ID": "", "CODEX_THREAD_ID": "", "PI_SESSION_ID": ""}
        with patch.dict(os.environ, env), Brain(root / "index.db") as db:
            def add(row, *, title):
                # Treat the report as a note in an artificial turn. The fixed user
                # marker does not encode a task, its expected ID or the relationship.
                note = (row.title + "\n" if title else "") + row.body
                with (directory / f"{row.id}.jsonl").open("x") as out:
                    for role, text in (("user", "..."), ("assistant", note)):
                        record = {"type": role, "uuid": role, "cwd": str(project), "timestamp": row.created,
                                  "message": {"role": role, "content": text}}
                        print(json.dumps(record), file=out)

            yield db, project, add


def measure(counts, db, project, query, expected):
    def record(method, answer, withheld):
        tally = counts[method]
        tally["total"] += 1
        tally["correct" if answer == expected else "other" if answer else "silent"] += 1
        tally["other_when_withheld"] += bool(withheld)

    for method, any_term in (("all_words", False), ("any_word", True)):
        # One note per session. The next result simulates excluding the target.
        hits = db.search(query.title, limit=2, within=project, role="assistant", any_term=any_term)
        record(method, hits[0].session_id if hits else None, any(h.session_id != expected for h in hits))

    found = recall(query.title, db=db.path, path=project)
    withheld = recall(query.title, db=db.path, path=project, exclude=[expected])
    record("recall", found.session_id if found else None, withheld)
    if found and found.session_id == expected:
        # Score only what an agent can read in the returned text. Repetition earns
        # no credit, and the separate matched-terms metadata is not the excerpt.
        terms = _terms(query.title)
        matched = set(found.matched)
        names = {t for t in matched if terms[t]}
        visible = {t for t in matched if re.search(r"(?<!\w)" + re.escape(t) + r"(?!\w)",
                                                   found.text.casefold())}
        counts["correct_excerpts"].update(
            correct=1, characters=len(found.text), matched=len(matched), visible=len(visible),
            identifiers=len(names), visible_identifiers=len(names & visible),
            complete=int(matched == visible), empty=int(not visible),
        )


def evaluate(folder, split):
    def include(q):
        return split == "all" or (sum(q.id.encode()) % 2 == int(split == "held-out"))

    rows = {q.id: q for q in reports(folder, "Experience")}
    cases = list(related_cases(folder, rows))
    results = {}
    for mode in ("same_report", "linked_report"):
        counts = defaultdict(Counter)
        projects = set()
        largest = 0
        for repo, group in groupby(sorted(rows.values(), key=lambda q: (q.repo, q.created, q.id)),
                                   key=lambda q: q.repo):
            history = list(group)
            if mode == "same_report":
                if len(history) < 10:
                    continue
                queries = [(q, q.id) for q in history if len(q.body) >= 16 and
                           q.title.casefold() not in q.body.casefold() and include(q)]
            else:
                queries = sorted([(q, sid) for q, sid in cases if q.repo == repo and include(q)],
                                 key=lambda c: c[0].created)
            if not queries:
                continue
            projects.add(repo)
            with archive() as (db, project, add):
                seen = 0
                for query, expected in queries:
                    previous = seen
                    while (seen < len(history)
                           and (mode == "same_report" or history[seen].created < query.created)):
                        add(history[seen], title=mode == "linked_report")
                        seen += 1
                    largest = max(largest, seen)
                    if seen != previous:
                        indexed = db.index()
                        if indexed.errors or indexed.files != seen - previous:
                            raise RuntimeError("incomplete fixture index")
                    measure(counts, db, project, query, expected)
        results[mode] = {"projects": len(projects), "max_history": largest, "scores": counts}
    print(json.dumps(results, indent=2, sort_keys=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path, help="directory containing the three parquet files")
    parser.add_argument("--split", choices=("dev", "held-out", "all"), default="dev")
    args = parser.parse_args()
    evaluate(args.folder, args.split)
