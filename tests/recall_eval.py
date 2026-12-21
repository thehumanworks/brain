"""Small public retrieval benchmark. Run `uv run --extra test python tests/recall_eval.py`."""

from contextlib import contextmanager

import brain
from test_brain import Fixture, claude, codex, jsonl

# Session, prompt, turn-ending reply. Later entries are newer. Deliberately uneven
# coverage: in some turns the only occurrence of the query is in the answer.
HISTORY = [
    ("invoices", "Prevent duplicate invoice webhooks on retry",
     "Persist delivery_id before publishing the ledger event. Replay it after a restart."),
    ("paging", "REST cursor pagination drops the first row on page two",
     "Use a strict comparison on (created_at, id). Equal timestamps need the id tie-breaker."),
    ("avatars", "Rotating a tenant avatar leaves the old image in cache",
     "Key the avatar cache by tenant and image version. The CDN ignored query strings."),
    ("terminal", "The local preview fails to start", "EADDRINUSE came from a stale preview process on port 3000."),
    ("colors", "Improve button contrast on dark backgrounds", "Use the ivory foreground on navy buttons."),
    ("pi-upload", "Upload processing stalled just after compaction",
     "The worker acknowledged the blob before committing. Ack only after storage succeeds."),
    ("codex-parser", "Trim parser whitespace without losing indentation",
     "Preserve leading tabs in src/config/lexer.py. Only trim the trailing newline."),
    ("refresh", "Why do browser sessions expire early?",
     "renewSessionCookie must run before redirecting. Response headers were already sent."),
    ("mobile", "Screen reader labels for mobile navigation",
     "Give the menu toggle an accessible name and forward its expanded state."),
    ("client-retry", "Tune the client retry delay", "Apply jitter to connection retries in the browser."),
    ("server-retry", "Tune the server retry delay", "Respect the server queue backoff after a failure."),
    ("deploy", "Stop publishing draft release tags", "Skip tags that have no signed manifest."),
    ("guide", "Update contributor documentation for onboarding", "Document the local fixture setup."),
    ("chromium", "Reduce browser test flakes in Chromium", "Wait for the animation to finish before clicking."),
]

# Correctness requires both the right session and the named evidence in the returned text.
CASES = [
    ("Fix duplicate invoice webhooks", "invoices", "delivery_id"),
    ("What did we do about REST cursor pagination?", "paging", "tie-breaker"),
    ("Handle tenant avatar cache invalidation", "avatars", "image version"),
    ("Debug EADDRINUSE", "terminal", "port 3000"),
    ("Improve the button contrast", "colors", "ivory"),
    ("Continue work on upload processing after compaction", "pi-upload", "Ack only"),
    ("Review src/config/lexer.py", "codex-parser", "leading tabs"),
    ("Look into renewSessionCookie", "refresh", "headers"),
    ("mobile navigation screen reader labels", "mobile", "accessible name"),
    ("Client retry delay", "client-retry", "jitter"),
    ("Server retry delay", "server-retry", "backoff"),
    ("Stop draft release tags", "deploy", "signed manifest"),
    ("Refresh contributor documentation", "guide", "fixture setup"),
    ("Chromium browser flakes", "chromium", "animation"),
    # Genuine paraphrases without lexical evidence. Count them as misses if the tool abstains.
    ("Payment notifications were charged twice", "invoices", "delivery_id"),
    ("Old profile pictures won't disappear", "avatars", "image version"),
]
SILENT = [
    "continue", "fix this", "please review the project and run tests", "write docs",
    "retry delay",  # equally good evidence for two different systems
    "button navigation",  # one word in each of two unrelated sessions
    "schedule invoice exports", "implement a password reset", "migrate to PostgreSQL",
    "help", "???", "agent tool output", "work on the latest changes",
    "Add a new Chromium translation", "debug the server timezone",
]


@contextmanager
def corpus():
    fixture = Fixture()
    fixture.setUp()
    try:
        top = fixture.root.resolve() / "shop"
        (top / ".git").mkdir(parents=True)
        for minute, (sid, prompt, answer) in enumerate(HISTORY):
            stamp = f"2026-10-28T10:{minute:02}:00Z"
            turns = [("user", prompt), ("assistant", answer)]
            if sid == "invoices":
                turns += [("user", "Update the footer"), ("assistant", "Replaced the copyright year.")]
            if sid.startswith("pi-"):
                fixture.write(f"pi/sessions/shop/date_{sid}.jsonl", jsonl(
                    {"type": "session", "cwd": str(top)},
                    *({"type": "message", "timestamp": stamp, "id": str(i),
                       "message": {"role": role, "content": text}} for i, (role, text) in enumerate(turns))))
            elif sid.startswith("codex-"):
                fixture.write(f"codex/sessions/2026/10/28/rollout-2026-10-28T10-00-00-{sid}.jsonl",
                              jsonl({"type": "session_meta", "payload": {"cwd": str(top)}},
                                    *(codex("message", ts=stamp, role=r, content=t) for r, t in turns)))
            else:
                fixture.write(f"claude/projects/shop/{sid}.jsonl", jsonl(*(
                    claude(str(i), r, t, ts=stamp, cwd=str(top)) for i, (r, t) in enumerate(turns))))
        fixture.brain.index()
        yield fixture, top
    finally:
        fixture.doCleanups()


def scores(retrieve):
    hits = emitted = abstentions = 0
    for task, session, marker in CASES:
        results = retrieve(task)
        emitted += len(results)
        hits += any(sid == session and marker in text for sid, text in results)
    for task in SILENT:
        results = retrieve(task)
        emitted += len(results)
        abstentions += not results
    return dict(evidence_hits=hits, positives=len(CASES), abstentions=abstentions,
                negatives=len(SILENT), emitted=emitted)


if __name__ == "__main__":
    with corpus() as (fixture, top):
        def recent(task):
            return [(b.session.session_id, b.outcome or "") for b in fixture.brain.recent_work(top)]

        print("Recent three", scores(recent))
        def search(task):
            hits = fixture.brain.search(task, limit=1)
            return [(hit.session_id, " ".join(m.text for m in fixture.brain.messages(
                hit, at=hit.id, context=1, tools=False))) for hit in hits]

        print("Search top 1", scores(search))
        if hasattr(brain, "recall"):
            def focused(task):
                found = brain.recall(task, path=top, db=fixture.brain.path)
                return [] if found is None else [(found.session_id, found.text)]

            print("Task recall ", scores(focused))
