use super::*;

#[test]
fn manifest_codes_round_trip_and_zero_is_unchanged() {
    for scheme in [
        TransactionLoggingScheme::Zero,
        TransactionLoggingScheme::Undo,
        TransactionLoggingScheme::Redo,
    ] {
        let bits = scheme.manifest_bits();
        assert_eq!(bits & !TransactionLoggingScheme::MANIFEST_MASK, 0);
        // The collector's format lives in the low nibble; both must survive.
        for format in 1..=7u8 {
            assert_eq!(
                TransactionLoggingScheme::from_manifest_bits(format | bits).unwrap(),
                scheme
            );
        }
    }
    assert_eq!(TransactionLoggingScheme::Zero.manifest_bits(), 0);
    assert!(TransactionLoggingScheme::from_manifest_bits(0b0011_0001).is_err());
}
