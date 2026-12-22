-- sqlite3.iterdump() of a 0.3.1 Checkpoints.save, with fixed path and time.
BEGIN TRANSACTION;
CREATE TABLE revisions (
    project TEXT NOT NULL,
    task TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    status TEXT NOT NULL CHECK (status IN ('active', 'blocked', 'done')),
    goal TEXT NOT NULL,
    progress TEXT NOT NULL,
    next_step TEXT,
    evidence TEXT,
    source TEXT,
    recorded_at INTEGER NOT NULL,
    head TEXT,
    files TEXT NOT NULL,
    PRIMARY KEY (project, task, revision),
    CHECK ((status = 'done' AND next_step IS NULL AND evidence IS NOT NULL)
        OR (status != 'done' AND next_step IS NOT NULL))
) WITHOUT ROWID
;
INSERT INTO "revisions" VALUES('/fixture','retry',1,'active','Fix retries','First report','Check',NULL,'claude:fixture',1234,NULL,'{"\u03c0/\u00e4.txt": "36fc9374ca1bb55ce5933301bd3c18af", "a missing.txt": null, "blank": "cae66941d9efbd404e4d88758ea67670"}');
COMMIT;
