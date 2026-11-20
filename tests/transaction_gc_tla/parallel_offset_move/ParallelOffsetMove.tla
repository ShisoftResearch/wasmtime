---------------------------- MODULE ParallelOffsetMove ----------------------------
(***************************************************************************)
(* ParallelSnapshot marking under the offset moving epoch (item E).        *)
(*                                                                         *)
(* A coordinator job with worker claims traces a fixed logical E graph by  *)
(* reading its physical backing generation `jobView`. Completed marks are  *)
(* logical identities, imported idempotently into the durable collector.   *)
(* An exclusive relocation (the unfinished-trace rebind) copies the whole  *)
(* E inventory to a fresh generation, seals it, and later retires the old  *)
(* generation, whose storage may then be reused. A crash drops all         *)
(* volatile state (job, worker frontier, completed marks).                 *)
(*                                                                         *)
(* The safe hand-off (`quiesce_for_relocation`) lets a relocation begin    *)
(* only when no job runs: a running job is joined first, and its completed *)
(* marks are kept, because a move preserves logical identities. Restarted  *)
(* jobs read the backing selected by the latest seal.                      *)
(*                                                                         *)
(* With Interleave, application commits run while marking (never during a  *)
(* move) and publish new objects reachable from the root; the shared F     *)
(* closing keeps the union of E marks and objects published since E. The   *)
(* completion epoch then moves the survivors.                              *)
(***************************************************************************)
EXTENDS Integers, FiniteSets

CONSTANTS MaxMoves, MaxCrashes, Interleave,
          \* Fault switches (all FALSE in the safe configurations).
          NoJoin, StaleRestartView, KeepCancelledMarks, CommitDuringMove,
          ForgetPublished

VARIABLES
    phase,      \* "Roots" (marking/importing), "Marked", "Complete"
    bk,         \* backing generation selected by the latest seal
    valid,      \* generation -> storage still holds intact E records
    oldGen,     \* generation awaiting retirement after a seal, or -1
    moving,     \* an exclusive move is between Begin and Seal
    job,        \* "none", "running", "finished"
    jobView,    \* generation the running job's views read
    seen, pending, inflight,
    marks,      \* completed mark set of a finished job (volatile)
    imported,   \* durable imported marks
    published,  \* objects published by commits since E (durable)
    onBacking,  \* published objects held by the selected backing
    copy,       \* published objects copied by the move in progress
    late,       \* objects published after the F closing (not this cycle's)
    survivors,  \* survivors fixed by the F closing
    badRead,    \* some worker read a retired generation
    keptAcrossMove, \* witness: a finished job's marks survived a move
    moves, crashes

vars == <<phase, bk, valid, oldGen, moving, job, jobView, seen, pending, inflight,
          marks, imported, published, onBacking, copy, late, survivors, badRead,
          keptAcrossMove, moves, crashes>>

\* The fixed logical E graph: a root cycle 1 -> 2 -> 3 -> 1 and an E object 4
\* that is unreachable (it points into the cycle). Commits publish objects 5
\* and 6, during marking or after the cycle completed.
Objects == 1..4
Roots == {1}
Edges == [o \in Objects |-> CASE o = 1 -> {2} [] o = 2 -> {3} [] o = 3 -> {1} [] o = 4 -> {1}]
NewObjects == {5, 6}

Gens == 0..MaxMoves + 1

RECURSIVE ReachFrom(_, _)
ReachFrom(s, n) == IF n = 0 THEN s
                   ELSE ReachFrom(s \cup UNION {Edges[o] : o \in s}, n - 1)
EReach == ReachFrom(Roots, Cardinality(Objects))

Init ==
    /\ phase = "Roots"
    /\ bk = 0
    /\ valid = [g \in Gens |-> g = 0]
    /\ oldGen = -1
    /\ moving = FALSE
    /\ job = "none" /\ jobView = 0
    /\ seen = {} /\ pending = {} /\ inflight = {}
    /\ marks = {} /\ imported = {} /\ published = {} /\ survivors = {}
    /\ onBacking = {} /\ copy = {} /\ late = {}
    /\ badRead = FALSE /\ keptAcrossMove = FALSE
    /\ moves = 0 /\ crashes = 0

----------------------------------------------------------------------------
(* Parallel marking. *)

Start ==
    /\ phase = "Roots" /\ job = "none" /\ ~moving
    /\ job' = "running"
    /\ jobView' = IF StaleRestartView /\ moves > 0 THEN bk - 1 ELSE bk
    /\ seen' = Roots /\ pending' = Roots /\ inflight' = {}
    /\ UNCHANGED <<phase, bk, valid, oldGen, moving, marks, imported, published, survivors, badRead, keptAcrossMove, moves, crashes, onBacking, copy, late>>

Claim(o) ==
    /\ job = "running" /\ o \in pending
    /\ pending' = pending \ {o}
    /\ inflight' = inflight \cup {o}
    /\ UNCHANGED <<phase, bk, valid, oldGen, moving, job, jobView, seen, marks, imported, published, onBacking, copy, survivors, badRead, keptAcrossMove, moves, crashes, late>>

\* One worker reads object o's edges from its view's generation.
Scan(o) ==
    /\ job = "running" /\ o \in inflight
    /\ LET intact == valid[jobView]
           children == IF intact THEN Edges[o] ELSE Objects
       IN /\ badRead' = (badRead \/ ~intact)
          /\ pending' = pending \cup (children \ seen)
          /\ seen' = seen \cup children
    /\ inflight' = inflight \ {o}
    /\ UNCHANGED <<phase, bk, valid, oldGen, moving, job, jobView, marks, imported, published, onBacking, copy, survivors, keptAcrossMove, moves, crashes, late>>

Finish ==
    /\ job = "running" /\ pending = {} /\ inflight = {}
    /\ job' = "finished" /\ marks' = seen
    /\ UNCHANGED <<phase, bk, valid, oldGen, moving, jobView, seen, pending, inflight, imported, published, onBacking, copy, survivors, badRead, keptAcrossMove, moves, crashes, late>>

Import(m) ==
    /\ phase = "Roots" /\ job = "finished" /\ ~moving
    /\ m \in marks \ imported
    /\ imported' = imported \cup {m}
    /\ UNCHANGED <<phase, bk, valid, oldGen, moving, job, jobView, seen, pending, inflight, marks, published, onBacking, copy, survivors, badRead, keptAcrossMove, moves, crashes, late>>

\* finish_completed_import: discovered must equal the completed mark count.
FinishImport ==
    /\ phase = "Roots" /\ job = "finished" /\ ~moving
    /\ imported = marks
    /\ phase' = "Marked"
    /\ UNCHANGED <<bk, valid, oldGen, moving, job, jobView, seen, pending, inflight, marks, imported, published, onBacking, copy, survivors, badRead, keptAcrossMove, moves, crashes, late>>

----------------------------------------------------------------------------
(* Application commits (interleaved cycles only). *)

Commit(n) ==
    /\ Interleave
    /\ (~moving \/ CommitDuringMove)
    /\ n \in NewObjects \ published
    /\ published' = published \cup {n}
    /\ onBacking' = onBacking \cup {n}
    /\ late' = IF phase = "Complete" THEN late \cup {n} ELSE late
    /\ UNCHANGED <<phase, bk, valid, oldGen, moving, job, jobView, seen, pending, inflight, marks, imported, copy, survivors, badRead, keptAcrossMove, moves, crashes>>

\* Shared F closing: E marks plus everything published since E.
Close ==
    /\ phase = "Marked" /\ ~moving
    /\ phase' = "Complete"
    /\ survivors' = IF ForgetPublished THEN imported ELSE imported \cup published
    /\ UNCHANGED <<bk, valid, oldGen, moving, job, jobView, seen, pending, inflight, marks, imported, published, badRead, keptAcrossMove, moves, crashes, onBacking, copy, late>>

----------------------------------------------------------------------------
(* Exclusive relocation: unfinished-trace rebind (phase Roots, not          *)
(* interleaved) and the completion epoch (phase Complete).                  *)

\* quiesce_for_relocation: a running job is joined (Begin waits for Finish);
\* the faulty variants begin anyway or cancel and keep the partial frontier.
Quiesced == job # "running"

Begin ==
    /\ ~moving /\ oldGen = -1 /\ moves < MaxMoves
    /\ \/ phase = "Roots" /\ ~Interleave
       \/ phase = "Complete"
    /\ \/ /\ Quiesced \/ NoJoin
          /\ UNCHANGED <<job, marks, seen, pending, inflight>>
       \/ /\ KeepCancelledMarks /\ job = "running"
          /\ job' = "finished" /\ marks' = seen
          /\ pending' = {} /\ inflight' = {}
          /\ UNCHANGED seen
    /\ moving' = TRUE
    /\ valid' = [valid EXCEPT ![bk + 1] = TRUE]   \* reserve and copy
    /\ copy' = onBacking
    /\ UNCHANGED <<phase, bk, oldGen, jobView, imported, published, onBacking, survivors, badRead, keptAcrossMove, moves, crashes, late>>

\* One main seal selects the replacement backing (and rebinds E).
Seal ==
    /\ moving
    /\ moving' = FALSE
    /\ oldGen' = bk
    /\ bk' = bk + 1
    /\ moves' = moves + 1
    /\ keptAcrossMove' = (keptAcrossMove \/ (job = "finished" /\ phase = "Roots"))
    /\ onBacking' = copy
    /\ UNCHANGED <<phase, valid, job, jobView, seen, pending, inflight, marks, imported, published, copy, survivors, badRead, crashes, late>>

\* Retirement after RAM install: the old generation may be reused.
Retire ==
    /\ oldGen # -1 /\ ~moving
    /\ valid' = [valid EXCEPT ![oldGen] = FALSE]
    /\ oldGen' = -1
    /\ UNCHANGED <<phase, bk, moving, job, jobView, seen, pending, inflight, marks, imported, published, onBacking, copy, survivors, badRead, keptAcrossMove, moves, crashes, late>>

\* Crash: volatile marking state is lost; an unsealed copy is abandoned.
Crash ==
    /\ crashes < MaxCrashes
    /\ crashes' = crashes + 1
    /\ job' = "none" /\ seen' = {} /\ pending' = {} /\ inflight' = {}
    /\ marks' = {}
    /\ moving' = FALSE
    /\ valid' = IF moving THEN [valid EXCEPT ![bk + 1] = FALSE] ELSE valid
    /\ UNCHANGED <<phase, bk, oldGen, jobView, imported, published, onBacking, copy, survivors, badRead, keptAcrossMove, moves, late>>

\* A finished cycle with no move or retirement pending may stop (no deadlock).
Terminated == phase = "Complete" /\ ~moving /\ oldGen = -1 /\ UNCHANGED vars

Next ==
    \/ Terminated
    \/ Start \/ Finish \/ FinishImport \/ Close \/ Begin \/ Seal \/ Retire \/ Crash
    \/ \E o \in Objects : Claim(o) \/ Scan(o)
    \/ \E m \in Objects : Import(m)
    \/ \E n \in NewObjects : Commit(n)

Spec == Init /\ [][Next]_vars

----------------------------------------------------------------------------
(* Properties. *)

TypeOK ==
    /\ phase \in {"Roots", "Marked", "Complete"}
    /\ job \in {"none", "running", "finished"}
    /\ bk \in Gens /\ jobView \in Gens

\* No worker ever reads a generation whose storage was retired.
NoRetiredRead == ~badRead

\* Durable imported marks are exactly E-reachability once marking ends, and
\* never exceed it before.
MarksExact ==
    /\ imported \subseteq EReach
    /\ phase # "Roots" => imported = EReach

\* The F closing keeps every live object: E-reachable or published since E.
SurvivorsCoverLive ==
    phase = "Complete" => (EReach \cup (published \ late)) \subseteq survivors

\* Every published object is held by the selected backing once no move is
\* in progress (a commit during a move would be missing from its copy).
PublishedBacked == ~moving => published \subseteq onBacking

\* Liveness-shaped sanity: the selected backing is always intact.
SelectedIntact == valid[bk]

\* Witnesses (expected to be violated in the witness configurations).
NoKeptMarksWitness == ~(keptAcrossMove /\ phase # "Roots")
NoRestartAfterMoveWitness == ~(moves > 0 /\ job = "finished" /\ jobView = bk /\ jobView > 0 /\ oldGen = -1)
NoCompleteEpochWitness == ~(phase = "Complete" /\ moves > 0 /\ published # {} /\ oldGen = -1)
==============================================================================
