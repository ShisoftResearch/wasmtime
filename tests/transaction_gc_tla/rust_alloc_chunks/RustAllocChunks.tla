---------------------------- MODULE RustAllocChunks ----------------------------
(* Per-worker allocation chunks for the transactional Rust heap.

   Persistent (transactional) state: the global chunk cursor, and each chunk's
   header (bump, end), kept in the chunk's first cell. Volatile state: each
   worker's hint, the base of the chunk it allocates from. The hint lives in a
   per-instance tglobal, so it commits and rolls back with its transaction, and
   a crash clears every hint. (Control HintSurvivesAbort: the earlier hint in
   ordinary memory, which kept an aborted claim's hint.)

   One transaction allocates one block, atomically against the committed state
   (the concurrency control serializes transactions and gives each one, even a
   doomed one, a consistent snapshot). It then commits or aborts.

     usable hint:  hint names a header with room; bump it.
     otherwise:    claim ceil((size + 1) / Chunk) chunks at the cursor, write
                   the header, advance the cursor. A one-chunk claim becomes
                   the hint; a larger claim leaves the hint alone.

   Cells are "free", "hdr" or "data". Writing a header or data over a non-free
   cell is a clobber: two live objects, or an object and a header, overlap. *)
EXTENDS Naturals

CONSTANTS Workers, Chunk, Top, Sizes, MaxSteps, MaxCrashes,
          AdoptUnclaimed,     \* control: initialize an unclaimed hinted chunk in place
          LargeHintInterior,  \* control: a large claim hints at its second chunk
          ZombieHint,         \* control: an aborted transaction leaves any hint
          HintSurvivesAbort   \* control: the hint is ordinary memory, kept on abort

VARIABLES cursor, kind, bump, endOf, hint, clobbered, steps, crashes

vars == <<cursor, kind, bump, endOf, hint, clobbered, steps, crashes>>

Base == 1
Cells == Base..Top
NoHint == 0

ChunksFor(s) == (s + Chunk) \div Chunk   \* ceil((s + 1) / Chunk): header + s

Init ==
    /\ cursor = Base
    /\ kind = [c \in Cells |-> "free"]
    /\ bump = [c \in Cells |-> 0]
    /\ endOf = [c \in Cells |-> 0]
    /\ hint = [w \in Workers |-> NoHint]
    /\ clobbered = FALSE
    /\ steps = 0
    /\ crashes = 0

Dirty(lo, hi) == \E c \in lo..(hi - 1) : kind[c] # "free"
MarkData(k, lo, hi) == [c \in Cells |-> IF c \in lo..(hi - 1) THEN "data" ELSE k[c]]

\* The outcome of one allocation of size s by worker w: the persistent state it
\* would commit, whether committing clobbers, and the hint it leaves behind.
Outcome(w, s) ==
    LET h == hint[w]
        usable == h # NoHint /\ kind[h] = "hdr" /\ bump[h] + s <= endOf[h]
        adopt == AdoptUnclaimed /\ h # NoHint /\ kind[h] = "free"
                 /\ h + Chunk - 1 <= Top /\ 1 + s <= Chunk
        k == ChunksFor(s)
        base == cursor
        fits == base + k * Chunk - 1 <= Top
    IN
    IF usable THEN
        [ok |-> TRUE, cursor |-> cursor,
         kind |-> MarkData(kind, bump[h], bump[h] + s),
         bump |-> [bump EXCEPT ![h] = bump[h] + s], endOf |-> endOf,
         clobber |-> Dirty(bump[h], bump[h] + s), hint |-> h]
    ELSE IF adopt THEN
        [ok |-> TRUE, cursor |-> cursor,
         kind |-> [MarkData(kind, h + 1, h + 1 + s) EXCEPT ![h] = "hdr"],
         bump |-> [bump EXCEPT ![h] = h + 1 + s],
         endOf |-> [endOf EXCEPT ![h] = h + Chunk],
         clobber |-> Dirty(h, h + 1 + s), hint |-> h]
    ELSE IF fits THEN
        [ok |-> TRUE, cursor |-> base + k * Chunk,
         kind |-> [MarkData(kind, base + 1, base + 1 + s) EXCEPT ![base] = "hdr"],
         bump |-> [bump EXCEPT ![base] = base + 1 + s],
         endOf |-> [endOf EXCEPT ![base] = base + k * Chunk],
         clobber |-> Dirty(base, base + 1 + s),
         hint |-> IF k = 1 THEN base
                  ELSE IF LargeHintInterior THEN base + Chunk ELSE h]
    ELSE
        \* Out of memory: the allocation returns null and nothing changes.
        [ok |-> FALSE, cursor |-> cursor, kind |-> kind, bump |-> bump,
         endOf |-> endOf, clobber |-> FALSE, hint |-> h]

Commit(w, s) ==
    /\ steps < MaxSteps
    /\ LET o == Outcome(w, s) IN
        /\ cursor' = o.cursor
        /\ kind' = o.kind
        /\ bump' = o.bump
        /\ endOf' = o.endOf
        /\ clobbered' = (clobbered \/ o.clobber)
        /\ hint' = [hint EXCEPT ![w] = o.hint]
    /\ steps' = steps + 1
    /\ UNCHANGED crashes

\* Conflict abort, user abort or trap after the allocation: persistent writes
\* and the tglobal hint roll back together.
Abort(w, s) ==
    /\ steps < MaxSteps
    /\ IF ZombieHint
         THEN \E c \in Cells : hint' = [hint EXCEPT ![w] = c]
         ELSE IF HintSurvivesAbort
         THEN hint' = [hint EXCEPT ![w] = Outcome(w, s).hint]
         ELSE UNCHANGED hint
    /\ steps' = steps + 1
    /\ UNCHANGED <<cursor, kind, bump, endOf, clobbered, crashes>>

\* Restart: tmemory survives, every instance's ordinary memory is fresh.
Crash ==
    /\ crashes < MaxCrashes
    /\ hint' = [w \in Workers |-> NoHint]
    /\ crashes' = crashes + 1
    /\ UNCHANGED <<cursor, kind, bump, endOf, clobbered, steps>>

Done == steps = MaxSteps /\ UNCHANGED vars

Next ==
    \/ \E w \in Workers, s \in Sizes : Commit(w, s) \/ Abort(w, s)
    \/ Crash
    \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ cursor \in Base..(Top + 1)
    /\ kind \in [Cells -> {"free", "hdr", "data"}]
    /\ hint \in [Workers -> {NoHint} \cup Cells]

\* No two live objects, and no object and header, ever overlap.
NoClobber == ~clobbered

\* A hint names an unclaimed cell or a chunk header, never an object's bytes,
\* so a hinted header read never interprets user data as allocator metadata.
HintSafe == \A w \in Workers : hint[w] = NoHint \/ kind[hint[w]] \in {"free", "hdr"}

\* Everything allocated lies below the cursor, so a claim only takes fresh cells.
BelowCursor == \A c \in Cells : kind[c] # "free" => c < cursor

HeadersSane ==
    \A c \in Cells : kind[c] = "hdr" => c < bump[c] /\ bump[c] <= endOf[c] /\ endOf[c] <= cursor

\* No two workers allocate from one chunk: a hint is set only by a committed
\* one-chunk claim, and committed claims take distinct cells below the cursor.
\* Under MVCC a shared header is written by both workers on every allocation,
\* so a sharer can lose certification repeatedly (HintSurvivesAbort).
NoSharedChunk ==
    ~\E w1, w2 \in Workers :
        w1 # w2 /\ hint[w1] # NoHint /\ hint[w1] = hint[w2] /\ kind[hint[w1]] = "hdr"

Safe == TypeOK /\ NoClobber /\ HintSafe /\ BelowCursor /\ HeadersSane /\ NoSharedChunk

\* Witness: workers allocate from distinct chunks (the uncontended case).
NoDisjointChunks ==
    ~\E w1, w2 \in Workers :
        w1 # w2 /\ hint[w1] # NoHint /\ hint[w2] # NoHint /\ hint[w1] # hint[w2]
             /\ kind[hint[w1]] = "hdr" /\ kind[hint[w2]] = "hdr"
=============================================================================
