------------------------- MODULE AddressPublication -------------------------
EXTENDS Naturals, FiniteSets, TLC

CONSTANT Fault
ASSUME Fault \in {"None", "StaleCopy", "EarlyFree", "RawAlias", "RecoverCopy", "Witness"}

VARIABLES version, mapping, physical, copyVersion, source, copyStage, certified,
          recovering, crashed, recovered, event

vars == <<version, mapping, physical, copyVersion, source, copyStage, certified,
          recovering, crashed, recovered, event>>

(* A and B hold logical object 42 at versions 0 and 1; C is a tentative copy.
   A registered reference holds logical 42, not a location. There is one
   relocation attempt and one writer; storage proof validation is abstracted. *)
Contents(p) == CASE p = "A" -> 0 [] p = "B" -> 1 [] OTHER -> copyVersion
AliasLocation == IF Fault = "RawAlias" THEN "A" ELSE mapping

Init == /\ version = 0 /\ mapping = "A" /\ physical = {"A"}
        /\ copyVersion = 2 /\ source = "A" /\ copyStage = "None"
        /\ certified = FALSE /\ recovering = FALSE /\ crashed = FALSE
        /\ recovered = FALSE /\ event = "Init"

Commit == /\ ~recovering /\ version = 0
          (* This control isolates a raw alias failure with no writer. *)
          /\ Fault # "RawAlias"
          /\ version' = 1 /\ mapping' = "B" /\ physical' = physical \cup {"B"}
          /\ event' = "Commit"
          /\ UNCHANGED <<copyVersion, source, copyStage, certified, recovering,
                          crashed, recovered>>

PrepareCopy == /\ ~recovering /\ copyStage = "None"
               /\ copyVersion' = version /\ source' = mapping
               /\ copyStage' = "Prepared" /\ event' = "PrepareCopy"
               /\ UNCHANGED <<version, mapping, physical, certified, recovering,
                               crashed, recovered>>

PersistCopy == /\ ~recovering /\ copyStage = "Prepared"
               /\ physical' = physical \cup {"C"} /\ copyStage' = "Durable"
               /\ event' = "PersistCopy"
               /\ UNCHANGED <<version, mapping, copyVersion, source, certified,
                               recovering, crashed, recovered>>

PublishCopy == /\ ~recovering /\ copyStage = "Durable"
               /\ IF version = copyVersion \/ Fault = "StaleCopy"
                     THEN /\ mapping' = "C" /\ certified' = TRUE
                          /\ copyStage' = "Installed"
                     ELSE /\ UNCHANGED <<mapping, certified>>
                          /\ copyStage' = "Obsolete"
               /\ event' = "PublishCopy"
               /\ UNCHANGED <<version, physical, copyVersion, source,
                               recovering, crashed, recovered>>

RetireSource == /\ ~recovering /\ source \in physical
                /\ ((copyStage = "Installed" /\ certified /\ mapping # source) \/
                    (Fault = "EarlyFree" /\ copyStage = "Durable"))
                /\ physical' = physical \ {source} /\ event' = "RetireSource"
                /\ UNCHANGED <<version, mapping, copyVersion, source, copyStage,
                                certified, recovering, crashed, recovered>>

Crash == /\ ~recovering /\ ~crashed
         /\ recovering' = TRUE /\ crashed' = TRUE /\ mapping' = "Lost"
         /\ event' = "Crash"
         /\ UNCHANGED <<version, physical, copyVersion, source, copyStage,
                         certified, recovered>>

Recover == /\ recovering
           /\ mapping' = IF (certified /\ copyVersion = version) \/
                             (Fault = "RecoverCopy" /\ "C" \in physical)
                            THEN "C" ELSE IF version = 0 THEN "A" ELSE "B"
           /\ recovering' = FALSE /\ recovered' = TRUE /\ event' = "Recover"
           /\ UNCHANGED <<version, physical, copyVersion, source, copyStage,
                           certified, crashed>>

Next == Commit \/ PrepareCopy \/ PersistCopy \/ PublishCopy \/ RetireSource \/
        Crash \/ Recover
Spec == Init /\ [][Next]_vars

TypeOK == /\ version \in 0..1 /\ mapping \in {"A", "B", "C", "Lost"}
          /\ physical \subseteq {"A", "B", "C"} /\ copyVersion \in 0..2
          /\ source \in {"A", "B"}
          /\ copyStage \in {"None", "Prepared", "Durable", "Installed", "Obsolete"}
          /\ certified \in BOOLEAN /\ recovering \in BOOLEAN
          /\ crashed \in BOOLEAN /\ recovered \in BOOLEAN
MappingAvailable == ~recovering => mapping \in physical
MappingCurrent == ~recovering => Contents(mapping) = version
MappingAuthorized == (~recovering /\ mapping = "C") => certified
AliasUsable == ~recovering => AliasLocation \in physical
NoRecoveredRelocation == ~(event = "Recover" /\ mapping = "C" /\ certified)
=============================================================================
