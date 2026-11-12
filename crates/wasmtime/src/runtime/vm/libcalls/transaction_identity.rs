//! Identity-only comparison for offset transactional references. Physical
//! versions and forwarding destinations do not change an object's identity.

use crate::prelude::*;
use crate::runtime::store::StoreOpaque;
use crate::runtime::transaction::ObjectId;
use crate::runtime::transaction::direct_address::DirectRef;
use wasmtime_environ::TransactionRefBits;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Identity {
    Null,
    I31(i32),
    Object(ObjectId),
    Extern(u32),
}

fn identity(store: &mut StoreOpaque, raw: TransactionRefBits) -> Result<Identity> {
    Ok(match DirectRef::decode(raw)? {
        DirectRef::Null => Identity::Null,
        DirectRef::I31(value) => Identity::I31(value),
        DirectRef::Persistent(_) | DirectRef::Volatile(_) => {
            // Resolve the physical header with current backing/incarnation and
            // generation admission, never an ObjectId-to-address lookup. This
            // needs no payload read permission or active atomic block.
            Identity::Object(
                store
                    .transaction_state()
                    .object_id_for_transaction_ref_handle(store.transaction_object_table(), raw)?,
            )
        }
        DirectRef::Extern(_) => {
            // Bridge handles are process-local names, not native identities.
            // Resolve their Store-owned roots so distinct aliases compare by
            // the ordinary canonical extern identity. This does not run GC.
            Identity::Extern(store.direct_extern_native_raw(raw)?)
        }
    })
}

/// Returns 0/1; Result<u32>'s existing host ABI reserves u64::MAX for unwind.
pub(super) fn transaction_ref_eq(
    store: &mut StoreOpaque,
    lhs: TransactionRefBits,
    rhs: TransactionRefBits,
) -> Result<u32> {
    let lhs_identity = identity(store, lhs)?;
    // Even equal physical words must first pass current source-generation
    // validation; equality must not turn a stale reference into an accepted one.
    if lhs == rhs {
        return Ok(1);
    }
    Ok(u32::from(lhs_identity == identity(store, rhs)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AsContextMut;
    use crate::runtime::transaction::direct_address::PersistentDirectRef;
    use crate::runtime::vm::VMStore;

    #[test]
    fn transaction_identity_null_and_i31_need_no_active_transaction() -> Result<()> {
        let mut store = crate::Store::<()>::default();
        let store = store.as_context_mut().0.store_opaque_mut();
        let words = [
            DirectRef::Null,
            DirectRef::I31(0),
            DirectRef::I31(-1),
            DirectRef::I31(-0x4000_0000),
            DirectRef::I31(0x3fff_ffff),
        ];
        assert!(store.transaction_state().active_transaction().is_none());
        for lhs in words {
            for rhs in words {
                assert_eq!(
                    transaction_ref_eq(store, lhs.as_raw()?, rhs.as_raw()?)?,
                    u32::from(lhs == rhs)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn transaction_identity_raw_equality_does_not_bypass_validation() -> Result<()> {
        let mut store = crate::Store::<()>::default();
        let store = store.as_context_mut().0.store_opaque_mut();
        for raw in [
            4, // Invalid direct tag.
            DirectRef::Volatile(2).as_raw()?,
            DirectRef::Extern(2).as_raw()?,
            PersistentDirectRef::new(4, 0)?.as_raw(),
        ] {
            assert!(transaction_ref_eq(store, raw, raw).is_err());
        }
        Ok(())
    }

    #[test]
    fn transaction_identity_unequal_words_still_validate_both_operands() -> Result<()> {
        let mut store = crate::Store::<()>::default();
        let store = store.as_context_mut().0.store_opaque_mut();
        let valid = [0, DirectRef::I31(0).as_raw()?, DirectRef::I31(-1).as_raw()?];
        let invalid = [
            (1_u64 << 32) | 1, // Noncanonical, widened native i31 bits.
            DirectRef::Volatile(2).as_raw()?,
            DirectRef::Extern(2).as_raw()?,
            PersistentDirectRef::new(4, 0)?.as_raw(),
        ];
        for good in valid {
            for bad in invalid {
                assert!(transaction_ref_eq(store, good, bad).is_err());
                assert!(transaction_ref_eq(store, bad, good).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn transaction_identity_volatile_objects_compare_without_payload_permissions() -> Result<()> {
        let mut store = crate::Store::<()>::default();
        let store = store.as_context_mut().0.store_opaque_mut();
        let objects = store.transaction_object_table_mut();
        let first = objects.allocate_struct(vec![])?;
        let second = objects.allocate_struct(vec![])?;
        let first =
            DirectRef::Volatile(objects.transaction_ref_handle_for_object_id(first)?).as_raw()?;
        let second =
            DirectRef::Volatile(objects.transaction_ref_handle_for_object_id(second)?).as_raw()?;
        assert_eq!(transaction_ref_eq(store, first, first)?, 1);
        assert_eq!(transaction_ref_eq(store, first, second)?, 0);
        assert_eq!(transaction_ref_eq(store, second, first)?, 0);
        assert_eq!(transaction_ref_eq(store, first, 0)?, 0);
        assert!(store.transaction_state().active_transaction().is_none());
        Ok(())
    }

    #[cfg(feature = "gc")]
    #[test]
    fn transaction_identity_externs_use_native_identity_not_host_payload() -> Result<()> {
        let mut store = crate::Store::<()>::default();
        let first = crate::ExternRef::new(&mut store, 17_u32)?;
        let second = crate::ExternRef::new(&mut store, 17_u32)?;
        let store = store.as_context_mut().0.store_opaque_mut();
        let _scope = store.transaction_enter_extern_scope();
        let first_raw = store.transaction_extern_handle(first)?;
        let alias_raw = store.transaction_extern_handle(first)?;
        let second_raw = store.transaction_extern_handle(second)?;
        assert_eq!(transaction_ref_eq(store, first_raw, alias_raw)?, 1);
        assert_eq!(transaction_ref_eq(store, first_raw, second_raw)?, 0);
        assert_eq!(transaction_ref_eq(store, first_raw, 0)?, 0);
        Ok(())
    }

    #[cfg(feature = "gc")]
    #[test]
    fn transaction_identity_extern_aliases_match_native_equality_including_i31() -> Result<()> {
        let mut store = crate::Store::<()>::default();
        let host = crate::ExternRef::new(&mut store, 7_u32)?;
        let other_host = crate::ExternRef::new(&mut store, 7_u32)?;
        let any = crate::AnyRef::from_i31(&mut store, crate::I31::wrapping_u32(7));
        let wrapped_i31 = crate::ExternRef::convert_any(&mut store, any)?;
        let alias_i31 = crate::ExternRef::convert_any(&mut store, any)?;
        let other_any = crate::AnyRef::from_i31(&mut store, crate::I31::wrapping_u32(8));
        let other_i31 = crate::ExternRef::convert_any(&mut store, other_any)?;
        let references = [host, host, other_host, wrapped_i31, alias_i31, other_i31];
        for lhs in references {
            for rhs in references {
                let expected = crate::Rooted::ref_eq(&store, &lhs, &rhs)?;
                let opaque = store.as_context_mut().0.store_opaque_mut();
                let _scope = opaque.transaction_enter_extern_scope();
                let lhs = opaque.transaction_extern_handle(lhs)?;
                let rhs = opaque.transaction_extern_handle(rhs)?;
                assert_eq!(transaction_ref_eq(opaque, lhs, rhs)?, u32::from(expected));
                assert_eq!(transaction_ref_eq(opaque, lhs, 0)?, 0);
                assert_eq!(transaction_ref_eq(opaque, 0, rhs)?, 0);
            }
        }
        Ok(())
    }
}
