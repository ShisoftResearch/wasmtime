//! Owned copies only: no mapped borrow escapes or overlaps nested resolution.
use super::*;

fn copy_into(source: &dyn MappedRegionSource, offset: usize, output: &mut [u8]) -> Result<()> {
    #[cfg(test)]
    super::user_read::mechanisms::mapped_copy();
    let mut called = false;
    let mut invalid = false;
    source.with_mapped_slice(offset, output.len(), &mut |bytes| {
        if called || bytes.len() != output.len() {
            invalid = true;
            bail!("invalid direct mapping callback");
        }
        called = true;
        output.copy_from_slice(bytes);
        Ok(())
    })?;
    ensure!(!invalid, "invalid direct mapping callback");
    ensure!(called, "direct mapping callback missing");
    Ok(())
}

pub(super) fn copy_exact<const N: usize>(
    source: &dyn MappedRegionSource,
    offset: usize,
    copied: impl FnOnce(usize),
) -> Result<[u8; N]> {
    let mut output = [0; N];
    copy_into(source, offset, &mut output)?;
    copied(N);
    Ok(output)
}

pub(super) fn copy_range(
    source: &dyn MappedRegionSource,
    offset: usize,
    len: usize,
    copied: impl FnOnce(usize),
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    output.try_reserve_exact(len)?;
    output.resize(len, 0);
    copy_into(source, offset, &mut output)?;
    copied(len);
    Ok(output)
}
