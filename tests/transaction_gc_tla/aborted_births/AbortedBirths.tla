---------------------------- MODULE AbortedBirths ----------------------------
(* Aborted promotions on persistent-offset addressing under MVCC (Zero, Undo,
   Redo). One object X (a workspace-shared volatile object, promoted in place:
   it keeps its ObjectId across attempts) and one durable parent P whose field
   names X's record. A promotion attempt i writes X's birth record R_i
   (predecessor null) durably, registers it in the RAM direct-chain registry,
   writes P (Zero: a new version record of P; Undo: P's home in place after
   its before-image; Redo: an after-image of P's home), and either reaches its
   commit point or fails before it and aborts in-process (MVCC terminal
   commit). Crashes may hit every step, recovery included.

   Rule B (design 2026-11-20, Phase 3b/3c notes): an aborted birth is garbage,
   not history.
   - In-process: the abort forgets the attempt's birth from the registry
     (the object has no committed member), so a re-promotion is a new root.
   - Recovery: a current member that is not committed, has a null predecessor
     and no successor (an orphan birth) is not part of the topology; this
     includes an object whose only root is such a birth.
   - GC: a body outside the registry is not selected by the next capture and
     its space is retired.
   See README.md. *)
EXTENDS Integers, FiniteSets

CONSTANTS Scheme, MaxAttempts, MaxCrashes, MaxGcs, MaxPins,
          BugKeepAbortedTail,      \* the abort keeps the aborted birth as X's registry tail
          BugRecoveryKeepsOrphans, \* recovery keeps uncommitted roots (pre-B behaviour)
          BugDropLonelyRoots,      \* recovery drops every root without a successor,
                                   \* committed or not
          BugReadRegistryTail      \* a reader resolves X through the registry tail, not
                                   \* through P's committed version

ASSUME Scheme \in {"Zero", "Undo", "Redo"}

Atts == 1..MaxAttempts
None == 0
NoImg == [att |-> 0, val |-> 0]

VARIABLES
  rec,        \* durable: [Atts -> BOOLEAN], X's birth body R_i is present
  lp,         \* durable: [Atts -> BOOLEAN], attempt i's commit point
  home,       \* durable (Undo/Redo): the record P's home names (0: null)
  undoImg,    \* durable (Undo): before-image [att, val] of P's home, NoImg if none
  redoImg,    \* durable (Redo): after-image [att, val] of P's home, NoImg if none
  lpTs,       \* ghost: commit stamp of attempt i (0: none)
  clock,
  cur,        \* RAM: the attempt in flight (0: none); one Store, one writer
  next,       \* next attempt id
  phase,      \* RAM: phase of the attempt in flight
  outcome,    \* RAM: [Atts -> {"none", "pending", "committed", "aborted"}]
  reg,        \* RAM: X's members in the direct-chain registry
  xVol,       \* X exists as a promotable volatile object (its id is allocatable)
  quarantined,\* RAM: the Store needs recovery (registration refused or outcome unknown)
  recovering, repaired, recFailed,
  pin,        \* RAM: snapshot stamp, or -1
  crashes, gcs, pins,
  badRead,                         \* violation flag
  abortedDurable, dropped, wReclaimOrphan  \* ghosts / witness flags

vars == <<rec, lp, home, undoImg, redoImg, lpTs, clock, cur, next, phase, outcome,
          reg, xVol, quarantined, recovering, repaired, recFailed, pin, crashes,
          gcs, pins, badRead, abortedDurable, dropped, wReclaimOrphan>>

\* At most one attempt commits (afterwards X is persistent and not promoted).
Committed == {i \in Atts : lp[i]}
CommittedRef == IF Committed = {} THEN None ELSE CHOOSE i \in Committed : TRUE
Orphans == {i \in Atts : rec[i] /\ ~lp[i] /\ i \notin reg /\ i # cur}
InFlight == cur # 0

TypeOK ==
  /\ rec \in [Atts -> BOOLEAN] /\ lp \in [Atts -> BOOLEAN]
  /\ home \in 0..MaxAttempts
  /\ undoImg \in [att : 0..MaxAttempts, val : 0..MaxAttempts]
  /\ redoImg \in [att : 0..MaxAttempts, val : 0..MaxAttempts]
  /\ cur \in 0..MaxAttempts /\ next \in 1..(MaxAttempts + 1)
  /\ phase \in {"idle", "staged", "published", "registered", "written", "committed"}
  /\ outcome \in [Atts -> {"none", "pending", "committed", "aborted"}]
  /\ reg \subseteq Atts
  /\ Cardinality(Committed) <= 1

Init ==
  /\ rec = [i \in Atts |-> FALSE] /\ lp = [i \in Atts |-> FALSE]
  /\ home = None /\ undoImg = NoImg /\ redoImg = NoImg
  /\ lpTs = [i \in Atts |-> 0] /\ clock = 0
  /\ cur = 0 /\ next = 1 /\ phase = "idle"
  /\ outcome = [i \in Atts |-> "none"] /\ reg = {}
  /\ xVol = TRUE /\ quarantined = FALSE
  /\ recovering = FALSE /\ repaired = FALSE /\ recFailed = FALSE
  /\ pin = -1 /\ crashes = 0 /\ gcs = 0 /\ pins = 0
  /\ badRead = FALSE /\ abortedDurable = {} /\ dropped = {} /\ wReclaimOrphan = FALSE

Running == ~recovering /\ ~recFailed

\* ------------------------------------------------------------ the promotion
Begin ==
  /\ Running /\ ~quarantined /\ ~InFlight /\ xVol /\ next <= MaxAttempts
  /\ cur' = next /\ next' = next + 1 /\ phase' = "staged"
  /\ outcome' = [outcome EXCEPT ![next] = "pending"]
  /\ UNCHANGED <<rec, lp, home, undoImg, redoImg, lpTs, clock, reg, xVol, quarantined,
                 recovering, repaired, recFailed, pin, crashes, gcs, pins, badRead,
                 abortedDurable, dropped, wReclaimOrphan>>

\* R_cur (and, under Zero, P's new version naming it) is durable.
Publish ==
  /\ Running /\ InFlight /\ phase = "staged"
  /\ rec' = [rec EXCEPT ![cur] = TRUE] /\ phase' = "published"
  /\ UNCHANGED <<lp, home, undoImg, redoImg, lpTs, clock, cur, next, outcome, reg, xVol,
                 quarantined, recovering, repaired, recFailed, pin, crashes, gcs, pins,
                 badRead, abortedDurable, dropped, wReclaimOrphan>>

\* install_direct_chain_members: a birth names no predecessor, so the
\* registry's tail check refuses it when X already has a member; the body is
\* durable already, so the refusal quarantines the Store.
Register ==
  /\ Running /\ InFlight /\ phase = "published"
  /\ IF reg = {}
       THEN /\ reg' = {cur} /\ phase' = "registered" /\ UNCHANGED quarantined
       ELSE /\ quarantined' = TRUE /\ UNCHANGED <<reg, phase>>
  /\ UNCHANGED <<rec, lp, home, undoImg, redoImg, lpTs, clock, cur, next, outcome, xVol,
                 recovering, repaired, recFailed, pin, crashes, gcs, pins, badRead,
                 abortedDurable, dropped, wReclaimOrphan>>

\* A failure between the publication and its registration: outcome unknown.
FailUnregistered ==
  /\ Running /\ InFlight /\ phase = "published" /\ ~quarantined
  /\ quarantined' = TRUE
  /\ UNCHANGED <<rec, lp, home, undoImg, redoImg, lpTs, clock, cur, next, phase, outcome,
                 reg, xVol, recovering, repaired, recFailed, pin, crashes, gcs, pins,
                 badRead, abortedDurable, dropped, wReclaimOrphan>>

\* P's update: Undo logs the before-image, then writes the home in place;
\* Redo logs the after-image; Zero published P's version with R_cur.
Write ==
  /\ Running /\ InFlight /\ phase = "registered" /\ ~quarantined
  /\ CASE Scheme = "Undo" -> /\ undoImg' = [att |-> cur, val |-> home] /\ home' = cur
                             /\ UNCHANGED redoImg
       [] Scheme = "Redo" -> /\ redoImg' = [att |-> cur, val |-> cur]
                             /\ UNCHANGED <<home, undoImg>>
       [] OTHER -> UNCHANGED <<home, undoImg, redoImg>>
  /\ phase' = "written"
  /\ UNCHANGED <<rec, lp, lpTs, clock, cur, next, outcome, reg, xVol, quarantined,
                 recovering, repaired, recFailed, pin, crashes, gcs, pins, badRead,
                 abortedDurable, dropped, wReclaimOrphan>>

Lp ==
  /\ Running /\ InFlight /\ phase = "written" /\ ~quarantined
  /\ lp' = [lp EXCEPT ![cur] = TRUE] /\ clock' = clock + 1
  /\ lpTs' = [lpTs EXCEPT ![cur] = clock + 1]
  /\ outcome' = [outcome EXCEPT ![cur] = "committed"]
  /\ xVol' = FALSE /\ phase' = "committed"
  /\ UNCHANGED <<rec, home, undoImg, redoImg, cur, next, reg, quarantined, recovering,
                 repaired, recFailed, pin, crashes, gcs, pins, badRead, abortedDurable,
                 dropped, wReclaimOrphan>>

\* Undo retires the before-image; Redo installs the image into the home.
Finish ==
  /\ Running /\ InFlight /\ phase = "committed"
  /\ CASE Scheme = "Undo" -> /\ undoImg' = NoImg /\ UNCHANGED <<home, redoImg>>
       [] Scheme = "Redo" -> /\ home' = redoImg.val /\ redoImg' = NoImg
                             /\ UNCHANGED undoImg
       [] OTHER -> UNCHANGED <<home, undoImg, redoImg>>
  /\ cur' = 0 /\ phase' = "idle"
  /\ UNCHANGED <<rec, lp, lpTs, clock, next, outcome, reg, xVol, quarantined, recovering,
                 repaired, recFailed, pin, crashes, gcs, pins, badRead, abortedDurable,
                 dropped, wReclaimOrphan>>

\* MVCC terminal commit: a failure after the durable publication and before the
\* commit point aborts in-process. Undo restores the home; Redo drops the image.
\* Rule B: the registry forgets the birth (X has no committed member).
Fail ==
  /\ Running /\ InFlight /\ phase \in {"registered", "written"} /\ ~quarantined
  /\ outcome' = [outcome EXCEPT ![cur] = "aborted"]
  /\ IF Scheme = "Undo" /\ phase = "written"
       THEN /\ home' = undoImg.val /\ undoImg' = NoImg
       ELSE UNCHANGED <<home, undoImg>>
  /\ IF Scheme = "Redo" THEN redoImg' = NoImg ELSE UNCHANGED redoImg
  /\ reg' = IF BugKeepAbortedTail THEN reg ELSE reg \ {cur}
  /\ abortedDurable' = abortedDurable \cup {cur}
  /\ cur' = 0 /\ phase' = "idle"
  /\ UNCHANGED <<rec, lp, lpTs, clock, next, xVol, quarantined, recovering, repaired,
                 recFailed, pin, crashes, gcs, pins, badRead, dropped, wReclaimOrphan>>

\* ------------------------------------------------------------ crash, recovery
\* RAM is lost. The volatile X dies; its id is allocatable again while it has
\* no committed record (the allocation frontier counts committed records only).
Crash ==
  /\ crashes < MaxCrashes /\ ~recFailed
  /\ crashes' = crashes + 1
  /\ cur' = 0 /\ phase' = "idle" /\ outcome' = [i \in Atts |-> "none"] /\ reg' = {}
  /\ quarantined' = FALSE /\ recovering' = TRUE /\ repaired' = FALSE /\ pin' = -1
  /\ xVol' = (Committed = {})
  /\ UNCHANGED <<rec, lp, home, undoImg, redoImg, lpTs, clock, next, recFailed, gcs,
                 pins, badRead, abortedDurable, dropped, wReclaimOrphan>>

\* Durable repairs (a crash may follow): Undo rolls back an uncommitted
\* before-image; Redo replays a committed after-image and drops an uncommitted one.
RecoverRepair ==
  /\ recovering /\ ~repaired /\ ~recFailed
  /\ CASE Scheme = "Undo" ->
          /\ IF undoImg # NoImg /\ ~lp[undoImg.att] THEN home' = undoImg.val
             ELSE UNCHANGED home
          /\ undoImg' = NoImg /\ UNCHANGED redoImg
       [] Scheme = "Redo" ->
          /\ IF redoImg # NoImg /\ lp[redoImg.att] THEN home' = redoImg.val
             ELSE UNCHANGED home
          /\ redoImg' = NoImg /\ UNCHANGED undoImg
       [] OTHER -> UNCHANGED <<home, undoImg, redoImg>>
  /\ repaired' = TRUE
  /\ UNCHANGED <<rec, lp, lpTs, clock, cur, next, phase, outcome, reg, xVol, quarantined,
                 recovering, recFailed, pin, crashes, gcs, pins, badRead, abortedDurable,
                 dropped, wReclaimOrphan>>

\* Topology (RAM only): every birth has a null predecessor and no successor.
RecoverInstall ==
  /\ recovering /\ repaired /\ ~recFailed
  /\ LET roots == {i \in Atts : rec[i]}
         kept == IF BugRecoveryKeepsOrphans THEN roots
                 ELSE IF BugDropLonelyRoots THEN {}
                 ELSE {i \in roots : lp[i]}
     IN IF Cardinality(kept) > 1
          THEN /\ recFailed' = TRUE      \* "forked chain: multiple physical roots"
               /\ UNCHANGED <<reg, recovering, outcome, dropped>>
          ELSE /\ reg' = kept /\ recovering' = FALSE
               /\ outcome' = [i \in Atts |-> IF i \in kept
                                              THEN IF lp[i] THEN "committed" ELSE "aborted"
                                              ELSE "none"]
               /\ dropped' = dropped \cup (roots \ kept)
               /\ UNCHANGED recFailed
  /\ UNCHANGED <<rec, lp, home, undoImg, redoImg, lpTs, clock, cur, next, phase, xVol,
                 quarantined, repaired, pin, crashes, gcs, pins, badRead, abortedDurable,
                 wReclaimOrphan>>

\* ------------------------------------------------------------ GC
\* A cycle (no commit in flight): the capture selects the registry's members;
\* the seal's retirement frees every body it did not select.
Reclaim ==
  /\ Running /\ ~quarantined /\ ~InFlight /\ gcs < MaxGcs
  /\ gcs' = gcs + 1
  /\ rec' = [i \in Atts |-> rec[i] /\ i \in reg]
  /\ wReclaimOrphan' = (wReclaimOrphan \/ Orphans # {})
  /\ UNCHANGED <<lp, home, undoImg, redoImg, lpTs, clock, cur, next, phase, outcome, reg,
                 xVol, quarantined, recovering, repaired, recFailed, pin, crashes, pins,
                 badRead, abortedDurable, dropped>>

\* ------------------------------------------------------------ snapshots
PinBegin ==
  /\ Running /\ pin = -1 /\ pins < MaxPins
  /\ pin' = clock /\ pins' = pins + 1
  /\ UNCHANGED <<rec, lp, home, undoImg, redoImg, lpTs, clock, cur, next, phase, outcome,
                 reg, xVol, quarantined, recovering, repaired, recFailed, crashes, gcs,
                 badRead, abortedDurable, dropped, wReclaimOrphan>>

\* Read P's field at the snapshot, then X's record it names. The record must be
\* present, committed and born at or before the snapshot.
SnapshotRef ==
  IF \E i \in Committed : lpTs[i] <= pin THEN CHOOSE i \in Committed : TRUE ELSE None
PinRead ==
  /\ Running /\ pin # -1
  /\ LET r == IF BugReadRegistryTail
                THEN IF reg = {} THEN None ELSE CHOOSE i \in reg : TRUE
                ELSE SnapshotRef
     IN badRead' = (badRead \/ (r # None /\ ~(rec[r] /\ lp[r] /\ lpTs[r] <= pin)))
  /\ UNCHANGED <<rec, lp, home, undoImg, redoImg, lpTs, clock, cur, next, phase, outcome,
                 reg, xVol, quarantined, recovering, repaired, recFailed, pin, crashes,
                 gcs, pins, abortedDurable, dropped, wReclaimOrphan>>

PinEnd ==
  /\ pin # -1 /\ pin' = -1
  /\ UNCHANGED <<rec, lp, home, undoImg, redoImg, lpTs, clock, cur, next, phase, outcome,
                 reg, xVol, quarantined, recovering, repaired, recFailed, crashes, gcs,
                 pins, badRead, abortedDurable, dropped, wReclaimOrphan>>

Next ==
  \/ Begin \/ Publish \/ Register \/ FailUnregistered \/ Write \/ Lp \/ Finish \/ Fail
  \/ Crash \/ RecoverRepair \/ RecoverInstall \/ Reclaim
  \/ PinBegin \/ PinRead \/ PinEnd

Spec == Init /\ [][Next]_vars

\* ------------------------------------------------------------ properties
RecoveryNeverFails == ~recFailed
\* A refused re-promotion: its body is durable and the Store needs recovery.
NoRefusal == ~(quarantined /\ phase = "published" /\ reg # {})
CommittedNeverDropped ==
  /\ \A i \in Committed : rec[i]
  /\ Running => Committed \subseteq reg
  /\ dropped \cap Committed = {}
\* P's committed field resolves to X's committed record; with no commit in
\* flight (and, under Redo, every committed image installed) the home agrees.
CurrentReadCorrect ==
  /\ CommittedRef # None => rec[CommittedRef]
  /\ (Scheme # "Zero" /\ Running /\ ~InFlight /\ redoImg = NoImg) => home = CommittedRef
\* The registry holds no aborted birth: a re-promotion is a new root.
RegistryHoldsNoAbortedBirth == Running => \A i \in reg : outcome[i] # "aborted"
SnapshotNeverReadsAborted == ~badRead

\* Witnesses (expected to be violated: the scenario is reachable).
NoRepromoteCommit == ~(\E i \in abortedDurable : \E j \in Committed : j > i)
NoOrphanReclaim == ~wReclaimOrphan
NoCommitAfterDrop == ~(\E i \in dropped : \E j \in Committed : j > i)
NoLonelyOrphanDropped == ~(\E i \in dropped : Committed = {})
=============================================================================
