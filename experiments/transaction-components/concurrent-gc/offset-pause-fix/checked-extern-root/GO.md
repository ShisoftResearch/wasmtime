# GO: checked nullable transactional extern pglobal admission

TLC completed 9/9 expected outcomes in evidence-v1: one exhaustive safe configuration, four deliberate fault counterexamples, and four reachability witnesses. This is a narrow composition check, not a Rust proof or native qualification.

## Authorized implementation scope

Boyle may change only CheckedModule::new's persistent-global declaration predicate and its diagnostic in runtime/transaction/reopen.rs. Preserve the existing transactional Any branch verbatim; additionally admit a transactional reference with nullable=true and Extern heap top. Keep all transactional-table, imported-root, nonnullable Extern, ordinary extern, scalar and function exclusions. No manifest, root codec, layout format or compatibility change.

Admission permits a declaration, not arbitrary durable extern values. Existing actual-value preflight must reject nonnull native extern leaves lacking an actual ObjectId before publication/current-state installation. Null and actual object wrappers continue through the ObjectId/null codec and typed cold binder. This composes native-extern-root (16 expected outcomes), recovered-extern-root (9), and this admission check; those models' source assumptions remain required.

## Source correspondence

- reopen.rs CheckedModule::new first validates collector/engine, rejects all ttables and imported roots, then checks persistent-global declaration classes before returning a checked module. Do not bypass readiness or fake checked flags.
- Manifest retains full original Wasm bytes and collector format. verify_manifest requires exact bytes; validate_instantiation also checks exact module bytes and module fingerprint namespace. Declaration changes cannot silently reopen an old module schema.
- bind_module_types enumerates ALL module types, independently of global declarations, registers struct/array layouts, and rebinds recovered persistent object runtime types by layout ID. Recovered foreign-module layouts refuse. Thus an object referenced through an extern wrapper still has the original module type/layout mapping.
- transaction_bind_recovered_globals selects the already implemented Extern branch by declared transactional heap top: null becomes native null, object becomes a rooted native wrapper through the existing converter. Any binding remains unchanged. Binding finishes only after installation.
- Existing preflight applies to native persistent actual extern leaves, including Any presentations, before irreversible publication. Private promotion/allocation before refusal is outside the no-publication-effects invariant.

## Model and limits

All combinations of eight declaration classes, four value classes and same/different manifest schema are explored. Four faults independently broaden admission, remove value preflight, use the Any cold binder, or skip schema equality; each produces its named counterexample. Witnesses establish actual nullable Extern object/null cold binding, unsupported-value refusal, and table refusal before storage creation.

The model abstracts established object layout reconstruction, wrapper rooting, byte integrity, and transactional recovery; it does not reprove those mechanisms, concurrent mutation, arbitrary native crashes, or disk I/O. Schema identity is exact manifest bytes, not a collision-freedom claim about the namespace hash alone. Existing Any declaration behavior is preserved, not expanded. No public checked table recovery support is claimed.

Native validation is still required: the three real-file pglobal child cases exercise object/null cold success and plain/I31 refusal; two added table cases must remain static no-file/no-I/O refusals with a supported Node cold-reopen counterpart. Existing strict declaration tests must not be deleted to make this pass. No prior nullable Extern rejection test was identified in focused source searches; full native matrix remains parent-owned.
