---------------------------- MODULE Handover -------------------------------
EXTENDS Naturals, Sequences

\* One already active task at revision 1. Generation 0 has no captured prompt.
\* A token names a particular submit, including its source session and turn.
CONSTANTS Writers, MaxRequests, Omit
VARIABLES prompts, result, plans, saves, version, offer, readers, opened, answer

store == <<prompts, result, plans, saves, version>>
lookup == <<offer, readers, opened, answer>>
vars == <<store, lookup>>

Gen == Len(prompts)
Rev == Len(saves) + 1
Done == IF Rev = 1 THEN FALSE ELSE saves[Rev - 1].done
Covered == IF Rev = 1 THEN 0 ELSE plans[saves[Rev - 1].by].token
Pending == [kind |-> "pending", turn |-> 0]
Snapshot == [rev |-> Rev, gen |-> Gen, outcome |-> result.kind]

Init ==
    /\ prompts = <<>>
    /\ result = Pending
    /\ plans = [w \in Writers |-> [expect |-> 0, token |-> 0]]
    /\ saves = <<>>
    /\ version = 1
    /\ offer = [stamp |-> 0, snapshot |-> Snapshot]
    /\ readers = <<>>
    /\ opened = <<>>
    /\ answer = <<>>

Submit(w) ==
    /\ ~Done
    /\ Gen < MaxRequests
    /\ prompts' = Append(prompts, w)
    /\ result' = Pending
    /\ version' = version + 1
    /\ UNCHANGED <<plans, saves, lookup>>

\* Any previous callback can arrive, even after an intervening Submit.
Finish(turn, kind) ==
    /\ ~Done
    /\ result = Pending
    /\ (turn = Gen \/ Omit = "reply")
    /\ result' = [kind |-> kind, turn |-> turn]
    /\ version' = IF Omit = "replyStamp" THEN version ELSE version + 1
    /\ UNCHANGED <<prompts, plans, saves, lookup>>

\* Each writer can prepare one command. Token 0 means an unlinked manual save.
Prepare(w, token) ==
    /\ ~Done
    /\ plans[w].expect = 0
    /\ token = 0 \/ (Gen > 0 /\ prompts[Gen] = w)
    /\ plans' = [plans EXCEPT ![w] = [expect |-> Rev, token |-> token]]
    /\ UNCHANGED <<prompts, result, saves, version, lookup>>

Save(w, done, evidence, hasNext) ==
    /\ ~Done
    /\ plans[w].expect > 0
    /\ \A i \in DOMAIN saves : saves[i].by # w
    /\ (plans[w].expect = Rev \/ Omit = "expect")
    /\ (plans[w].token \in {0, Gen} \/ Omit = "token")
    \* A stale writer may have the right revision even after a new prompt.
    /\ (~done \/ plans[w].token = Gen \/ Covered = Gen \/ Omit = "close")
    /\ IF done THEN (evidence \/ Omit = "evidence") /\ ~hasNext
               ELSE hasNext
    /\ saves' = Append(saves, [by |-> w, atGen |-> Gen, done |-> done,
                               proof |-> evidence, next |-> hasNext])
    /\ version' = version + 1
    /\ UNCHANGED <<prompts, result, plans, lookup>>

Offer ==
    /\ ~Done
    /\ offer.stamp = 0
    /\ offer' = [stamp |-> version, snapshot |-> Snapshot]
    /\ UNCHANGED <<store, readers, opened, answer>>

\* Two processes from the same receiving session may read a live reference
\* before either consumes it. "verified" abstracts the file and policy checks.
Read(verified) ==
    /\ offer.stamp = version
    /\ Len(opened) = 0
    /\ Len(readers) < 2
    /\ readers' = Append(readers, [verified |-> verified, action |->
                     verified /\ (Covered = Gen \/ Omit = "coverage")])
    /\ UNCHANGED <<store, offer, opened, answer>>

\* The reference can be one entry of a menu. The user's answer to the menu is a
\* prompt of the receiving session and begins a note of its own.
Answer ==
    /\ offer.stamp > 0
    /\ Len(opened) = 0
    /\ answer = <<>>
    /\ answer' = <<"reader">>
    /\ UNCHANGED <<store, offer, readers, opened>>

\* Any other session can take up that note as a task before the choice is made.
Join ==
    /\ answer = <<"reader">>
    /\ answer' = Append(answer, "other")
    /\ UNCHANGED <<store, offer, readers, opened>>

Folds == answer = <<"reader">> \/ (Omit = "own" /\ answer # <<>>)

\* The last transaction both rechecks and consumes. Record facts at that
\* instant for the invariants, independent of subsequent changes to the task.
Take(i) ==
    /\ (Len(opened) = 0 \/ Omit = "consume")
    /\ (offer.stamp = version \/ Omit = "stamp")
    /\ offer.snapshot.rev = Rev
    /\ opened' = Append(opened, [snapshot |-> Snapshot, covered |-> Covered,
                                  reader |-> readers[i]])
    /\ readers' = SubSeq(readers, 1, i - 1) \o SubSeq(readers, i + 1, Len(readers))
    /\ UNCHANGED <<plans, saves, offer>>

Consume(i) ==
    /\ ~Folds
    /\ Take(i)
    /\ UNCHANGED <<prompts, result, version, answer>>

\* The same open, which also moves the answer to the task it chose. There it is
\* a request like any other, so the checkpoint before it no longer covers all.
Pick(i) ==
    /\ Folds
    /\ Gen + Len(answer) <= MaxRequests
    /\ Take(i)
    /\ prompts' = prompts \o answer
    /\ result' = Pending
    /\ version' = version + 1
    /\ answer' = <<>>

Next ==
    \/ \E w \in Writers : Submit(w)
    \/ \E t \in 1..Gen, k \in {"answered", "interrupted"} : Finish(t, k)
    \/ \E w \in Writers, t \in {0, Gen} : Prepare(w, t)
    \/ \E w \in Writers, d, e, n \in BOOLEAN : Save(w, d, e, n)
    \/ Offer
    \/ \E ok \in BOOLEAN : Read(ok)
    \/ Answer
    \/ Join
    \/ \E i \in DOMAIN readers : Consume(i) \/ Pick(i)

Spec == Init /\ [][Next]_vars

\* policy: turn.latest
ReplyCurrent == result = Pending \/ result.turn = Gen
\* policy: save.expect
RevisionCAS == \A i \in DOMAIN saves : plans[saves[i].by].expect = i
\* policy: save.turn
TurnCurrent == \A i \in DOMAIN saves :
    plans[saves[i].by].token \in {0, saves[i].atGen}
\* policy: save.next, done.terminal
DoneWithEvidence == \A i \in DOMAIN saves :
    saves[i].done => (saves[i].proof /\ ~saves[i].next /\ i = Len(saves))
\* policy: save.tokenless-done
ClosedCurrent == \A i \in DOMAIN saves :
    saves[i].done =>
        \/ plans[saves[i].by].token = saves[i].atGen
        \/ i > 1 /\ plans[saves[i-1].by].token = saves[i].atGen
\* policy: open.rechecks
FreshOpen == \A i \in DOMAIN opened : opened[i].snapshot = offer.snapshot
\* policy: lookup.single-use
SingleUse == Len(opened) <= 1
\* policy: save.tokenless
ActionCovered == \A i \in DOMAIN opened :
    LET o == opened[i] IN
        o.reader.action => o.reader.verified /\ o.covered = o.snapshot.gen
\* policy: pick.own-turns
OwnTurns == \A i \in DOMAIN prompts : prompts[i] # "other"
=============================================================================
