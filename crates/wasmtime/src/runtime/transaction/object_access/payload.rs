use super::{ResourceBudget, ResourceClass, ResourceReservation};
use crate::prelude::*;
use crate::runtime::transaction::{ObjectKind, ObjectPayload, ObjectValue};
use alloc::vec::Vec;
use core::mem::size_of;

fn values(payload: &ObjectPayload) -> &Vec<ObjectValue> {
    match payload {
        ObjectPayload::Struct(values) | ObjectPayload::Array(values) => values,
    }
}

fn bytes(capacity: usize) -> Result<usize> {
    capacity
        .checked_mul(size_of::<ObjectValue>())
        .and_then(|n| n.checked_add(size_of::<ObjectPayload>()))
        .context("charged payload capacity overflow")
}

/// Returned payloads retain accounting for their entire lifetime. Borrowing
/// allows read access; there is no consuming conversion to an uncharged Vec.
#[derive(Debug)]
pub(crate) struct ChargedPayload {
    // Payload drops before its reservation releases the capacity.
    payload: ObjectPayload,
    reservation: ResourceReservation,
}

impl ChargedPayload {
    /// Admit already caller-owned data without copying it. This accounts its
    /// retained lifetime, not the construction of that preexisting input.
    pub(crate) fn try_adopt(
        payload: ObjectPayload,
        budget: &ResourceBudget,
        class: ResourceClass,
    ) -> Result<Self> {
        ensure!(class.permits_payload(), "invalid payload resource class");
        let reservation = budget.reserve(class, bytes(values(&payload).capacity())?)?;
        Ok(Self {
            payload,
            reservation,
        })
    }

    pub(crate) fn as_payload(&self) -> &ObjectPayload {
        &self.payload
    }
    pub(crate) fn values(&self) -> &[ObjectValue] {
        values(&self.payload)
    }
    pub(crate) fn capacity(&self) -> usize {
        values(&self.payload).capacity()
    }
    pub(crate) fn reserved_bytes(&self) -> usize {
        self.reservation.bytes()
    }
    pub(crate) fn class(&self) -> ResourceClass {
        self.reservation.class()
    }

    pub(crate) fn try_clone(&self) -> Result<Self> {
        let mut builder = PayloadBuilder::new(
            self.reservation.budget(),
            self.class(),
            self.payload.kind(),
            self.values().len(),
        )?;
        builder.extend(self.values())?;
        builder.finish()
    }

    pub(crate) fn reclassify(&mut self, class: ResourceClass) -> Result<()> {
        ensure!(class.permits_payload(), "invalid payload resource class");
        self.reservation.reclassify(class)
    }
}

/// Reserve before decoding or cloning. The fixed vector cannot grow during a
/// streaming decode; a failed or incomplete builder releases both data and quota.
#[derive(Debug)]
pub(crate) struct PayloadBuilder {
    kind: ObjectKind,
    expected: usize,
    values: Vec<ObjectValue>,
    reservation: ResourceReservation,
}

impl PayloadBuilder {
    pub(crate) fn new(
        budget: &ResourceBudget,
        class: ResourceClass,
        kind: ObjectKind,
        count: usize,
    ) -> Result<Self> {
        ensure!(
            matches!(kind, ObjectKind::Struct | ObjectKind::Array),
            "invalid payload object kind"
        );
        ensure!(class.permits_payload(), "invalid payload resource class");
        let reservation = budget.reserve(class, bytes(count)?)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(count)
            .context("cannot reserve payload vector")?;
        ensure!(
            values.capacity() == count,
            "payload allocator exceeded reserved capacity"
        );
        Ok(Self {
            kind,
            expected: count,
            values,
            reservation,
        })
    }

    pub(crate) fn push(&mut self, value: ObjectValue) -> Result<()> {
        ensure!(
            self.values.len() < self.expected,
            "payload decoder exceeded declared slot count"
        );
        self.values.push(value);
        Ok(())
    }

    pub(crate) fn extend(&mut self, values: &[ObjectValue]) -> Result<()> {
        ensure!(
            values.len() <= self.expected - self.values.len(),
            "payload decoder exceeded declared slot count"
        );
        self.values.extend_from_slice(values);
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<ChargedPayload> {
        ensure!(
            self.values.len() == self.expected,
            "payload decoder did not complete declared slot count"
        );
        let payload = match self.kind {
            ObjectKind::Struct => ObjectPayload::Struct(self.values),
            ObjectKind::Array => ObjectPayload::Array(self.values),
            _ => unreachable!(),
        };
        Ok(ChargedPayload {
            payload,
            reservation: self.reservation,
        })
    }
}

#[cfg(test)]
mod tests;
