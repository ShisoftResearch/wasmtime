//! Model only: atomic persistence cells, one writer, two objects, fixed E.
//! No runtime imports: actual types require Wasmtime's crate/dependency graph.
#[derive(Clone, Copy, Debug)]
enum Policy {
    Whole,
    Delta,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ack {
    NotCommitted,
    Committed,
    Unknown,
}
type Object = [u64; 4];
const E: [Object; 2] = [[10, 20, 30, 40], [50, 60, 70, 80]];
const NEXT: [Object; 2] = [[10, 21, 30, 40], [50, 60, 71, 80]];

// Encodings share publication ordering. This is not a runtime policy knob.
trait PublicationEncoding {
    fn encode(id: usize, base: u64, version: u64, old: Object, new: Object) -> Vec<u8>;
    fn dependencies(bytes: &[u8]) -> Result<Vec<u64>, &'static str>;
    fn materialize(
        bytes: &[u8],
        bases: &[(u64, Object)],
    ) -> Result<(usize, u64, Object), &'static str>;
}
struct WholeEncoding;
struct DeltaEncoding;
impl PublicationEncoding for WholeEncoding {
    fn encode(id: usize, base: u64, version: u64, old: Object, new: Object) -> Vec<u8> {
        encode(Policy::Whole, id, base, version, old, new)
    }
    fn dependencies(bytes: &[u8]) -> Result<Vec<u64>, &'static str> {
        if bytes.first() != Some(&0) {
            return Err("bad whole tag");
        }
        decode(bytes, &[])?;
        Ok(vec![])
    }
    fn materialize(
        bytes: &[u8],
        bases: &[(u64, Object)],
    ) -> Result<(usize, u64, Object), &'static str> {
        Self::dependencies(bytes)?;
        decode(bytes, bases)
    }
}
impl PublicationEncoding for DeltaEncoding {
    fn encode(id: usize, base: u64, version: u64, old: Object, new: Object) -> Vec<u8> {
        encode(Policy::Delta, id, base, version, old, new)
    }
    fn dependencies(bytes: &[u8]) -> Result<Vec<u64>, &'static str> {
        if bytes.first() != Some(&1) {
            return Err("bad delta tag");
        }
        let base = word(bytes, 10)?;
        // Dummy base validates framing only; dependency identity remains explicit.
        decode(bytes, &[(base, [0; 4])])?;
        Ok(vec![base])
    }
    fn materialize(
        bytes: &[u8],
        bases: &[(u64, Object)],
    ) -> Result<(usize, u64, Object), &'static str> {
        Self::dependencies(bytes)?;
        decode(bytes, bases)
    }
}
fn generic_roundtrip<P: PublicationEncoding>(id: usize) -> (usize, Vec<u64>, Object) {
    let b = P::encode(id, 0, 1, E[id], NEXT[id]);
    (
        b.len(),
        P::dependencies(&b).unwrap(),
        P::materialize(&b, &[(0, E[id])]).unwrap().2,
    )
}

// Distinct byte encodings: full independent image vs base-dependent patch.
fn encode(p: Policy, id: usize, base: u64, version: u64, old: Object, new: Object) -> Vec<u8> {
    let mut b = vec![
        match p {
            Policy::Whole => 0,
            Policy::Delta => 1,
        },
        id as u8,
    ];
    b.extend(version.to_le_bytes());
    match p {
        Policy::Whole => {
            for v in new {
                b.extend(v.to_le_bytes());
            }
        }
        Policy::Delta => {
            b.extend(base.to_le_bytes());
            let changes: Vec<_> = (0..4).filter(|&i| old[i] != new[i]).collect();
            b.push(changes.len() as u8);
            for i in changes {
                b.push(i as u8);
                b.extend(new[i].to_le_bytes());
            }
        }
    }
    b
}
fn word(b: &[u8], offset: usize) -> Result<u64, &'static str> {
    Ok(u64::from_le_bytes(
        b.get(offset..offset + 8)
            .ok_or("truncated")?
            .try_into()
            .unwrap(),
    ))
}
fn decode(b: &[u8], versions: &[(u64, Object)]) -> Result<(usize, u64, Object), &'static str> {
    let id = *b.get(1).ok_or("truncated")? as usize;
    if id >= 2 {
        return Err("bad object");
    }
    let v = word(b, 2)?;
    let object = match b[0] {
        0 => {
            if b.len() != 42 {
                return Err("bad image length");
            }
            [word(b, 10)?, word(b, 18)?, word(b, 26)?, word(b, 34)?]
        }
        1 => {
            let base = word(b, 10)?;
            if v <= base {
                return Err("bad version");
            }
            let mut object = versions
                .iter()
                .find(|(n, _)| *n == base)
                .ok_or("missing delta base")?
                .1;
            let n = *b.get(18).ok_or("truncated")? as usize;
            if n > 4 || b.len() != 19 + n * 9 {
                return Err("bad delta length");
            }
            let mut seen = [false; 4];
            for i in 0..n {
                let at = b[19 + i * 9] as usize;
                if at >= 4 || seen[at] {
                    return Err("bad field");
                }
                seen[at] = true;
                object[at] = word(b, 20 + i * 9)?;
            }
            object
        }
        _ => return Err("bad tag"),
    };
    Ok((id, v, object))
}
#[derive(Clone, Debug)]
enum Op {
    Store(usize, Vec<u8>),
    Flush(usize),
    Fence,
    Ack,
}
// Each transaction reserves 5 cells: two bodies, two index entries, final LP.
// LP stands for the final-entry commit-bit publication, not a proposed new log.
fn operations(p: Policy, tx: usize, old: [Object; 2], new: [Object; 2], abort: bool) -> Vec<Op> {
    let s = tx * 5;
    let mut ops = vec![];
    for i in 0..2 {
        ops.push(Op::Store(
            s + i,
            encode(p, i, tx as u64, tx as u64 + 1, old[i], new[i]),
        ));
    }
    for i in 0..2 {
        ops.push(Op::Flush(s + i));
    }
    ops.push(Op::Fence);
    for i in 0..2 {
        ops.push(Op::Store(s + 2 + i, vec![tx as u8, i as u8]));
    }
    for i in 0..2 {
        ops.push(Op::Flush(s + 2 + i));
    }
    ops.push(Op::Fence);
    if !abort {
        ops.push(Op::Store(s + 4, vec![tx as u8, 1]));
        ops.push(Op::Flush(s + 4));
        ops.push(Op::Fence);
        ops.push(Op::Ack);
    }
    ops
}
#[derive(Clone)]
struct Media {
    durable: Vec<Option<Vec<u8>>>,
    dirty: Vec<Option<Vec<u8>>>,
    flushed: Vec<bool>,
    ack: Ack,
    // Immutable baseline bodies also serve E reads; never overwritten.
    retained: [Vec<u8>; 2],
}
impl Media {
    fn new() -> Self {
        Self {
            durable: vec![None; 15],
            dirty: vec![None; 15],
            flushed: vec![false; 15],
            ack: Ack::NotCommitted,
            retained: std::array::from_fn(|i| encode(Policy::Whole, i, 0, 0, E[i], E[i])),
        }
    }
    fn read_e(&self) -> [Object; 2] {
        std::array::from_fn(|i| decode(&self.retained[i], &[]).unwrap().2)
    }
    fn step(&mut self, op: &Op) {
        match op {
            Op::Store(i, b) => {
                self.dirty[*i] = Some(b.clone());
                if i % 5 == 4 {
                    self.ack = Ack::Unknown;
                }
            }
            Op::Flush(i) => self.flushed[*i] = true,
            Op::Fence => {
                for i in 0..15 {
                    if self.flushed[i] {
                        if let Some(b) = self.dirty[i].take() {
                            self.durable[i] = Some(b);
                        }
                        self.flushed[i] = false;
                    }
                }
            }
            Op::Ack => self.ack = Ack::Committed,
        }
    }
    // At any crash, any subset of unfenced stores may already have persisted.
    fn crashes(&self) -> Vec<Vec<Option<Vec<u8>>>> {
        let pending: Vec<_> = (0..15).filter(|&i| self.dirty[i].is_some()).collect();
        (0..1usize << pending.len())
            .map(|mask| {
                let mut d = self.durable.clone();
                for (bit, &i) in pending.iter().enumerate() {
                    if mask & (1 << bit) != 0 {
                        d[i] = self.dirty[i].clone();
                    }
                }
                d
            })
            .collect()
    }
}
fn recover(
    d: &[Option<Vec<u8>>],
    baseline: Option<[Object; 2]>,
) -> Result<[Object; 2], &'static str> {
    let mut history: [Vec<(u64, Object)>; 2] =
        std::array::from_fn(|i| baseline.map(|b| vec![(0, b[i])]).unwrap_or_default());
    for tx in 0..3 {
        let s = tx * 5;
        if d[s + 4].is_none() {
            continue;
        } // provisional bodies/entries have no visibility
        if d[s + 4].as_deref() != Some(&[tx as u8, 1][..]) {
            return Err("bad LP");
        }
        let mut staged = vec![];
        for i in 0..2 {
            if d[s + 2 + i].as_deref() != Some(&[tx as u8, i as u8][..]) {
                return Err("missing entry");
            }
            let (id, v, o) = decode(
                d[s + i].as_ref().ok_or("missing committed body")?,
                &history[i],
            )?;
            if id != i || v != tx as u64 + 1 {
                return Err("identity mismatch");
            }
            staged.push((id, v, o));
        }
        for (id, v, o) in staged {
            history[id].push((v, o));
        }
    }
    Ok([
        history[0].last().ok_or("missing object")?.1,
        history[1].last().ok_or("missing object")?.1,
    ])
}
fn main() {
    assert_eq!(generic_roundtrip::<WholeEncoding>(0), (42, vec![], NEXT[0]));
    assert_eq!(
        generic_roundtrip::<DeltaEncoding>(0),
        (28, vec![0], NEXT[0])
    );
    for p in [Policy::Whole, Policy::Delta] {
        let bytes: usize = (0..2)
            .map(|i| encode(p, i, 0, 1, E[i], NEXT[i]).len())
            .sum();
        println!(
            "{p:?}: two-object body bytes={bytes}; body stores=2; entry stores=2; LP stores=1; flush requests=5; fences=3"
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_boundary_and_unfenced_persistence_subset() {
        let mut cases = 0;
        for p in [Policy::Whole, Policy::Delta] {
            let ops = operations(p, 0, E, NEXT, false);
            for cut in 0..=ops.len() {
                let mut m = Media::new();
                for op in &ops[..cut] {
                    m.step(op);
                }
                for d in m.crashes() {
                    let committed = d[4].is_some();
                    assert_eq!(
                        recover(&d, Some(E)).unwrap(),
                        if committed { NEXT } else { E },
                        "{p:?} cut={cut}"
                    );
                    match m.ack {
                        Ack::NotCommitted => assert!(!committed),
                        Ack::Committed => assert!(committed),
                        Ack::Unknown => {}
                    }
                    assert_eq!(m.read_e(), E);
                    cases += 1;
                }
            }
        }
        println!("exhausted {cases} crash images across both encodings");
    }
    #[test]
    fn unknown_ack_can_recover_either_outcome() {
        for p in [Policy::Whole, Policy::Delta] {
            let mut m = Media::new();
            for op in operations(p, 0, E, NEXT, false) {
                m.step(&op);
                if matches!(op, Op::Store(4, _)) {
                    break;
                }
            }
            assert_eq!(m.ack, Ack::Unknown);
            let images = m.crashes();
            assert!(images.iter().any(|d| recover(d, Some(E)) == Ok(E)));
            assert!(images.iter().any(|d| recover(d, Some(E)) == Ok(NEXT)));
        }
    }
    #[test]
    fn aborted_transaction_cannot_leak_into_later_commit_or_e() {
        for p in [Policy::Whole, Policy::Delta] {
            let mut m = Media::new();
            for op in operations(p, 0, E, NEXT, false) {
                m.step(&op);
            }
            for op in operations(p, 1, NEXT, [[999; 4]; 2], true) {
                m.step(&op);
            }
            assert_eq!(recover(&m.durable, Some(E)), Ok(NEXT));
            let final_state = [[10, 21, 31, 40], [51, 60, 71, 80]];
            // tx2 delta's base is committed version 1, never aborted version 2.
            let mut ops = operations(p, 2, NEXT, final_state, false);
            for i in 0..2 {
                ops[i] = Op::Store(10 + i, encode(p, i, 1, 3, NEXT[i], final_state[i]));
            }
            for cut in 0..=ops.len() {
                let mut trial = m.clone();
                trial.ack = Ack::NotCommitted;
                for op in &ops[..cut] {
                    trial.step(op);
                }
                for d in trial.crashes() {
                    assert_eq!(
                        recover(&d, Some(E)).unwrap(),
                        if d[14].is_some() { final_state } else { NEXT }
                    );
                    assert_eq!(trial.read_e(), E);
                }
            }
        }
    }
    #[test]
    fn delta_requires_base_whole_image_is_independent() {
        for p in [Policy::Whole, Policy::Delta] {
            let mut m = Media::new();
            for op in operations(p, 0, E, NEXT, false) {
                m.step(&op);
            }
            match p {
                Policy::Whole => assert_eq!(recover(&m.durable, None), Ok(NEXT)),
                Policy::Delta => assert_eq!(recover(&m.durable, None), Err("missing delta base")),
            }
        }
    }
    #[test]
    fn later_delta_keeps_intermediate_base_and_lost_ack_is_committed() {
        let mut m = Media::new();
        for op in operations(Policy::Delta, 0, E, NEXT, false) {
            m.step(&op);
        }
        let final_state = [[11, 21, 30, 40], [50, 61, 71, 80]];
        m.ack = Ack::NotCommitted;
        for op in operations(Policy::Delta, 1, NEXT, final_state, false) {
            if matches!(op, Op::Ack) {
                break;
            }
            m.step(&op);
        }
        assert_eq!(m.ack, Ack::Unknown); // durable LP, reply never delivered
        assert_eq!(recover(&m.durable, Some(m.read_e())), Ok(final_state));
        assert_eq!(m.read_e(), E);
        m.durable[4] = None; // unsafe removal of base publication proof
        assert_eq!(
            recover(&m.durable, Some(m.read_e())),
            Err("missing delta base")
        );
    }
    #[test]
    fn malformed_base_and_encoding_dependency_interface() {
        let b = DeltaEncoding::encode(0, 0, 1, E[0], NEXT[0]);
        assert_eq!(DeltaEncoding::dependencies(&b), Ok(vec![0]));
        assert_eq!(
            WholeEncoding::dependencies(&WholeEncoding::encode(0, 0, 1, E[0], NEXT[0])),
            Ok(vec![])
        );
        assert_eq!(
            DeltaEncoding::materialize(&b, &[(9, E[0])]),
            Err("missing delta base")
        );
        let mut bad = b.clone();
        bad[10..18].copy_from_slice(&1u64.to_le_bytes());
        assert_eq!(DeltaEncoding::dependencies(&bad), Err("bad version"));
        assert_eq!(DeltaEncoding::dependencies(&b[..15]), Err("truncated"));
        // A base is itself decoded/validated, not accepted as arbitrary bytes.
        let mut base = WholeEncoding::encode(0, 0, 0, E[0], E[0]);
        base.pop();
        assert_eq!(
            WholeEncoding::materialize(&base, &[]),
            Err("bad image length")
        );
        assert_eq!(generic_roundtrip::<WholeEncoding>(1), (42, vec![], NEXT[1]));
        assert_eq!(
            generic_roundtrip::<DeltaEncoding>(1),
            (28, vec![0], NEXT[1])
        );
    }
    #[test]
    fn materialization_chain_retention_is_separate_from_retained_e() {
        let final_state = [[11, 21, 30, 40], [50, 61, 71, 80]];
        for p in [Policy::Whole, Policy::Delta] {
            let mut m = Media::new();
            for op in operations(p, 0, E, NEXT, false) {
                m.step(&op);
            }
            for op in operations(p, 1, NEXT, final_state, false) {
                m.step(&op);
            }
            assert_eq!(recover(&m.durable, Some(m.read_e())), Ok(final_state));
            let before_e = m.retained.clone();
            if matches!(p, Policy::Delta) {
                let mut malformed_base = m.durable.clone();
                malformed_base[0].as_mut().unwrap().pop();
                assert_eq!(
                    recover(&malformed_base, Some(m.read_e())),
                    Err("bad delta length")
                );
                let mut wrong_base_identity = m.durable.clone();
                wrong_base_identity[0] = wrong_base_identity[1].clone();
                assert_eq!(
                    recover(&wrong_base_identity, Some(m.read_e())),
                    Err("identity mismatch")
                );
                assert_eq!(m.retained, before_e);
            }
            // Drop all earlier application publication cells, keeping immutable E.
            for cell in &mut m.durable[..5] {
                *cell = None;
            }
            match p {
                Policy::Whole => assert_eq!(recover(&m.durable, Some(m.read_e())), Ok(final_state)),
                Policy::Delta => assert_eq!(
                    recover(&m.durable, Some(m.read_e())),
                    Err("missing delta base")
                ),
            }
            assert_eq!(m.retained, before_e);
            assert_eq!(m.read_e(), E);
        }
    }
    #[test]
    fn missing_committed_body_and_invalid_delta_are_errors() {
        let mut m = Media::new();
        for op in operations(Policy::Delta, 0, E, NEXT, false) {
            m.step(&op);
        }
        m.durable[0] = None;
        assert_eq!(recover(&m.durable, Some(E)), Err("missing committed body"));
        let mut b = encode(Policy::Delta, 0, 0, 1, E[0], NEXT[0]);
        b[19] = 9;
        assert_eq!(decode(&b, &[(0, E[0])]), Err("bad field"));
        b.pop();
        assert_eq!(decode(&b, &[(0, E[0])]), Err("bad delta length"));
    }
    #[test]
    fn encodings_have_different_payloads_and_same_value() {
        for i in 0..2 {
            let full = encode(Policy::Whole, i, 0, 1, E[i], NEXT[i]);
            let delta = encode(Policy::Delta, i, 0, 1, E[i], NEXT[i]);
            assert_eq!(full.len(), 42);
            assert_eq!(delta.len(), 28);
            assert_ne!(full, delta);
            assert_eq!(
                decode(&full, &[]).unwrap(),
                decode(&delta, &[(0, E[i])]).unwrap()
            );
        }
    }
}
