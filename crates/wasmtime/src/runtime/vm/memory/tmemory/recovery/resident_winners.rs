//! Resident committed-candidate reduction, with no policy cap or spill storage.
//!
//! Every logical-ID/version group remains represented until final selection so
//! a newer version cannot hide an older equal-version conflict. Canonical
//! publication identity and commit eligibility are validated by the independent
//! metadata prepass; the physical origin here only preserves replay's existing
//! duplicate policy across redirects. RAM scales with distinct candidate groups.

use super::{RecoveryWinner, unpack_object_granule_id};
use crate::prelude::*;
use alloc::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Candidate {
    winner: RecoveryWinner,
    original_block: u32,
    original_offset: u32,
}

/// Collect only eligible committed publications. No object bytes are read.
/// Equal-version conflicts fail immediately and invalidate the builder, so an
/// ignored push error cannot produce a partial successful result from `finish`.
#[derive(Debug, Default)]
pub(crate) struct ResidentWinnerBuilder {
    candidates: BTreeMap<(u64, u32), Candidate>,
    poisoned: bool,
}

impl ResidentWinnerBuilder {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, winner: RecoveryWinner) -> Result<()> {
        self.push_with_origin(winner, winner.data_block, winner.data_offset)
    }

    /// Retain the ordinary source separately from the redirected destination.
    /// Identical destinations do not make differing ordinary sources identical.
    pub(crate) fn push_with_origin(
        &mut self,
        winner: RecoveryWinner,
        original_block: u32,
        original_offset: u32,
    ) -> Result<()> {
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.winner_reduction_attempts,
                valid,
            )
        });
        ensure!(!self.poisoned, "resident recovery builder requires restart");
        let key = (winner.logical_id, winner.version);
        let candidate = Candidate {
            winner,
            original_block,
            original_offset,
        };
        if let Some(previous) = self.candidates.get(&key) {
            if *previous != candidate {
                self.poisoned = true;
                if let Ok((_, object)) = unpack_object_granule_id(winner.logical_id) {
                    bail!(
                        "duplicate committed object version {} for object id {}",
                        winner.version,
                        object
                    );
                }
                bail!(
                    "duplicate committed version {} for logical id {}",
                    winner.version,
                    winner.logical_id
                );
            }
        } else {
            self.candidates.insert(key, candidate);
        }
        #[cfg(test)]
        crate::runtime::transaction::recovery_measurement::native(|n, valid| {
            crate::runtime::transaction::recovery_measurement::increment(
                &mut n.winner_reduction_successes,
                valid,
            )
        });
        Ok(())
    }

    /// Discard one already-validated fixed candidate after a validation-only
    /// gate has retained its regional latest metadata. No terminal whole-map
    /// destructor is hidden inside successful completion.
    pub(crate) fn discard_one(&mut self) -> Result<bool> {
        ensure!(!self.poisoned, "resident recovery builder requires restart");
        Ok(self.candidates.pop_first().is_some())
    }

    /// Consume all validated groups and return the latest version per logical
    /// ID, in strictly ascending logical-ID order. No whole-history clone is
    /// made; candidate nodes are consumed as the result vector is constructed.
    pub(crate) fn finish(self) -> Result<Vec<RecoveryWinner>> {
        ensure!(!self.poisoned, "resident recovery builder requires restart");
        let mut winners = Vec::<RecoveryWinner>::new();
        // BTreeMap orders versions ascending within each logical ID. Replacing
        // that group's last result therefore selects its highest version only
        // after all equal-version candidates have passed duplicate validation.
        for ((logical_id, _), candidate) in self.candidates {
            if let Some(current) = winners.last_mut() {
                if current.logical_id == logical_id {
                    *current = candidate.winner;
                    continue;
                }
            }
            winners.push(candidate.winner);
        }
        Ok(winners)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::vm::{PackedGranuleDomain, pack_object_granule_id};

    fn winner(logical_id: u64, version: u32, data_block: u32) -> RecoveryWinner {
        RecoveryWinner {
            logical_id,
            version,
            data_block,
            data_offset: 64,
        }
    }

    #[test]
    fn resident_winners_empty_input_is_empty() {
        assert!(ResidentWinnerBuilder::new().finish().unwrap().is_empty());
    }

    #[test]
    fn resident_winners_exact_duplicate_is_idempotent() {
        let candidate = winner(2, 5, 8);
        let mut builder = ResidentWinnerBuilder::new();
        builder.push(candidate).unwrap();
        builder.push(candidate).unwrap();
        builder.push_with_origin(candidate, 8, 64).unwrap();
        assert_eq!(builder.finish().unwrap(), [candidate]);
    }

    #[test]
    fn resident_winners_select_latest_in_logical_order_including_sparse_extremes() {
        let input = [
            winner(u64::MAX, 2, 90),
            winner(2, 9, 20),
            winner(0, 0, 5),
            winner(2, 1, 10),
            winner(u64::MAX, 1, 80),
        ];
        let mut builder = ResidentWinnerBuilder::new();
        for candidate in input {
            builder.push(candidate).unwrap();
        }
        assert_eq!(builder.finish().unwrap(), [input[2], input[1], input[0]]);
    }

    #[test]
    fn resident_winners_newest_cannot_hide_older_equal_version_conflict() {
        let object = pack_object_granule_id(PackedGranuleDomain::TStruct, 41).unwrap();
        let older = winner(object, 3, 10);
        let newer = winner(object, 9, 20);
        let conflict = winner(object, 3, 11);
        for input in [[older, newer], [newer, older]] {
            let mut builder = ResidentWinnerBuilder::new();
            for candidate in input {
                builder.push(candidate).unwrap();
            }
            let error = builder.push(conflict).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("duplicate committed object version 3 for object id 41")
            );
            assert!(builder.finish().is_err());
        }
    }

    #[test]
    fn resident_winners_equal_redirected_destination_keeps_original_source_conflicts() {
        let candidate = winner(4, 1, 100);
        for (original_block, original_offset) in [(30, 20), (10, 40)] {
            let mut builder = ResidentWinnerBuilder::new();
            builder.push_with_origin(candidate, 10, 20).unwrap();
            // Repeated physical copy of the same ordinary publication is fine.
            builder.push_with_origin(candidate, 10, 20).unwrap();
            let error = builder
                .push_with_origin(candidate, original_block, original_offset)
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("duplicate committed version 1 for logical id 4")
            );
            assert!(builder.push(winner(8, 2, 7)).is_err());
            assert!(builder.finish().is_err());
        }
    }

    #[test]
    fn resident_winners_same_original_with_different_destination_is_conflict() {
        let mut builder = ResidentWinnerBuilder::new();
        builder.push_with_origin(winner(4, 1, 100), 10, 20).unwrap();
        assert!(builder.push_with_origin(winner(4, 1, 101), 10, 20).is_err());
        assert!(builder.finish().is_err());
    }

    #[test]
    fn resident_winners_4200_versions_need_no_spill_and_keep_latest() {
        let mut builder = ResidentWinnerBuilder::new();
        // Descending insertion prevents insertion order from selecting latest.
        for version in (1..=4200).rev() {
            builder.push(winner(2, version, version)).unwrap();
            if version % 5 == 0 {
                builder.push(winner(2, version, version)).unwrap();
            }
        }
        assert_eq!(builder.candidates.len(), 4200);
        assert_eq!(builder.finish().unwrap(), [winner(2, 4200, 4200)]);
    }
}
