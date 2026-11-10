----------------------------- MODULE ETracingMove -----------------------------
EXTENDS Naturals, FiniteSets, Sequences, TLC
CONSTANTS Fault, MaxCrashes, MaxMoves
ASSUME Fault \in {"None", "MarkedOnly", "ParentOmitted", "MissingBinding",
 "WrongEpoch", "DropCarry", "StaleCache", "EarlyRetire", "EarlyResume",
 "ChangedVersion", "LostProgress", "WrongCursor", "ScalarRewrite", "EarlySeal", "StaleManifest"}
(* Exclusive incremental tracing: relocation runs at a committed checkpoint
   BEFORE tracing completes. It copies the ENTIRE original E inventory, not
   just marked objects, and preserves the logical cursor/mark frontier. The
   atomic main seal selects current roots, original-E binding and retained PGC
   authority together. ThisSelectedCapture avoids a self-referential seal hash.
   Physical caches are invalidated before old generation retirement. No app
   commits or concurrent mutators are admitted. Two moves and crashes test
   carry-forward after original bodies/control evidence disappear. *)
Ids == 1..3
Edges(i) == CASE i = 1 -> <<2,3>> [] i = 2 -> <<1>> [] OTHER -> <<2>>
Record(g,i) == 3*g+i
All(g) == {Record(g,i): i \in Ids}
TargetGeneration(g,i) == IF Fault = "ParentOmitted" /\ g > 0 /\ i = 1 THEN 0 ELSE g
SemanticVersion(g) == IF Fault = "ChangedVersion" /\ g > 0 THEN 2 ELSE 1
Zero == [i \in Ids |-> 0]
VARIABLES phase, attempt, selected, eGen, ramGen, cacheGen, records, durable,
 copied, flushed, carriers, plan, binding, bindingEpoch, pgc, mark, cursor,
 savedMark, savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor
vars == <<phase, attempt, selected, eGen, ramGen, cacheGen, records, durable,
 copied, flushed, carriers, plan, binding, bindingEpoch, pgc, mark, cursor,
 savedMark, savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
Unfinished == \E i \in mark: cursor[i] < Len(Edges(i))
Scanning == phase \in {"Idle", "Done"}
ReadGen(i) == IF i = 1 /\ cacheGen # MaxMoves+1 THEN cacheGen ELSE eGen
Init == /\ phase = "Idle" /\ attempt = 0 /\ selected = 0
 /\ eGen = 0 /\ ramGen = 0 /\ cacheGen = MaxMoves+1
 /\ records = All(0) /\ durable = All(0) /\ copied = {} /\ flushed = {}
 /\ carriers = FALSE /\ plan = {} /\ binding = 0 /\ bindingEpoch = 1
 /\ pgc = TRUE /\ mark = {1} /\ cursor = Zero
 /\ savedMark = {1} /\ savedCursor = Zero /\ acknowledged = Zero
 /\ scalar = 1 /\ crashes = 0 /\ overlapped = FALSE /\ oldControl = TRUE /\ anchorCursor = Zero
PrepareCache == /\ Scanning /\ cacheGen = MaxMoves+1 /\ cacheGen' = eGen
 /\ UNCHANGED <<phase, attempt, selected, eGen, ramGen, records, durable,
 copied, flushed, carriers, plan, binding, bindingEpoch, pgc, mark, cursor,
 savedMark, savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
Trace(i) == /\ Scanning /\ i \in mark /\ cursor[i] < Len(Edges(i))
 /\ Record(ReadGen(i),i) \in records
 /\ mark' = mark \cup {Edges(i)[cursor[i]+1]}
 /\ cursor' = [cursor EXCEPT ![i] = @+1]
 /\ UNCHANGED <<phase, attempt, selected, eGen, ramGen, cacheGen, records,
 durable, copied, flushed, carriers, plan, binding, bindingEpoch, pgc,
 savedMark, savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
Checkpoint == /\ Scanning /\ (mark # savedMark \/ cursor # savedCursor)
 /\ savedMark' = mark /\ savedCursor' = cursor /\ acknowledged' = cursor
 /\ UNCHANGED <<phase, attempt, selected, eGen, ramGen, cacheGen, records,
 durable, copied, flushed, carriers, plan, binding, bindingEpoch, pgc, mark,
 cursor, scalar, crashes, overlapped, oldControl, anchorCursor>>
Begin == /\ Scanning /\ Unfinished /\ attempt < MaxMoves
 /\ mark = savedMark /\ cursor = savedCursor /\ pgc
 /\ phase' = "Copy" /\ attempt' = attempt+1
 /\ plan' = (IF Fault = "MarkedOnly" THEN mark ELSE Ids)
 /\ copied' = {} /\ flushed' = {} /\ carriers' = FALSE
 /\ UNCHANGED <<selected, eGen, ramGen, cacheGen, records, durable, binding,
 bindingEpoch, pgc, mark, cursor, savedMark, savedCursor, acknowledged, scalar,
 crashes, overlapped, oldControl, anchorCursor>>
Copy(i) == /\ phase = "Copy" /\ i \in plan \ copied
 /\ records' = records \cup {Record(attempt,i)} /\ copied' = copied \cup {i}
 /\ UNCHANGED <<phase, attempt, selected, eGen, ramGen, cacheGen, durable,
 flushed, carriers, plan, binding, bindingEpoch, pgc, mark, cursor, savedMark,
 savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
Flush(i) == /\ phase = "Copy" /\ i \in copied \ flushed
 /\ durable' = durable \cup {Record(attempt,i)} /\ flushed' = flushed \cup {i}
 /\ UNCHANGED <<phase, attempt, selected, eGen, ramGen, cacheGen, records,
 copied, carriers, plan, binding, bindingEpoch, pgc, mark, cursor, savedMark,
 savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
Carriers == /\ phase = "Copy" /\ copied = plan /\ ~carriers
 /\ carriers' = TRUE
 /\ UNCHANGED <<phase, attempt, selected, eGen, ramGen, cacheGen, records,
 durable, copied, flushed, plan, binding, bindingEpoch, pgc, mark, cursor,
 savedMark, savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
Seal == /\ phase = "Copy"
 /\ ((flushed = plan /\ carriers) \/ Fault = "EarlySeal")
 /\ selected' = attempt /\ phase' = "Sealed"
 /\ binding' = (IF Fault = "MissingBinding" THEN MaxMoves+1
              ELSE IF Fault = "DropCarry" /\ attempt > 1 THEN 1 ELSE 0)
 /\ bindingEpoch' = (IF Fault = "WrongEpoch" THEN 2 ELSE 1)
 /\ overlapped' = (Unfinished /\ \E i \in Ids: cursor[i] > 0) /\ anchorCursor' = savedCursor
 /\ pgc' = (IF Fault = "LostProgress" THEN FALSE ELSE pgc)
 /\ UNCHANGED <<attempt, eGen, ramGen, cacheGen, records, durable, copied,
 flushed, carriers, plan, mark, cursor, savedMark, savedCursor, acknowledged,
 scalar, crashes, oldControl>>
Install == /\ phase = "Sealed" /\ phase' = "Installed"
 /\ eGen' = selected /\ ramGen' = selected
 /\ cacheGen' = (IF Fault = "StaleCache" THEN cacheGen ELSE MaxMoves+1)
 /\ cursor' = (IF Fault = "WrongCursor" /\ cursor[1] < Len(Edges(1))
              THEN [cursor EXCEPT ![1] = @+1] ELSE cursor)
 /\ scalar' = (IF Fault = "ScalarRewrite" THEN Record(selected,1) ELSE scalar)
 /\ UNCHANGED <<attempt, selected, records, durable, copied, flushed, carriers,
 plan, binding, bindingEpoch, pgc, mark, savedMark, savedCursor, acknowledged,
 crashes, overlapped, oldControl, anchorCursor>>
Retire == /\ phase = "Installed" /\ phase' = "Done"
 /\ records' = records \cap All(selected) /\ durable' = durable \cap All(selected)
 /\ oldControl' = FALSE
 /\ UNCHANGED <<attempt, selected, eGen, ramGen, cacheGen, copied, flushed,
 carriers, plan, binding, bindingEpoch, pgc, mark, cursor, savedMark,
 savedCursor, acknowledged, scalar, crashes, overlapped, anchorCursor>>
EarlyRetire == /\ Fault = "EarlyRetire" /\ phase = "Copy"
 /\ records' = records \ All(eGen) /\ durable' = durable \ All(eGen)
 /\ UNCHANGED <<phase, attempt, selected, eGen, ramGen, cacheGen, copied,
 flushed, carriers, plan, binding, bindingEpoch, pgc, mark, cursor, savedMark,
 savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
EarlyResume == /\ Fault = "EarlyResume" /\ phase = "Sealed" /\ phase' = "Done"
 /\ UNCHANGED <<attempt, selected, eGen, ramGen, cacheGen, records, durable,
 copied, flushed, carriers, plan, binding, bindingEpoch, pgc, mark, cursor,
 savedMark, savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
Crash == /\ crashes < MaxCrashes /\ phase # "Recovery"
 /\ crashes' = crashes+1 /\ phase' = "Recovery" /\ records' = durable
 /\ mark' = savedMark /\ cursor' = (IF Fault = "StaleManifest" /\ selected > 0 THEN anchorCursor ELSE savedCursor) /\ cacheGen' = MaxMoves+1
 /\ UNCHANGED <<attempt, selected, eGen, ramGen, durable, copied, flushed,
 carriers, plan, binding, bindingEpoch, pgc, savedMark, savedCursor,
 acknowledged, scalar, overlapped, oldControl, anchorCursor>>
Recover == /\ phase = "Recovery" /\ phase' = "Done"
 /\ eGen' = selected /\ ramGen' = selected
 /\ UNCHANGED <<attempt, selected, cacheGen, records, durable, copied,
 flushed, carriers, plan, binding, bindingEpoch, pgc, mark, cursor, savedMark,
 savedCursor, acknowledged, scalar, crashes, overlapped, oldControl, anchorCursor>>
Next == PrepareCache \/ Checkpoint \/ Begin \/ Carriers \/ Seal \/ Install
 \/ Retire \/ EarlyRetire \/ EarlyResume \/ Crash \/ Recover
 \/ (\E i \in Ids: Trace(i) \/ Copy(i) \/ Flush(i))
Spec == Init /\ [][Next]_vars
TypeOK == /\ phase \in {"Idle","Copy","Sealed","Installed","Done","Recovery"}
 /\ attempt \in 0..MaxMoves /\ selected \in 0..MaxMoves
 /\ eGen \in 0..MaxMoves /\ ramGen \in 0..MaxMoves
 /\ cacheGen \in 0..(MaxMoves+1) /\ mark \subseteq Ids /\ savedMark \subseteq Ids
 /\ cursor \in [Ids -> 0..3] /\ savedCursor \in [Ids -> 0..3]
EReadable == /\ All(selected) \subseteq durable
 /\ (phase # "Recovery" => All(eGen) \subseteq records)
 /\ (Scanning => \A i \in mark: Record(ReadGen(i),i) \in records)
GraphClosed == \A i \in Ids:
 (Record(selected,i) \in durable => TargetGeneration(selected,i) = selected)
SemanticE == phase # "Recovery" => SemanticVersion(eGen) = 1
DurableBinding == /\ binding = 0 /\ bindingEpoch = 1
ResumeInstalled == Scanning => eGen = selected /\ ramGen = selected
ScalarPreserved == scalar = 1
ProgressRetained == /\ pgc /\ \A i \in Ids: savedCursor[i] >= acknowledged[i]
 /\ (Scanning => \A i \in Ids: cursor[i] >= acknowledged[i])
PrefixSound == \A i \in mark: \A j \in 1..cursor[i]: Edges(i)[j] \in mark
NoOverlap == ~overlapped
=============================================================================
