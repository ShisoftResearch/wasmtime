# Root-class / actual-object refinement GO

16/16 TLC cases match in evidence-v3. RootClass is pglobal or ttable; Kind is plain extern, wrapped scalar, or actual object. The guard asks whether the non-null native persistent root can encode an actual ObjectId, not merely whether a wrapper has Some(inner). A wrapped I31 is refused; its mistaken acceptance is an explicit fault case. Source classification and pre-effect placement are mandatory.

Source proof for ttable scope: staged_persistent_root_delta adds each staged transactional table element as PersistentRootKey::TableElement. persistent_root_publications calls persistent_table_root, which delegates to the SAME persistent_root ObjectId/null codec used by persistent_global_root. Ordinary nontransactional tables do not enter this staged-root inventory. The explicit volatile backend bypass remains. Parent authorizes this same capability guard for both object-table and offset addressing, and for these two persistent root classes only. No scalar or function-reference broadening.

Cold reconstruction of an accepted actual object wrapper is a separate type-materialization issue; this guard does not itself fix it or authorize a new disk format. All original nine-case GO placement and rollback requirements remain.
