//! Owned record-access resources. Reservations survive the operation that
//! created them and move with payload ownership; they are not read permission.

mod budget;
mod payload;

pub(crate) use budget::{
    ResourceBudget, ResourceClass, ResourceLimits, ResourceReservation, ResourceUsage,
};
pub(crate) use payload::{ChargedPayload, PayloadBuilder};
