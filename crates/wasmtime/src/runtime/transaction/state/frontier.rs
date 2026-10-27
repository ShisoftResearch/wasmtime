//! RGC4 frontier blob for explicit anonymous application history.
//! A baseline is a scalar, never a fabricated stream ID or object map. The
//! caller compares it separately from every retained named stream/count pair.
//! This format deliberately rejects RGC3; there is no implicit-zero fallback.

use super::*;

pub(super) const HEADER_LEN: usize = 36;

pub(super) fn header(named: u64, birth: u64, anonymous: u64) -> [u8; HEADER_LEN] {
    let mut bytes = [0; HEADER_LEN];
    bytes[..4].copy_from_slice(b"RGC4");
    // Root IDs have their own addressed blob; the reserved count stays zero.
    bytes[12..20].copy_from_slice(&named.to_le_bytes());
    bytes[20..28].copy_from_slice(&birth.to_le_bytes());
    bytes[28..36].copy_from_slice(&anonymous.to_le_bytes());
    bytes
}

pub(super) fn validate_header(bytes: &[u8], total: u64, birth: u64) -> Result<u64> {
    let h = bytes
        .get(..HEADER_LEN)
        .context("GC runtime frontier header truncated")?;
    let named = u64::from_le_bytes(h[12..20].try_into().unwrap());
    ensure!(
        &h[..4] == b"RGC4"
            && h[4..12] == [0; 8]
            && u64::from_le_bytes(h[20..28].try_into().unwrap()) == birth
            && named
                .checked_mul(12)
                .and_then(|n| n.checked_add(HEADER_LEN as u64))
                == Some(total),
        "invalid GC runtime frontier schema or coverage"
    );
    Ok(u64::from_le_bytes(h[28..36].try_into().unwrap()))
}

pub(super) fn encode(named: &BTreeMap<u32, u64>, birth: u64, anonymous: u64) -> Result<Vec<u8>> {
    let mut bytes = header(u64::try_from(named.len())?, birth, anonymous).to_vec();
    let mut total = anonymous;
    for (&stream, &count) in named {
        ensure!(
            crate::runtime::vm::block_region::is_application_log_stream(stream),
            "invalid GC runtime frontier stream"
        );
        total = total
            .checked_add(count)
            .context("GC application count overflow")?;
        bytes.extend_from_slice(&stream.to_le_bytes());
        bytes.extend_from_slice(&count.to_le_bytes());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_baseline_is_distinct_from_named_history() {
        let named = BTreeMap::from([(7, 3)]);
        let first = encode(&named, 50, 19).unwrap();
        assert_eq!(validate_header(&first, first.len() as u64, 50).unwrap(), 19);
        assert_eq!(first.len(), HEADER_LEN + 12);
        // Equal total commits does not imply the same captured replay view.
        let other = encode(&BTreeMap::from([(7, 4)]), 50, 18).unwrap();
        assert_ne!(first, other);
        let other_name = encode(&BTreeMap::from([(8, 3)]), 50, 19).unwrap();
        assert_ne!(first, other_name);
    }

    #[test]
    fn old_schema_coverage_mismatch_and_count_overflow_reject() {
        let bytes = encode(&BTreeMap::new(), 50, 1).unwrap();
        let mut old = bytes.clone();
        old[..4].copy_from_slice(b"RGC3");
        assert!(validate_header(&old, old.len() as u64, 50).is_err());
        assert!(validate_header(&bytes[..28], bytes.len() as u64, 50).is_err());
        assert!(validate_header(&bytes, bytes.len() as u64 + 12, 50).is_err());
        assert!(validate_header(&bytes, bytes.len() as u64, 51).is_err());
        assert!(encode(&BTreeMap::from([(7, 1)]), 50, u64::MAX).is_err());
    }
}
