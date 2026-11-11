//! Exercise actual capture-write invalidation without exposing production
//! mutation methods to final-capture pipeline tests.
use super::{CaptureBarrier, FileBackedMemoryBlockRegion};
use crate::prelude::*;

pub(crate) fn rewrite_same_bytes_for_capture_for_test(
    native: &mut FileBackedMemoryBlockRegion,
    barrier: &mut CaptureBarrier<'_>,
) -> Result<()> {
    let bytes = native.read(0, 8)?;
    native.write_for_capture(&barrier.access(0)?, 0, &bytes)
}
