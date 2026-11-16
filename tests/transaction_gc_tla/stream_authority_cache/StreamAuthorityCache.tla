--------------------------- MODULE StreamAuthorityCache ---------------------------
(***************************************************************************)
(* The stream-authority cache in                                           *)
(* crates/wasmtime/src/runtime/transaction/region_runtime/log_streams.rs.  *)
(*                                                                         *)
(* Each runtime keeps its authority under a registry mutex. A writer       *)
(* changes it under the mutex and, still holding it, publishes a version   *)
(* drawn from a process-wide counter. A reader loads the runtime's version *)
(* (lock-free) and, if its thread's single cache slot carries that         *)
(* version, returns the cached copy; otherwise it locks the registry,      *)
(* reads the version and the authority together, caches them and returns  *)
(* the copy. One cache slot serves every runtime on the thread.            *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Runtimes, Readers, Values, MaxWrites,
          SkipPublish,      \* control: a writer changes the value, no new version
          PerRuntimeVersions \* control: versions count per runtime, not process-wide

ASSUME Runtimes = {1, 2} /\ Values = {0, 1}

None == "none"

VARIABLES
    value,      \* runtime -> authority under its registry mutex
    committed,  \* runtime -> authority as of its last publication: a write
                \* takes effect at publication, which holds the mutex
    version,    \* runtime -> published version
    nextVer,    \* process-wide counter (per runtime under the control)
    lockedBy,   \* runtime -> mutex holder
    wpc, wrt,   \* writer pc and the runtime it is changing
    writes,     \* writes done (bounds the model)
    cache,      \* reader -> [ver, val], its thread's one slot
    rpc, target, result,
    seen        \* reader -> values its runtime held since the read began

vars == <<value, committed, version, nextVer, lockedBy, wpc, wrt, writes, cache, rpc,
          target, result, seen>>

Init ==
    \* Runtimes start with different authority.
    /\ value = [r \in Runtimes |-> r % 2]
    /\ committed = value
    \* Process-unique versions; under the control every runtime starts at 1.
    /\ version = [r \in Runtimes |-> IF PerRuntimeVersions THEN 1 ELSE r]
    /\ nextVer = [r \in Runtimes |->
          IF PerRuntimeVersions THEN 2 ELSE Cardinality(Runtimes) + 1]
    /\ lockedBy = [r \in Runtimes |-> None]
    /\ wpc = "idle"
    /\ wrt = None
    /\ writes = 0
    \* Version 0 is never issued: an empty slot.
    /\ cache = [x \in Readers |-> [ver |-> 0, val |-> 0]]
    /\ rpc = [x \in Readers |-> "idle"]
    /\ target = [x \in Readers |-> None]
    /\ result = [x \in Readers |-> None]
    /\ seen = [x \in Readers |-> {}]

\* Process-wide counter: one shared value; per-runtime under the control.
Fresh(r) == nextVer[r]
Bump(r) == IF PerRuntimeVersions
           THEN [nextVer EXCEPT ![r] = @ + 1]
           ELSE [x \in Runtimes |-> nextVer[x] + 1]

(* -------------------------------- writer ------------------------------- *)

WriterLock(r) ==
    /\ wpc = "idle" /\ writes < MaxWrites /\ lockedBy[r] = None
    /\ lockedBy' = [lockedBy EXCEPT ![r] = "w"]
    /\ wpc' = "locked" /\ wrt' = r
    /\ UNCHANGED <<value, committed, version, nextVer, writes, cache, rpc, target,
                   result, seen>>

WriterChange(v) ==
    /\ wpc = "locked" /\ v # value[wrt]
    /\ value' = [value EXCEPT ![wrt] = v]
    /\ wpc' = "changed"
    /\ UNCHANGED <<committed, version, nextVer, lockedBy, wrt, writes, cache,
                   rpc, target, result, seen>>

\* Guard drop: publish a fresh version, still holding the mutex.
WriterPublish ==
    /\ wpc = "changed"
    /\ IF SkipPublish
       THEN UNCHANGED <<version, nextVer>>
       ELSE /\ version' = [version EXCEPT ![wrt] = Fresh(wrt)]
            /\ nextVer' = Bump(wrt)
    /\ committed' = [committed EXCEPT ![wrt] = value[wrt]]
    \* Readers of this runtime now in flight may see the new value.
    /\ seen' = [x \in Readers |->
          IF rpc[x] # "idle" /\ target[x] = wrt THEN seen[x] \cup {value[wrt]}
          ELSE seen[x]]
    /\ wpc' = "publish"
    /\ UNCHANGED <<value, lockedBy, wrt, writes, cache, rpc, target, result>>

WriterUnlock ==
    /\ wpc = "publish"
    /\ lockedBy' = [lockedBy EXCEPT ![wrt] = None]
    /\ wpc' = "idle" /\ wrt' = None
    /\ writes' = writes + 1
    /\ UNCHANGED <<value, committed, version, nextVer, cache, rpc, target, result, seen>>

(* -------------------------------- readers ------------------------------ *)

ReadStart(x, r) ==
    /\ rpc[x] = "idle"
    /\ rpc' = [rpc EXCEPT ![x] = "load"]
    /\ target' = [target EXCEPT ![x] = r]
    /\ seen' = [seen EXCEPT ![x] = {committed[r]}]
    /\ UNCHANGED <<value, committed, version, nextVer, lockedBy, wpc, wrt, writes, cache,
                   result>>

\* Lock-free version load; a hit returns the cached copy.
ReadLoad(x) ==
    LET r == target[x] IN
    /\ rpc[x] = "load"
    /\ IF cache[x].ver = version[r]
       THEN /\ result' = [result EXCEPT ![x] = cache[x].val]
            /\ rpc' = [rpc EXCEPT ![x] = "done"]
       ELSE /\ rpc' = [rpc EXCEPT ![x] = "miss"]
            /\ UNCHANGED result
    /\ UNCHANGED <<value, committed, version, nextVer, lockedBy, wpc, wrt, writes, cache,
                   target, seen>>

\* Miss: under the registry mutex, read the version and the value together.
ReadMiss(x) ==
    LET r == target[x] IN
    /\ rpc[x] = "miss" /\ lockedBy[r] = None
    /\ cache' = [cache EXCEPT ![x] = [ver |-> version[r], val |-> value[r]]]
    /\ result' = [result EXCEPT ![x] = value[r]]
    /\ rpc' = [rpc EXCEPT ![x] = "done"]
    /\ UNCHANGED <<value, committed, version, nextVer, lockedBy, wpc, wrt, writes, target,
                   seen>>

ReadReturn(x) ==
    /\ rpc[x] = "done"
    /\ rpc' = [rpc EXCEPT ![x] = "idle"]
    /\ UNCHANGED <<value, committed, version, nextVer, lockedBy, wpc, wrt, writes, cache,
                   target, result, seen>>

Next ==
    \/ \E r \in Runtimes : WriterLock(r)
    \/ \E v \in Values : WriterChange(v)
    \/ WriterPublish \/ WriterUnlock
    \/ \E x \in Readers :
          \/ \E r \in Runtimes : ReadStart(x, r)
          \/ ReadLoad(x) \/ ReadMiss(x) \/ ReadReturn(x)

Spec == Init /\ [][Next]_vars

(* ----------------------------- properties ----------------------------- *)

\* Every returned authority was its runtime's at some point during the read.
Linearizable == \A x \in Readers : rpc[x] = "done" => result[x] \in seen[x]

\* Witnesses: a cache hit across a write to another runtime, and a reload.
NoHitWitness ==
    ~\E x \in Readers : rpc[x] = "done"
        /\ cache[x].ver = version[target[x]] /\ writes > 0
=============================================================================
