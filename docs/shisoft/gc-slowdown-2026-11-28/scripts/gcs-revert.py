# gcs-revert.py <publication_binding.rs>: restore the pre-fix skip condition (no policy installed) in place, keeping the
# test counter, to show the regression test fails without the fix.
import sys, re
p = sys.argv[1]; s = open(p).read()
start = s.index("fn publication_bootstrap_is_current(")
end = s.index("\n}\n", start) + 3
old = '''fn publication_bootstrap_is_current(
    runtime: &TransactionRegionRuntime,
    regions: &[PublicationBootstrapRegion],
) -> Result<bool> {
    let mut authority = Vec::with_capacity(regions.len());
    for (index, region) in regions.iter().enumerate() {
        if region.scope.region as usize != index || region.slot.policy()?.is_some() {
            return Ok(false);
        }
        let revision = region.slot.revision()?;
        if revision.batch.is_some() {
            return Ok(false);
        }
        authority.push((region.scope, revision));
    }
    let slots = regions.iter().map(|r| r.slot.clone()).collect::<Vec<_>>();
    runtime.durable_stream_issuer_is_current(&slots, None, &authority)
}
'''
open(p, "w").write(s[:start] + old + s[end:])
