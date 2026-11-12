------------------------- MODULE PublicationOverlap -------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS ReserveNonobjects, BypassReservation, Witness
Tx == {"o", "n1", "n2"}
Domains == {"object", "x", "y"}
Writes(t) == CASE t = "o" -> {"object", "x"} [] t = "n1" -> {"x"} [] OTHER -> {"y"}
NeedsStamp(t) == t = "o" \/ ReserveNonobjects
VARIABLES phase, reservedBy, reservedStamp, stamp, watermark, order,
          reader, snapshot, expected
vars == <<phase, reservedBy, reservedStamp, stamp, watermark, order,
          reader, snapshot, expected>>
Active == {t \in Tx : phase[t] \in {"certified", "reserved", "ready", "sealed"}}
Committed == {t \in Tx : stamp[t] > 0}
Max(S) == CHOOSE n \in S : \A m \in S : n >= m
Read(d,s) == LET eligible == {t \in Committed : d \in Writes(t) /\ stamp[t] <= s}
             IN IF eligible = {} THEN "baseline" ELSE
                CHOOSE t \in eligible : stamp[t] = Max({stamp[u] : u \in eligible})
Current(d) == LET eligible == {t \in Committed : d \in Writes(t)}
              IN IF eligible = {} THEN "baseline" ELSE
                 CHOOSE t \in eligible : order[t] = Max({order[u] : u \in eligible})
Init == /\ phase = [t \in Tx |-> "unused"]
        /\ reservedBy = "none" /\ reservedStamp = 0
        /\ stamp = [t \in Tx |-> 0] /\ watermark = 0 /\ order = [t \in Tx |-> 0]
        /\ reader = FALSE /\ snapshot = 0 /\ expected = [d \in Domains |-> "baseline"]
Certify(t) == /\ phase[t] = "unused"
              \* Existing CC/certification takes its complete footprint atomically.
              /\ \A u \in Active : Writes(t) \cap Writes(u) = {}
              /\ phase' = [phase EXCEPT ![t] = "certified"]
              /\ UNCHANGED <<reservedBy,reservedStamp,stamp,watermark,order,reader,snapshot,expected>>
Reserve(t) == /\ phase[t] = "certified" /\ NeedsStamp(t) /\ reservedBy = "none"
              /\ reservedBy' = t /\ reservedStamp' = watermark + 1
              /\ phase' = [phase EXCEPT ![t] = "reserved"]
              /\ UNCHANGED <<stamp,watermark,order,reader,snapshot,expected>>
Install(t) == /\ IF NeedsStamp(t) THEN phase[t] = "reserved" ELSE phase[t] = "certified"
              /\ phase' = [phase EXCEPT ![t] = "ready"]
              /\ UNCHANGED <<reservedBy,reservedStamp,stamp,watermark,order,reader,snapshot,expected>>
Seal(t) == /\ phase[t] = "ready" /\ phase' = [phase EXCEPT ![t] = "sealed"]
           /\ UNCHANGED <<reservedBy,reservedStamp,stamp,watermark,order,reader,snapshot,expected>>
Publish(t) ==
    LET ts == IF reservedBy = t THEN reservedStamp ELSE watermark + 1
    IN /\ phase[t] = "sealed"
       /\ reservedBy \in {"none",t} \/ (~NeedsStamp(t) /\ BypassReservation)
       /\ stamp' = [stamp EXCEPT ![t] = ts] /\ watermark' = ts
       /\ order' = [order EXCEPT ![t] = Cardinality(Committed) + 1]
       /\ phase' = [phase EXCEPT ![t] = "published"]
       /\ reservedBy' = IF reservedBy = t THEN "none" ELSE reservedBy
       /\ reservedStamp' = IF reservedBy = t THEN 0 ELSE reservedStamp
       /\ UNCHANGED <<reader,snapshot,expected>>
Abort(t) == /\ phase[t] \in {"certified","reserved","ready"}
            /\ phase' = [phase EXCEPT ![t] = "aborted"]
            /\ reservedBy' = IF reservedBy = t THEN "none" ELSE reservedBy
            /\ reservedStamp' = IF reservedBy = t THEN 0 ELSE reservedStamp
            /\ UNCHANGED <<stamp,watermark,order,reader,snapshot,expected>>
BeginRead == /\ ~reader /\ reader' = TRUE /\ snapshot' = watermark
             /\ expected' = [d \in Domains |-> Current(d)]
             /\ UNCHANGED <<phase,reservedBy,reservedStamp,stamp,watermark,order>>
FinishRead == /\ reader /\ reader' = FALSE
              /\ UNCHANGED <<phase,reservedBy,reservedStamp,stamp,watermark,order,snapshot,expected>>
Next == (\E t \in Tx : Certify(t) \/ Reserve(t) \/ Install(t) \/ Seal(t) \/ Publish(t) \/ Abort(t))
        \/ BeginRead \/ FinishRead \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars
UniqueStamp == \A t,u \in Committed : stamp[t] = stamp[u] => t = u
SnapshotStable == reader => \A d \in Domains : Read(d,snapshot) = expected[d]
CurrentVisible == \A d \in Domains : Read(d,watermark) = Current(d)
OrderPreserved == \A t,u \in Committed : order[t] < order[u] => stamp[t] < stamp[u]
OverlappingNonobjects == phase["n1"] = "ready" /\ phase["n2"] = "ready"
WaitBehindObject == reservedBy = "o" /\ phase["n2"] = "sealed" /\ stamp["n2"] = 0
LaterNonobject == phase["o"] = "published" /\ phase["n2"] = "published" /\ stamp["o"] < stamp["n2"]
Target == CASE Witness = "overlap" -> OverlappingNonobjects
            [] Witness = "wait-object" -> WaitBehindObject
            [] Witness = "later-nonobject" -> LaterNonobject
            [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
