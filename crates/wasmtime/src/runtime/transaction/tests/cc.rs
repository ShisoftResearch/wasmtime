use super::*;

#[cfg(feature = "transaction-cc-lockbased")]
mod lock_based;
#[cfg(feature = "transaction-cc-nowait-abort")]
mod nowait_abort;
#[cfg(feature = "transaction-cc-optimistic-validation")]
mod optimistic_validation;
#[cfg(feature = "transaction-cc-strict-2pl")]
mod strict_2pl;
#[cfg(any(feature = "transaction-cc-wait-die", feature = "transaction-cc-wound-wait"))]
mod textbook_waiting;
#[cfg(feature = "transaction-cc-timestamp-ordering")]
mod timestamp_ordering;
// Every build: a partial TMemory write against another Store's commit.
mod tmemory_partial_write;
#[cfg(feature = "transaction-cc-wait-die")]
mod wait_die;
#[cfg(feature = "transaction-cc-wound-wait")]
mod wound_wait;
// Every build: the blind-write contract of `acquire_granule_write`.
mod blind_write;
// Every build: the tests return at once under a policy that never wounds.
mod wound_cleanup;
