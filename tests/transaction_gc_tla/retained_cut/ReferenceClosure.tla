-------------------------- MODULE ReferenceClosure --------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
ASSUME Fault \in {"none", "raw-admission"}
Objects == 1..3
Old == {1, 2}
Fresh == 3
Expand(g, roots) == roots \cup ({g[o] : o \in roots} \ {0})
Reach(g, roots) == Expand(g, Expand(g, Expand(g, roots)))
VARIABLE s
vars == <<s>>
Init == \E g \in [Old -> 0..2] :
  LET graph == [o \in Objects |-> IF o \in Old THEN g[o] ELSE 0]
  IN s = [e |-> graph, current |-> graph, captured |-> {1},
    root |-> 1, held |-> {1}, allocated |-> Old, post |-> {}, event |-> "Init"]

LoadRoot ==
  /\ s.root # 0
  /\ s' = [s EXCEPT !.held = @ \cup {s.root}, !.event = "LoadRoot"]
Read(o) ==
  /\ o \in s.held /\ s.current[o] # 0
  /\ s' = [s EXCEPT !.held = @ \cup {s.current[o]}, !.event = "Read"]
Release(o) ==
  /\ o \in s.held
  /\ s' = [s EXCEPT !.held = @ \ {o}, !.event = "Release"]
\* One accepted transaction. Targets come from independently held safe
\* references, never from the collector's marks or protection set.
CommitWrite(o, target) ==
  /\ o \in s.held /\ target \in s.held \cup {0}
  /\ s' = [s EXCEPT !.current[o] = target, !.post = @ \cup {o},
    !.event = "CommitWrite"]
CommitAllocation(target) ==
  /\ Fresh \notin s.allocated /\ target \in s.held \cup {0}
  /\ s' = [s EXCEPT !.allocated = @ \cup {Fresh}, !.current[Fresh] = target,
    !.held = @ \cup {Fresh}, !.post = @ \cup {Fresh}, !.event = "CommitAllocation"]
RootHandoff(target) ==
  /\ target \in s.held \cup {0}
  /\ s' = [s EXCEPT !.root = target, !.event = "RootHandoff"]
RawAdmission(target) ==
  /\ Fault = "raw-admission" /\ target \in s.allocated
  /\ s' = [s EXCEPT !.held = @ \cup {target}, !.event = "RawAdmission"]
Next == LoadRoot \/ (\E o \in Objects : Read(o) \/ Release(o))
  \/ (\E o \in Objects, target \in Objects \cup {0} : CommitWrite(o, target))
  \/ (\E target \in Objects \cup {0} : CommitAllocation(target) \/ RootHandoff(target))
  \/ (\E target \in Objects : RawAdmission(target))
  \/ UNCHANGED s
Spec == Init /\ [][Next]_vars
CurrentRoots == s.held \cup ({s.root} \ {0})
BaseLive == Reach(s.e, s.captured)
TypeOK == /\ s.e \in [Objects -> 0..3] /\ s.current \in [Objects -> 0..3]
  /\ s.held \subseteq Objects /\ s.allocated \subseteq Objects
  /\ s.post \subseteq Objects /\ s.root \in 0..3 /\ s.captured = {1}
NoDangling == Reach(s.current, CurrentRoots) \subseteq s.allocated
ClosedProtection == Reach(s.current, CurrentRoots) \subseteq BaseLive \cup s.post
=============================================================================
