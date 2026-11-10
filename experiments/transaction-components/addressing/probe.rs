//! Model-only resolver experiment; not runtime qualification.
#![allow(dead_code)]
#[path = "../../../crates/wasmtime/src/runtime/transaction/ids.rs"]
mod ids;
use ids::ObjectId;
#[cfg(not(any(feature = "resolver-sparse", feature = "resolver-dense")))]
compile_error!("select resolver-sparse or resolver-dense");
#[cfg(all(
    not(feature = "comparison"),
    feature = "resolver-sparse",
    feature = "resolver-dense"
))]
compile_error!("select one policy, or enable comparison: resolver-sparse + resolver-dense");
#[cfg(feature = "resolver-dense")]
#[path = "resolver/dense.rs"]
mod dense;
#[cfg(feature = "resolver-dense")]
use dense::Dense;
#[cfg(feature = "resolver-sparse")]
#[path = "resolver/sparse.rs"]
mod sparse;
#[cfg(feature = "resolver-sparse")]
use sparse::Sparse;

use std::collections::BTreeMap;
fn id(n: u64) -> ObjectId {
    ObjectId { object_index: n }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Source {
    incarnation: u64,
    generation: u32,
    offset: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    object: ObjectId,
    version: u32,
    source: Source,
    edges: Vec<ObjectId>,
}
trait Resolver: Default {
    fn put(&mut self, r: Record);
    fn get(&self, id: ObjectId) -> Option<&Record>;
    fn remove(&mut self, id: ObjectId);
    fn resolve(&self, id: ObjectId, version: u32, source: Source) -> Option<&Record> {
        self.get(id)
            .filter(|r| r.object == id && r.version == version && r.source == source)
    }
    // Input is already selected and validated recovery winners, NOT raw log entries.
    fn reconstruct(winners: &[Record]) -> Result<Self, &'static str> {
        let mut result = Self::default();
        for r in winners {
            if result.get(r.object).is_some() {
                return Err("duplicate winner");
            }
            result.put(r.clone());
        }
        Ok(result)
    }
}
fn record(n: u64) -> Record {
    Record {
        object: id(n),
        version: 3,
        source: Source {
            incarnation: 1,
            generation: 2,
            offset: n * 64,
        },
        edges: vec![],
    }
}
// Reservation before traversal models local-to-durable promotion, preserving alias classes.
fn promote<R: Resolver>(
    src: &BTreeMap<ObjectId, Vec<ObjectId>>,
    root: ObjectId,
    dst: &mut R,
    memo: &mut BTreeMap<ObjectId, ObjectId>,
) -> ObjectId {
    if let Some(&target) = memo.get(&root) {
        return target;
    }
    let target = id(100 + memo.len() as u64);
    memo.insert(root, target);
    let mut r = record(target.object_index);
    r.edges = src[&root]
        .iter()
        .map(|&child| promote(src, child, dst, memo))
        .collect();
    dst.put(r);
    target
}
fn contract<R: Resolver>() {
    let mut r = R::default();
    let original = record(7);
    r.put(original.clone());
    let alias = id(7);
    assert_eq!(r.get(alias), Some(&original));
    let mut moved = original.clone();
    moved.source.offset = 900;
    r.put(moved.clone());
    assert!(r.resolve(alias, 3, original.source).is_none());
    assert_eq!(r.resolve(alias, 3, moved.source), Some(&moved));
    assert!(r.resolve(alias, 2, moved.source).is_none());
    for source in [
        Source {
            generation: 9,
            ..moved.source
        },
        Source {
            incarnation: 9,
            ..moved.source
        },
    ] {
        assert!(r.resolve(alias, 3, source).is_none());
    }
    r.remove(alias);
    assert!(r.get(alias).is_none());
    // Physical location reused by a different logical ID must not revive the old ID.
    let mut other = moved.clone();
    other.object = id(8);
    r.put(other.clone());
    assert!(r.get(alias).is_none());
    let rebuilt = R::reconstruct(&[other.clone()]).unwrap();
    assert_eq!(rebuilt.get(id(8)), Some(&other));
    assert!(rebuilt.get(alias).is_none());
    assert!(R::reconstruct(&[other.clone(), other]).is_err());
    let graph = BTreeMap::from([(id(0), vec![id(1), id(1)]), (id(1), vec![id(0)])]);
    let mut memo = BTreeMap::new();
    let root = promote(&graph, id(0), &mut r, &mut memo);
    let a = r.get(root).unwrap().clone();
    assert_eq!(a.edges[0], a.edges[1]);
    assert_eq!(r.get(a.edges[0]).unwrap().edges, vec![root]);
    assert_eq!(promote(&graph, id(0), &mut r, &mut memo), root);
    let winners = vec![
        r.get(root).unwrap().clone(),
        r.get(a.edges[0]).unwrap().clone(),
    ];
    let rebuilt = R::reconstruct(&winners).unwrap();
    assert_eq!(rebuilt.get(root), r.get(root));
    assert_eq!(rebuilt.get(a.edges[0]), r.get(a.edges[0]));
}
#[cfg(feature = "resolver-dense")]
#[test]
fn dense_contract() {
    contract::<Dense>();
}
#[cfg(feature = "resolver-sparse")]
#[test]
fn sparse_contract() {
    contract::<Sparse>();
}
#[cfg(all(feature = "resolver-dense", feature = "resolver-sparse"))]
#[test]
fn differential_holes_and_replacement() {
    let mut d = Dense::default();
    let mut s = Sparse::default();
    for n in [0, 3, 4096, 17, 3] {
        d.put(record(n));
        s.put(record(n));
    }
    d.remove(id(17));
    s.remove(id(17));
    for n in 0..4100 {
        assert_eq!(d.get(id(n)), s.get(id(n)));
    }
    assert_eq!(d.0.len(), 4097);
    assert_eq!(s.0.len(), 3);
    println!(
        "dense slots={} sparse entries={} model slot bytes={}",
        d.0.len(),
        s.0.len(),
        std::mem::size_of::<Option<Record>>()
    );
}
// Model admission boundary: the winner identity is independent of record bytes.
fn reconstruct_checked<R: Resolver>(winners: &[(ObjectId, Record)]) -> Result<R, &'static str> {
    for (expected, record) in winners {
        if *expected != record.object {
            return Err("winner/record object mismatch");
        }
    }
    R::reconstruct(&winners.iter().map(|(_, r)| r.clone()).collect::<Vec<_>>())
}
#[test]
fn forged_recovery_record_object_mismatch() {
    let valid = record(7);
    let mut forged = valid.clone();
    forged.object = id(8); // Same version/source, wrong object's bytes.
    let input = [(id(7), forged)];
    fn check<R: Resolver>(input: &[(ObjectId, Record)], valid: Record) {
        assert!(matches!(
            reconstruct_checked::<R>(input),
            Err("winner/record object mismatch")
        ));
        assert_eq!(
            reconstruct_checked::<R>(&[(id(7), valid.clone())])
                .unwrap()
                .get(id(7)),
            Some(&valid)
        );
    }
    #[cfg(feature = "resolver-dense")]
    check::<Dense>(&input, valid.clone());
    #[cfg(feature = "resolver-sparse")]
    check::<Sparse>(&input, valid);
}
#[test]
fn raw_address_negative_control() {
    let mut memory = BTreeMap::from([(64u64, id(1))]);
    let raw_handle = 64;
    memory.remove(&64);
    memory.insert(128, id(1));
    assert_eq!(memory.get(&raw_handle), None); // relocation loses identity
    memory.insert(64, id(2));
    assert_eq!(memory[&raw_handle], id(2)); // reuse silently changes identity
    assert_ne!(memory[&raw_handle], id(1));
}
fn main() {
    println!(
        "Model-only; run rustc --test probe.rs with --cfg feature=\"resolver-sparse\" (or resolver-dense) and the resulting executable."
    );
}
