-------------------- MODULE CheckedExtern --------------------
EXTENDS Naturals
CONSTANTS BadGate, BadGuard, BadBinder, BadManifest
VARIABLES phase, decl, value, sameSchema, files, lp, stored, bound, result, repr
vars == <<phase,decl,value,sameSchema,files,lp,stored,bound,result,repr>>
Allowed == decl \in {"Any", "NullableExactExtern"}
Encodable == value \in {"Null", "Object42"}
Init == /\ phase = "Admit"
        /\ decl \in {"Any","NullableExactExtern","NonnullableExactExtern","Table","Imported","Func","Scalar","OrdinaryExtern"}
        /\ value \in {"Null","Object42","PlainExtern","WrappedI31"}
        /\ sameSchema \in BOOLEAN
        /\ files = FALSE /\ lp = FALSE /\ stored = "None"
        /\ bound = FALSE /\ result = "None" /\ repr = "None"
Admit == /\ phase = "Admit"
         /\ IF Allowed \/ BadGate
                THEN /\ files' = TRUE /\ phase' = "Commit"
                ELSE /\ files' = FALSE /\ phase' = "Done"
         /\ UNCHANGED <<decl,value,sameSchema,lp,stored,bound,result,repr>>
Commit == /\ phase = "Commit"
          /\ IF Encodable \/ BadGuard
                 THEN /\ lp' = TRUE
                      /\ stored' = IF Encodable THEN value ELSE "Null"
                      /\ phase' = "Recover"
                 ELSE /\ lp' = FALSE /\ stored' = "None" /\ phase' = "Done"
          /\ UNCHANGED <<decl,value,sameSchema,files,bound,result,repr>>
Recover == /\ phase = "Recover"
           /\ IF sameSchema \/ BadManifest
                  THEN /\ bound' = TRUE /\ result' = stored
                       /\ repr' = IF decl = "NullableExactExtern" /\ ~BadBinder
                                      THEN "NativeExtern" ELSE "SelectedAny"
                  ELSE /\ bound' = FALSE /\ result' = "None" /\ repr' = "None"
           /\ phase' = "Done"
           /\ UNCHANGED <<decl,value,sameSchema,files,lp,stored>>
Done == /\ phase = "Done" /\ UNCHANGED vars
Next == Admit \/ Commit \/ Recover \/ Done
Spec == Init /\ [][Next]_vars
Admission == files => Allowed
NoSilentNull == lp => Encodable /\ stored = value
Manifest == bound => sameSchema
TypedCold == bound => result = value /\ repr = (IF decl = "NullableExactExtern" THEN "NativeExtern" ELSE "SelectedAny")
NoObjectWitness == ~(bound /\ decl = "NullableExactExtern" /\ value = "Object42")
NoNullWitness == ~(bound /\ decl = "NullableExactExtern" /\ value = "Null")
NoRefusalWitness == ~(phase = "Done" /\ files /\ ~Encodable /\ ~lp)
NoTableRefusalWitness == ~(phase = "Done" /\ decl = "Table" /\ ~files)
==============================================================
