---------------------- MODULE CatalogReuse ----------------------
EXTENDS Naturals, Sequences, FiniteSets
CONSTANTS Mode, Fault
VARIABLES children, scope, records, prefix, i, cached, cacheScope, cacheChildren,
          refOut, optOut, refBuilds, optBuilds, done
vars == <<children,scope,records,prefix,i,cached,cacheScope,cacheChildren,
          refOut,optOut,refBuilds,optBuilds,done>>
Child(k,o,v,s,e,sc) == [key |-> k, object |-> o, version |-> v, start |-> s, end |-> e, owner |-> sc]
Good == <<Child(1,10,1,1,2,1),Child(2,20,2,3,4,1)>>
Catalogs == {Good, <<>>, <<Good[1],Child(1,20,2,3,4,1)>>,
             <<Good[1],Child(2,20,2,1,3,1)>>,
             <<Child(1,10,1,1,2,2),Good[2]>>,
             <<Child(1,10,1,1,5,1)>>}
Rec(pre,frame,key,id) == [pre |-> pre, frame |-> frame, key |-> key, id |-> id]
Recs == {Rec("OK",TRUE,0,0),Rec("OK",TRUE,1,10),Rec("OK",TRUE,2,20),
         Rec("OK",TRUE,1,20),Rec("OK",TRUE,3,30),Rec("OK",FALSE,0,0),
         Rec("Kind",TRUE,0,0)} \cup
         (IF Mode = "Trace" THEN {} ELSE {Rec("MissingSource",TRUE,0,0)})
RecordLists == UNION {[1..n -> Recs] : n \in 0..2}
EntryError(cs,sc,n) ==
 IF cs[n].owner # sc THEN "Scope"
 ELSE IF cs[n].start < 1 \/ cs[n].end > 4 \/ cs[n].end <= cs[n].start THEN "Bounds"
 ELSE IF \E j \in 1..(n-1): cs[j].key = cs[n].key THEN "Duplicate"
 ELSE IF \E j \in 1..(n-1): cs[j].start < cs[n].end /\ cs[n].start < cs[j].end THEN "Overlap"
 ELSE "OK"
CatalogError(cs,sc) ==
 LET bad == {n \in 1..Len(cs): EntryError(cs,sc,n) # "OK"}
 IN IF bad = {} THEN "OK"
    ELSE EntryError(cs,sc,CHOOSE n \in bad: \A j \in bad: n <= j)
Digest(cs,r,dropVersion) ==
 IF ~r.frame THEN <<"Error","Frame">>
 ELSE IF r.key = 0 THEN <<"Value",<<0,0,0>>>>
 ELSE LET hits == {n \in 1..Len(cs): cs[n].key = r.key}
      IN IF hits = {} THEN <<"Error","UnclosedChild">>
         ELSE LET n == CHOOSE n \in hits: TRUE
              IN IF cs[n].object # r.id THEN <<"Error","CachedIdentity">>
                 ELSE <<"Value",<<r.key,cs[n].object,IF dropVersion THEN 0 ELSE cs[n].version>>>>
Outcome(cs,sc,r,skipValidation,dropVersion) ==
 IF ~skipValidation /\ CatalogError(cs,sc) # "OK"
 THEN <<"Error",CatalogError(cs,sc)>> ELSE Digest(cs,r,dropVersion)
Init == /\ children \in Catalogs /\ scope = 1
        /\ records \in RecordLists /\ prefix \in {"OK","Closure"}
        /\ i = 1 /\ cached = FALSE /\ cacheScope = 0 /\ cacheChildren = <<>>
        /\ refOut = <<>> /\ optOut = <<>> /\ refBuilds = 0 /\ optBuilds = 0
        /\ done = FALSE
Start == /\ ~done /\ i = 1 /\ refOut = <<>> /\ optOut = <<>>
         /\ LET e == IF Mode # "Helper" /\ CatalogError(children,scope) # "OK"
                       THEN CatalogError(children,scope) ELSE prefix
            IN /\ e # "OK"
               /\ refOut' = <<<<"Error",e>>>> /\ optOut' = refOut'
         /\ done' = TRUE
         /\ UNCHANGED <<children,scope,records,prefix,i,cached,cacheScope,cacheChildren,refBuilds,optBuilds>>
PrefixOK == prefix = "OK" /\ (Mode = "Helper" \/ CatalogError(children,1) = "OK")
Step == /\ ~done /\ PrefixOK /\ i <= Len(records)
        /\ LET r == records[i]
               pre == r.pre
               optPre == IF Fault = "SkipSource" /\ pre = "MissingSource" THEN "OK" ELSE pre
               old == IF pre # "OK" THEN <<"Error",pre>> ELSE Outcome(children,scope,r,FALSE,FALSE)
               cs == IF cached THEN cacheChildren ELSE children
               sc == IF cached THEN cacheScope ELSE scope
               early == Fault = "Eager" /\ ~cached /\ CatalogError(children,scope) # "OK"
               fresh == IF early THEN <<"Error",CatalogError(children,scope)>>
                        ELSE IF optPre # "OK" THEN <<"Error",optPre>>
                        ELSE Outcome(cs,sc,r,Fault = "SkipChecks",Fault = "DropVersion")
               build == ~cached /\ (optPre = "OK" \/ Fault = "Eager")
            IN /\ refOut' = Append(refOut,old) /\ optOut' = Append(optOut,fresh)
               /\ refBuilds' = refBuilds + (IF pre = "OK" THEN 1 ELSE 0)
               /\ optBuilds' = optBuilds + (IF build THEN 1 ELSE 0)
               /\ cached' = (cached \/ (build /\ CatalogError(children,scope) = "OK"))
               /\ cacheScope' = IF build THEN scope ELSE cacheScope
               /\ cacheChildren' = IF build THEN children ELSE cacheChildren
               /\ done' = (old[1] = "Error" \/ fresh[1] = "Error")
        /\ i' = i+1
        /\ scope' = IF Fault = "RebindScope" /\ i = 1 THEN 2 ELSE scope
        /\ children' = IF Fault = "RebindChildren" /\ i = 1 /\ children = Good
                        THEN <<Child(1,10,2,1,2,1),Good[2]>> ELSE children
        /\ UNCHANGED <<records,prefix>>
Finish == /\ ~done /\ PrefixOK /\ i > Len(records)
          /\ done' = TRUE
          /\ optBuilds' = optBuilds + (IF Fault = "EagerEmpty" /\ Len(records)=0 THEN 1 ELSE 0)
          /\ UNCHANGED <<children,scope,records,prefix,i,cached,cacheScope,cacheChildren,refOut,optOut,refBuilds>>
Stop == /\ done /\ UNCHANGED vars
Next == Start \/ Step \/ Finish \/ Stop
Spec == Init /\ [][Next]_vars
Equivalent == refOut = optOut
AtMostOneCatalog == optBuilds <= 1
EmptyIsLazy == Len(records)=0 => optBuilds=0
NoReuseWitness == ~(done /\ Len(refOut)=2 /\ refOut[2][1]="Value" /\ refBuilds=2 /\ optBuilds=1)
NoOrderWitness == ~(done /\ Len(refOut)=1 /\ refOut[1]= <<"Error","Kind">> /\ CatalogError(children,scope)#"OK")
=================================================================
