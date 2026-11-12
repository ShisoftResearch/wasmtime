--------------------------- MODULE CutBoundary ---------------------------
EXTENDS Naturals
CONSTANTS Fault, Witness
Floor == 4
Kinds == {"closed", "genesis", "born", "abandoned", "unknown"}
Expected(k,t,lp) == IF lp THEN "committed" ELSE
    CASE k \in {"genesis","born"} -> "aborted"
      [] k = "closed" -> IF t >= Floor THEN "aborted" ELSE "omit"
      [] k = "abandoned" -> IF t < Floor THEN "omit" ELSE "reject"
      [] OTHER -> "reject"
Classify(k,t,lp) == IF Fault = "strict-greater" /\ ~lp /\ k = "closed"
    THEN IF t > Floor THEN "aborted" ELSE "omit"
    ELSE IF Fault = "covered-is-aborted" /\ ~lp /\ k = "closed" /\ t < Floor
    THEN "aborted" ELSE Expected(k,t,lp)
VARIABLES kind, txid, lp, root, edge, stage, classification, admitted
vars == <<kind,txid,lp,root,edge,stage,classification,admitted>>
Init == /\ kind \in Kinds /\ txid \in 3..5 /\ lp \in BOOLEAN
    /\ root \in {1,2} /\ edge \in {0,1,2}
    /\ stage = "start" /\ classification = "none" /\ admitted = FALSE
ClassifyBody == /\ stage = "start" /\ stage' = "classified"
    /\ classification' = Classify(kind,txid,lp)
    /\ UNCHANGED <<kind,txid,lp,root,edge,admitted>>
\* Physical root 1 remains allocated and has the same cached identity as
\* retained head 2, but 1 is omitted from the selected current topology.
\* Head 2 is the only application payload scanned; edge=0 means no edge.
\* Frozen E has independent exact retained membership (not a live anchor).
Current == {2}
CheckRoot == Fault = "id-only-root" \/ root \in Current
CheckEdge == edge = 0 \/ edge \in Current
Admit == /\ stage = "classified" /\ stage' = "checked"
    /\ admitted' = (classification # "reject" /\ CheckRoot /\ CheckEdge)
    /\ UNCHANGED <<kind,txid,lp,root,edge,classification>>
Next == ClassifyBody \/ Admit
Spec == Init /\ [][Next]_vars
BoundaryCorrect == stage # "start" => classification = Expected(kind,txid,lp)
RootClosure == admitted => root \in Current
EdgeClosure == admitted => edge = 0 \/ edge \in Current
NoCommitFromKey == stage # "start" => (classification = "committed" <=> lp)
Target == CASE Witness = "boundary-orphan-admitted" -> stage = "checked" /\ admitted
                /\ kind = "closed" /\ txid = Floor /\ ~lp /\ classification = "aborted"
    [] Witness = "covered-root-rejected" -> stage = "checked" /\ ~admitted
                /\ root = 1 /\ edge = 0 /\ kind = "closed" /\ txid < Floor
    [] Witness = "covered-body-omitted" -> stage = "checked" /\ admitted
                /\ kind = "closed" /\ txid < Floor /\ ~lp /\ classification = "omit"
    [] Witness = "boundary-committed" -> stage = "checked" /\ admitted
                /\ kind = "closed" /\ txid = Floor /\ lp /\ classification = "committed"
    [] OTHER -> FALSE
WitnessAbsent == ~Target
=============================================================================
