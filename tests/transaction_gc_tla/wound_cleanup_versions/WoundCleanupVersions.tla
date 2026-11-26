------------------------- MODULE WoundCleanupVersions -------------------------
(* What a wounded transaction's cleanup may do to a granule's version.

   One granule with a home value and a version. Transaction ids are
   timestamps; 1 is the oldest. A transaction may read the granule, may
   acquire it for writing, and then commits: it validates the version it
   recorded, begins its terminal commit, installs its staged write into the
   home, bumps the version and releases.

   Conflicts (requester t, holder h):
     ReadLocks (wound-wait, `lock_table.rs`): the holders are the writer and,
       for a write, the other readers. An older t wounds a younger h; a
       younger t waits. A holder in its terminal commit is never wounded: an
       older t waits for it.
     ~ReadLocks (`LockBased`): the only holder is the writer. An older t
       wounds it; a younger t is refused; an older t is refused by a holder in
       its terminal commit.
   A wound is lazy, like the runtime: the victim loses its locks at once and
   cleans up in a later step of its own.

   The question: `BumpWounded` is the runtime before 2026-11-26, where the
   victim's cleanup bumps the version of what it had acquired for writing.
   The wounder recorded the version when it was granted, so the bump fails
   its validation although no commit intervened. Without the bump the
   wounder's record stays valid; that is safe because a write is staged in
   the transaction until its terminal commit, so the victim changed no home.
   `EarlyInstall` and `WoundTerminal` remove that premise and show what it
   carries. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Txns,
          ReadLocks,     \* TRUE: wound-wait; FALSE: LockBased
          BumpWounded,   \* control: a wounded victim's cleanup bumps the version
          EarlyInstall,  \* control: a write reaches the home when it is acquired
          WoundTerminal  \* control: a holder in its terminal commit can be wounded

None == 0

VARIABLES pc,        \* "run", "wounded", "terminal", "done", "aborted"
          owner,     \* the writer, or None
          readers,   \* read-lock holders (ReadLocks only; a writer is one too)
          rv,        \* recorded read version + 1, or 0
          recAt,     \* number of commits when the version was recorded
          hasSeen, seen,   \* the value a transaction read from the home
          writes,    \* the transaction acquired the granule for writing
          woundedBy, \* the wounder, or None
          ver, home, committed, commits,
          bad

vars == <<pc, owner, readers, rv, recAt, hasSeen, seen, writes, woundedBy,
          ver, home, committed, commits, bad>>

Init ==
    /\ pc = [t \in Txns |-> "run"]
    /\ owner = None
    /\ readers = {}
    /\ rv = [t \in Txns |-> 0]
    /\ recAt = [t \in Txns |-> 0]
    /\ hasSeen = [t \in Txns |-> FALSE]
    /\ seen = [t \in Txns |-> None]
    /\ writes = [t \in Txns |-> FALSE]
    /\ woundedBy = [t \in Txns |-> None]
    /\ ver = 0
    /\ home = None
    /\ committed = None
    /\ commits = 0
    /\ bad = [dirty |-> FALSE, spurious |-> FALSE, wounder_won |-> FALSE]

Terminal(h) == pc[h] = "terminal"
Woundable(t, h) == t < h /\ (WoundTerminal \/ ~Terminal(h))

\* The home after `t` gives up a write it installed early.
Restored(t) == IF EarlyInstall /\ home = t THEN committed ELSE home

\* An abort the transaction decides itself (refused, or failed validation).
\* It still bumps the version of what it acquired for writing.
Abort(t) ==
    /\ pc' = [pc EXCEPT ![t] = "aborted"]
    /\ owner' = IF owner = t THEN None ELSE owner
    /\ readers' = readers \ {t}
    /\ ver' = IF writes[t] THEN ver + 1 ELSE ver
    /\ home' = Restored(t)
    /\ UNCHANGED <<rv, recAt, hasSeen, seen, writes, woundedBy, committed, commits>>

\* A failed version check. It is spurious when no commit happened since the
\* version was recorded.
Conflict(t) ==
    /\ bad' = [bad EXCEPT !.spurious = @ \/ recAt[t] = commits]
    /\ Abort(t)

Refused(t) == Abort(t) /\ UNCHANGED bad

\* Wound `h` for `t`: `h` loses its locks now and cleans up later.
Wound(t, h) ==
    /\ pc' = [pc EXCEPT ![h] = "wounded"]
    /\ woundedBy' = [woundedBy EXCEPT ![h] = t]
    /\ owner' = IF owner = h THEN None ELSE owner
    /\ readers' = readers \ {h}

RecordVersion(t) ==
    /\ rv' = [rv EXCEPT ![t] = IF @ = 0 THEN ver + 1 ELSE @]
    /\ recAt' = [recAt EXCEPT ![t] = IF rv[t] = 0 THEN commits ELSE @]

AcquireRead(t) ==
    /\ pc[t] = "run" /\ rv[t] = 0
    /\ \/ /\ owner \in {None, t}
          /\ readers' = IF ReadLocks THEN readers \cup {t} ELSE readers
          /\ RecordVersion(t)
          /\ UNCHANGED <<pc, owner, woundedBy, hasSeen, seen, writes, ver, home,
                         committed, commits, bad>>
       \/ /\ owner \notin {None, t} /\ Woundable(t, owner)
          \* The victim's write lock was the only conflict: wound and grant.
          /\ pc' = [pc EXCEPT ![owner] = "wounded"]
          /\ woundedBy' = [woundedBy EXCEPT ![owner] = t]
          /\ owner' = None
          /\ readers' = IF ReadLocks THEN (readers \ {owner}) \cup {t} ELSE readers
          /\ RecordVersion(t)
          /\ UNCHANGED <<hasSeen, seen, writes, ver, home, committed, commits, bad>>
       \/ /\ owner \notin {None, t} /\ ~Woundable(t, owner) /\ ~ReadLocks
          /\ Refused(t)
       \* ReadLocks and not woundable: wait (no step).

Holders(t) == ({owner} \ {None, t}) \cup (IF ReadLocks THEN readers \ {t} ELSE {})

AcquireWrite(t) ==
    /\ pc[t] = "run" /\ ~writes[t]
    /\ IF rv[t] # 0 /\ rv[t] # ver + 1
       THEN Conflict(t)
       ELSE \/ /\ Holders(t) = {}
               /\ owner' = t
               /\ readers' = IF ReadLocks THEN readers \cup {t} ELSE readers
               /\ writes' = [writes EXCEPT ![t] = TRUE]
               /\ home' = IF EarlyInstall THEN t ELSE home
               /\ RecordVersion(t)
               /\ UNCHANGED <<pc, woundedBy, hasSeen, seen, ver, committed, commits, bad>>
            \/ \* A terminal holder first (`check_terminal_owner_conflict`),
               \* then one victim per step; the requester retries.
               /\ \A h \in Holders(t) : ~(Terminal(h) /\ t < h) \/ WoundTerminal
               /\ \E h \in Holders(t) :
                    /\ Woundable(t, h)
                    /\ Wound(t, h)
               /\ UNCHANGED <<rv, recAt, hasSeen, seen, writes, ver, home, committed,
                              commits, bad>>
            \/ /\ ~ReadLocks /\ Holders(t) # {}
               /\ \A h \in Holders(t) : ~Woundable(t, h)
               /\ Refused(t)

\* Read the home under the recorded version. A lock-based read is excluded
\* by a foreign writer (`READS_EXCLUDE_COMMITTER`).
ReadValue(t) ==
    /\ pc[t] = "run" /\ rv[t] # 0 /\ ~hasSeen[t]
    /\ IF owner \notin {None, t}
       THEN Refused(t)
       ELSE IF rv[t] # ver + 1
       THEN Conflict(t)
       ELSE /\ hasSeen' = [hasSeen EXCEPT ![t] = TRUE]
            /\ seen' = [seen EXCEPT ![t] = home]
            /\ UNCHANGED <<pc, owner, readers, rv, recAt, writes, woundedBy, ver, home,
                           committed, commits, bad>>

\* Commit validation, then the terminal commit begins. The certification
\* permit makes commits of this granule exclusive.
BeginTerminal(t) ==
    /\ pc[t] = "run" /\ rv[t] # 0
    /\ \A u \in Txns : ~Terminal(u)
    /\ IF owner \notin {None, t}
       THEN Refused(t)
       ELSE IF rv[t] # ver + 1
       THEN Conflict(t)
       ELSE /\ pc' = [pc EXCEPT ![t] = "terminal"]
            /\ bad' = [bad EXCEPT
                 !.dirty = @ \/ (hasSeen[t] /\ seen[t] # committed /\ seen[t] # t),
                 !.wounder_won = @ \/ \E h \in Txns :
                                        woundedBy[h] = t /\ pc[h] = "aborted"]
            /\ UNCHANGED <<owner, readers, rv, recAt, hasSeen, seen, writes, woundedBy,
                           ver, home, committed, commits>>

Install(t) ==
    /\ Terminal(t) /\ writes[t] /\ home # t
    /\ home' = t
    /\ UNCHANGED <<pc, owner, readers, rv, recAt, hasSeen, seen, writes, woundedBy,
                   ver, committed, commits, bad>>

Finish(t) ==
    /\ Terminal(t) /\ (writes[t] => home = t)
    /\ pc' = [pc EXCEPT ![t] = "done"]
    /\ committed' = IF writes[t] THEN t ELSE committed
    /\ ver' = IF writes[t] THEN ver + 1 ELSE ver
    /\ commits' = IF writes[t] THEN commits + 1 ELSE commits
    /\ owner' = IF owner = t THEN None ELSE owner
    /\ readers' = readers \ {t}
    /\ UNCHANGED <<rv, recAt, hasSeen, seen, writes, woundedBy, home, bad>>

\* The victim notices the wound and cleans up. It holds no lock any more.
Cleanup(h) ==
    /\ pc[h] = "wounded"
    /\ pc' = [pc EXCEPT ![h] = "aborted"]
    /\ ver' = IF BumpWounded /\ writes[h] THEN ver + 1 ELSE ver
    /\ home' = Restored(h)
    /\ UNCHANGED <<owner, readers, rv, recAt, hasSeen, seen, writes, woundedBy,
                   committed, commits, bad>>

Finished == \A t \in Txns : pc[t] \in {"done", "aborted"}

Next ==
    \/ \E t \in Txns : \/ AcquireRead(t) \/ AcquireWrite(t) \/ ReadValue(t)
                       \/ BeginTerminal(t) \/ Install(t) \/ Finish(t) \/ Cleanup(t)
    \/ Finished /\ UNCHANGED vars

Spec == Init /\ [][Next]_vars

Safe ==
    /\ owner # None => pc[owner] \in {"run", "terminal"}
    /\ \A t \in readers : pc[t] \in {"run", "terminal"}
    /\ (ReadLocks /\ owner # None) => readers = {owner}
    \* Staging: the home differs from the committed value only inside a
    \* terminal commit.
    /\ home # committed => (owner # None /\ Terminal(owner))

\* A committed transaction read the value that was committed at its commit.
NoDirtyRead == ~bad.dirty

\* No version check fails unless a commit changed the granule in between.
NoSpuriousConflict == ~bad.spurious

\* Wound-wait: the oldest transaction is never aborted.
OldestNeverAborts == pc[1] # "aborted"

\* Witness (must be violated): a wounder passes its commit validation after
\* its victim cleaned up.
NoWounderWin == ~bad.wounder_won
===============================================================================
