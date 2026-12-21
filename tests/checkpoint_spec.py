"""Executable specification of one project/task history, independent of Brain.

A state is a revision and an array of immutable snapshots. Slot zero denotes
absence. Positive integers identify goals. Payloads stand for arbitrary content.
Preconditions outside this model (field lengths, paths, file checks) can only
reject more writes or reads. BEGIN IMMEDIATE supplies the assumed serialization.
"""

import z3 as z

Phase, (Absent, Active, Blocked, Done) = z.EnumSort("Phase", ["Absent", "Active", "Blocked", "Done"])
Row = z.Datatype("Row")
Row.declare("row", ("phase", Phase), ("goal", z.IntSort()), ("step", z.BoolSort()),
            ("evidence", z.BoolSort()), ("payload", z.IntSort()))
Row = Row.create()
Empty = Row.row(Absent, 0, False, False, 0)


def valid(record):
    """Resolved goal, next action and evidence constraints on a real snapshot."""
    return z.And(Row.goal(record) > 0, Row.phase(record) != Absent,
                 z.If(Row.phase(record) == Done,
                      z.And(Row.evidence(record), z.Not(Row.step(record))),
                      Row.step(record)))


def enabled(revision, current, expected, proposal):
    return z.And(revision == expected, Row.phase(current) != Done, valid(proposal),
                 z.Or(revision == 0, Row.goal(current) == Row.goal(proposal)))


def permits(old, new, expected, has_step, has_evidence):
    """Concrete instances of the symbolic guard for the SQLite transition tests."""
    phase = {"active": Active, "blocked": Blocked, "done": Done}
    current = Row.row(phase[old], 1, old != "done", True, 1) if old else Empty
    proposal = Row.row(phase[new], 1, has_step, has_evidence, 2)
    return z.is_true(z.simplify(enabled(int(bool(old)), current, expected, proposal)))


def invariant(revision, log):
    return z.And(revision >= 0, z.If(revision == 0, log[revision] == Empty, valid(log[revision])))


def readable(revision, log, reference):
    status = Row.phase(log[revision])
    return z.And(revision == reference, z.Or(status == Active, status == Blocked))


def obligations():
    """Each claim is universally quantified over the free variables via negation."""
    r, expected, i = z.Ints("revision expected prior_index")
    log = z.Array("snapshots", z.IntSort(), Row)
    a, b = z.Consts("proposal competing_proposal", Row)
    accept = enabled(r, log[r], expected, a)
    after = z.If(accept, r + 1, r)
    updated = z.If(accept, z.Store(log, r + 1, a), log)
    pre = invariant(r, log)
    success = z.And(pre, accept)

    yield "initial state", True, invariant(0, z.K(z.IntSort(), Empty))
    yield "induction step", pre, invariant(after, updated)
    yield "rejection changes nothing", z.And(pre, z.Not(accept)), z.And(after == r, updated == log)
    yield "previous snapshots are immutable", z.And(pre, 0 <= i, i <= r), updated[i] == log[i]
    yield "append exactly one", success, z.And(after == r + 1, updated[after] == a)
    yield "goal is stable", z.And(success, r > 0), Row.goal(updated[after]) == Row.goal(log[r])
    yield "completion is terminal", z.And(pre, Row.phase(log[r]) == Done), z.Not(accept)
    yield "one winner", z.And(success, enabled(r, log[r], expected, b)), z.Not(
        enabled(after, updated[after], expected, b))
    yield "advance retires a reference", z.And(success, readable(r, log, i)), z.Not(
        readable(after, updated, i))
    yield "stale stays stale", z.And(pre, 0 < i, i < r), z.And(i < after, z.Not(readable(after, updated, i)))


def check():
    """Require satisfiable assumptions and an unsatisfiable counterexample for each claim."""
    for name, assumptions, claim in obligations():
        solver = z.Solver()
        solver.set(timeout=5000)
        solver.add(assumptions)
        if solver.check() != z.sat:
            raise AssertionError(f"{name}: no witness for assumptions")
        solver.add(z.Not(claim))
        result = solver.check()
        if result != z.unsat:
            detail = solver.model() if result == z.sat else solver.reason_unknown()
            raise AssertionError(f"{name}: {detail}")
        yield name


if __name__ == "__main__":
    for proved in check():
        print("proved", proved)
