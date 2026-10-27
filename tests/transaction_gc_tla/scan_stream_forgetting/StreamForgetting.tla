----------------------- MODULE StreamForgetting -----------------------
EXTENDS Naturals, FiniteSets, TLC
CONSTANTS Fault, Scenario, Cycles
Roles == {"log", "object", "undo"}
VARIABLE s
vars == <<s>>
\* Only floor/count/descriptor/absence/body/seal model selected durable
\* authority. name is the current allocator name; no durable forgotten-name set.
\* expected, violations, witnesses and retiredName are specification monitors.
Init == s = [phase |-> "issue", name |-> 1, cycle |-> 0,
  floor |-> 1, count |-> 0, expected |-> 0, seal |-> 0,
  ack |-> TRUE, descriptor |-> FALSE, absence |-> FALSE, body |-> TRUE,
  headers |-> {}, pending |-> "none", lease |-> FALSE, pin |-> FALSE, dependency |-> FALSE,
  retiredName |-> 0, violations |-> {}, witnesses |-> {}, recovery |-> "none"]
Mark(v) == s.violations \cup v
Issue ==
 /\ s.phase = "issue" /\ s.cycle < Cycles
 /\ s' = [s EXCEPT !.phase = "live", !.lease = TRUE,
     !.headers = IF Scenario = "headerless" THEN {} ELSE Roles,
     !.expected = @ + IF Scenario = "headerless" THEN 0 ELSE 1,
     !.pin = Scenario \in {"pinned", "copyPinned"}, !.dependency = Scenario \in {"copy", "copyPinned"},
     !.witnesses = @ \cup IF Scenario = "headerless" THEN {"headerless"} ELSE {}]
Capture ==
 /\ s.phase = "live"
 /\ (~s.dependency \/ Fault = "ignoreDependency")
 /\ s' = [s EXCEPT !.phase = "captured", !.seal = @ + 1,
     !.floor = s.name + 1, !.count = s.expected,
     !.ack = FALSE, !.descriptor = TRUE, !.absence = Fault # "badAbsence", !.body = TRUE]
Release ==
 /\ s.phase \in {"live", "captured", "retiring", "absent"}
 /\ s.lease /\ s' = [s EXCEPT !.lease = FALSE]
Unpin ==
 /\ s.pin /\ s' = [s EXCEPT !.pin = FALSE,
    !.witnesses = @ \cup {"pinDrained"}]
Discharge ==
 /\ s.phase = "live" /\ s.dependency /\ s' = [s EXCEPT !.dependency = FALSE,
    !.witnesses = @ \cup {"copyDischarged"}]
\* A real implementation needs closure proof of replacement effects, including
\* origin references. Discharge abstracts that proof, not a runtime boolean API.
BeginRetire ==
 /\ s.phase = "captured" /\ s.body
 /\ (~s.lease \/ Fault = "ignoreLease")
 /\ (~s.pin \/ Fault = "ignorePin")
 /\ (~s.dependency \/ Fault = "ignoreDependency")
 /\ s' = [s EXCEPT !.phase = "retiring",
     !.violations = Mark((IF s.lease THEN {"lease"} ELSE {})
        \cup (IF s.pin THEN {"pin"} ELSE {})
        \cup (IF s.dependency THEN {"dependency"} ELSE {}))]
\* Retirement submission is not durable absence. Fence commits one role;
\* crash discards a submitted retirement and preserves its durable header.
Retire(r) ==
 /\ s.phase = "retiring" /\ r \in s.headers /\ s.pending = "none"
 /\ s' = [s EXCEPT !.pending = r]
FenceRetire ==
 /\ s.phase = "retiring" /\ s.pending # "none"
 /\ s' = [s EXCEPT !.headers = @ \ {s.pending}, !.pending = "none",
     !.witnesses = @ \cup {"partial", s.pending}]
CrashPending ==
 /\ s.pending # "none"
 /\ s' = [s EXCEPT !.pending = "none", !.witnesses = @ \cup {"crashPending"}]
AcquireDuringRetire ==
 /\ s.phase = "retiring" /\ Fault = "reacquirePin"
 /\ s' = [s EXCEPT !.pin = TRUE, !.violations = Mark({"pin"})]
FinishRetire ==
 /\ s.phase = "retiring" /\ s.headers = {}
 /\ s' = [s EXCEPT !.phase = "absent",
     !.witnesses = @ \cup {"absentUnderA"},
     !.violations = Mark(IF s.absence THEN {} ELSE {"absence"})]
Forget ==
 /\ s.phase = "absent"
 /\ ~s.lease /\ ~s.pin /\ ~s.dependency
 /\ s' = [s EXCEPT !.phase = "forgotten", !.seal = @ + 1,
     !.ack = FALSE, !.descriptor = FALSE, !.retiredName = s.name,
     !.floor = IF Fault = "regressFloor" THEN s.name ELSE s.floor,
     !.count = IF Fault = "regressCount" /\ s.expected > 0 THEN s.expected - 1 ELSE s.count,
     !.cycle = @ + 1, !.witnesses = @ \cup {"forgotten"}]
NextCycle ==
 /\ s.phase = "forgotten" /\ s.cycle < Cycles
 /\ s' = [s EXCEPT !.phase = "issue", !.name = s.floor]
Complete ==
 /\ s.phase = "forgotten" /\ s.cycle = Cycles
 /\ s' = [s EXCEPT !.phase = "done", !.witnesses = @ \cup {"repeated"}]
\* Lost ACK never rolls durable selected authority back. Crash preserves headers,
\* selects newest committed seal, then restores allocator floor before admission.
Recover ==
 /\ s.seal > 0
 /\ s' = [s EXCEPT !.recovery = IF ~s.body THEN "reject" ELSE
      IF ~s.descriptor /\ s.headers # {} /\ s.name < s.floor THEN "reject" ELSE "accept",
     !.witnesses = @ \cup IF s.ack THEN {"crash"} ELSE {"lostAck"}]
Acknowledge ==
 /\ ~s.ack /\ s' = [s EXCEPT !.ack = TRUE]
LoseNewest ==
 /\ Scenario = "missingNewest" /\ s.phase = "forgotten" /\ s.body
 /\ s' = [s EXCEPT !.body = FALSE, !.phase = "missing"]
Fallback ==
 /\ Fault = "fallback" /\ s.phase = "missing"
 /\ s' = [s EXCEPT !.recovery = "accept", !.violations = Mark({"fallback"})]
EarlyForget ==
 /\ Fault = "earlyForget" /\ s.phase = "retiring" /\ s.headers # {}
 /\ s' = [s EXCEPT !.descriptor = FALSE, !.violations = Mark({"physical"})]
OmitLastRole(r) ==
 /\ Fault = (CASE r = "log" -> "omitLast_log" [] r = "object" -> "omitLast_object" [] OTHER -> "omitLast_undo") /\ s.phase = "retiring" /\ s.headers = {r}
 /\ s' = [s EXCEPT !.descriptor = FALSE, !.violations = Mark({"physical"})]
EarlyRetire ==
 /\ Fault = "earlyRetire" /\ s.phase = "live" /\ s.headers # {}
 /\ s' = [s EXCEPT !.headers = {}, !.violations = Mark({"authority"})]
\* Stale token retained by an adversarial client, not a persistent tombstone.
StaleAppend ==
 /\ s.phase = "forgotten" /\ Fault = "staleLease"
 /\ s' = [s EXCEPT !.headers = {"log"}, !.violations = Mark({"stale"})]
RejectStale ==
 /\ s.phase = "forgotten" /\ Fault # "staleLease"
 /\ s' = [s EXCEPT !.witnesses = @ \cup {"staleRejected"}]
Survivor ==
 /\ Scenario = "survivor" /\ s.phase = "forgotten" /\ s.headers = {}
 /\ s' = [s EXCEPT !.headers = {"undo"}, !.phase = "survivor"]
AdmitUnknown ==
 /\ Fault = "admitUnknown" /\ s.phase = "survivor"
 /\ s' = [s EXCEPT !.recovery = "accept", !.violations = Mark({"unknown"})]
ReclaimA ==
 /\ Fault = "reclaimA" /\ s.phase = "absent"
 /\ s' = [s EXCEPT !.body = FALSE, !.violations = Mark({"authority"})]
Next == Issue \/ Capture \/ Release \/ Unpin \/ Discharge \/ BeginRetire
 \/ (\E r \in Roles: Retire(r)) \/ FenceRetire \/ CrashPending \/ AcquireDuringRetire \/ FinishRetire \/ Forget \/ NextCycle \/ Complete
 \/ Recover \/ Acknowledge \/ LoseNewest \/ Fallback \/ EarlyForget \/ EarlyRetire
 \/ (\E r \in Roles: OmitLastRole(r)) \/ StaleAppend \/ RejectStale \/ Survivor \/ AdmitUnknown \/ ReclaimA
Spec == Init /\ [][Next]_vars
TypeOK ==
 /\ s.headers \subseteq Roles /\ s.cycle \in 0..Cycles
 /\ s.seal \in 0..(2*Cycles) /\ s.name \in 1..Cycles
 /\ s.floor \in 1..(Cycles+1)
Safe ==
 /\ s.violations = {}
 /\ (s.retiredName > 0 => s.floor > s.retiredName)
 /\ (s.phase \in {"captured", "retiring", "absent", "forgotten", "done", "missing", "survivor"}
       => s.count = s.expected)
LiveSpec == Spec /\ WF_vars(Issue) /\ WF_vars(Capture) /\ WF_vars(Release)
 /\ WF_vars(Unpin) /\ WF_vars(Discharge) /\ WF_vars(BeginRetire)
 /\ (\A r \in Roles: WF_vars(Retire(r))) /\ SF_vars(FenceRetire)
 /\ WF_vars(FinishRetire) /\ WF_vars(Forget) /\ WF_vars(NextCycle) /\ WF_vars(Complete)
EventuallyDone == <> (s.phase = "done")
NoCrashPending == ~("crashPending" \in s.witnesses /\ "forgotten" \in s.witnesses)
NoDependencyPresent == ~(s.phase = "live" /\ s.dependency /\ s.pin)
NoRepeated == ~("repeated" \in s.witnesses /\ s.seal = 2*Cycles /\ ~s.descriptor)
NoAbsent == ~("absentUnderA" \in s.witnesses /\ s.descriptor /\ s.headers = {})
NoThreeRoles == ~(Roles \subseteq s.witnesses)
NoLostAck == ~("lostAck" \in s.witnesses /\ s.recovery = "accept")
NoHeaderless == ~("headerless" \in s.witnesses /\ "forgotten" \in s.witnesses)
NoPinDrain == ~("pinDrained" \in s.witnesses /\ "forgotten" \in s.witnesses)
NoCopyDischarge == ~("copyDischarged" \in s.witnesses /\ "forgotten" \in s.witnesses)
NoStaleRejected == ~("staleRejected" \in s.witnesses)
NoMissingRejected == ~(s.phase = "missing" /\ s.recovery = "reject")
NoUnknownRejected == ~(s.phase = "survivor" /\ s.recovery = "reject")
=============================================================================
