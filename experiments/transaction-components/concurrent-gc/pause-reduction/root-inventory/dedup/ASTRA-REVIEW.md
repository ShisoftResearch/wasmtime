# Astra source and model review

Final verdict: GO for original-order success-only fullbits memoization under
fixed successful identity/sole-Store ownership. The initial unconditional
input-dedup GO was explicitly revoked after examining .ok() and fallible backing
metadata/permit/lease operations. Failed None lookups must remain retryable.
Insert only after successful canonical normalization.

Normalization refreshes shared directory/layout/slot state and can allocate an
internal u32 handle; repeats reuse it. An unknown token becoming known through
that allocation aliases an already normalized object. No physical identity or
existing handle association is remapped inside the supported boundary.
Resolution still performs ordinary source admission for each unique success.
The later GC barrier is not the source of normalization's exclusion guarantee.

Astra reviewed RootDedup.tla, checks.json and the final report: 12/12 matched,
model/checks byte-equal to frozen inputs. Failed lookups never enter the Success
set; each skipped successful key adds no new root. Unknown6 activation only
adds already-rooted A and is a valid abstraction.

Limits: the model shares one outcome per original input position, not a global
nth-I/O schedule; normalization errors/abort and post-success refresh errors are
not separate actions. High65536 represents distinct full keys, not native 64-bit
arithmetic; native low32-collision coverage is still appropriate. Immutable-input
assertion is not a proof of native mapping exclusion. No new blocker found.
No reviewer edits, TLC reruns or Cargo runs.
