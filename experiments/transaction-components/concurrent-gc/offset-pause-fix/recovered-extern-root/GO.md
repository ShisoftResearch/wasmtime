# Typed recovered object-root materialization GO

9/9 finite TLC cases matched: four safe combinations of Any/ExactExtern and null/object, three faults and two witnesses. Existing transaction_bind_recovered_globals always passes TxnRef; ensure_global_snapshot_type accepts that only for transactional Any. ExactExtern cold binding therefore rejects even a valid encoded object or null.

Use the recovered declaration's type to select its live representation. Any keeps the existing selected transaction object/null word. ExactExtern converts an actual recovered object handle with the existing transaction_textern_convert_tany operation, then writes the native extern wrapper using GcRef/ExternalizedRef as appropriate. Null writes native extern null without allocating. The wrapper's transactional referent remains the recovered ObjectId. No disk format, LP, root identity or original native GC algorithm changes.

The existing conversion roots the transactional referent while allocating a native wrapper. Source review must verify no intervening native GC/safepoint after obtaining its raw native word and before the rooted global installation; use existing no-GC/root discipline. Complete a recovery binding only after the typed physical installation succeeds. Do not synthesize an ordinary durable extern binding from an object wrapper.

This narrow model verifies type/identity and no additional durable writes, not native allocation or pointer safety. Require actual file close/reopen tests for null exact extern and nonnull externalized object (convert back and read original object value), plus unchanged Any recovery and unsupported-leaf refusal tests. Source integration and native tests remain pending.
