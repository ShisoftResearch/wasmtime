// impl_trait_in_assoc_type + a "commit session" associated type.
// Five associated types (PreparedCommit, CommitAdmission, Targets, PublicationPlan, + state) and
// 14 static hooks become one associated type with methods; the mode's private types stay private.
#![feature(impl_trait_in_assoc_type)]
#![allow(dead_code)]
use core::fmt::Debug;
struct State { log: Vec<u32> }
/// The commit staging of one addressing mode, in pipeline order.
trait CommitSession: Sized + Send + Debug {
    fn validate(&self, state: &State) -> Result<(), String>;
    /// Consumes the session at the commit point: later stages cannot run before it.
    fn publish(self, state: &mut State, publications: &[u32]) -> Result<Self::Settled, String>;
    type Settled: Send;
}
trait Addressing: 'static {
    type Commit: CommitSession;
    fn prepare_commit(state: &State) -> Result<Self::Commit, String>;
}
// Object table: no staging. One zero-sized session; every stage is the identity.
#[derive(Debug)] struct NoStaging;
impl CommitSession for NoStaging {
    type Settled = ();
    #[inline] fn validate(&self, _: &State) -> Result<(), String> { Ok(()) }
    #[inline] fn publish(self, s: &mut State, p: &[u32]) -> Result<(), String> { s.log.extend_from_slice(p); Ok(()) }
}
struct Table;
impl Addressing for Table { type Commit = NoStaging; fn prepare_commit(_: &State) -> Result<NoStaging, String> { Ok(NoStaging) } }
// Offsets: the session type is opaque (TAIT in an associated type); callers see only the bound.
mod offset {
    use super::*;
    #[derive(Debug)] struct PreparedDirect { rewrites: bool, targets: Vec<(u32, u64)> }
    impl CommitSession for PreparedDirect {
        type Settled = Vec<(u32, u64)>;
        fn validate(&self, s: &State) -> Result<(), String> { if s.log.len() > 1 << 20 { Err("full".into()) } else { Ok(()) } }
        fn publish(mut self, s: &mut State, p: &[u32]) -> Result<Self::Settled, String> {
            for x in p { self.targets.push((*x, s.log.len() as u64)); s.log.push(*x); }
            Ok(self.targets)
        }
    }
    pub struct Offset;
    impl Addressing for Offset {
        type Commit = impl CommitSession;      // PreparedDirect is not nameable outside this module
        fn prepare_commit(_: &State) -> Result<Self::Commit, String> { Ok(PreparedDirect { rewrites: true, targets: vec![] }) }
    }
}
// Shared commit pipeline, generic and statically dispatched.
fn commit<A: Addressing>(state: &mut State, publications: &[u32]) -> Result<(), String> {
    let session = A::prepare_commit(state)?;
    session.validate(state)?;
    let _settled = session.publish(state, publications)?;
    Ok(())
}
fn main() {
    let mut s = State { log: vec![] };
    commit::<Table>(&mut s, &[1, 2]).unwrap();
    commit::<offset::Offset>(&mut s, &[3]).unwrap();
    assert_eq!(core::mem::size_of::<<Table as Addressing>::Commit>(), 0);
    println!("{:?}", s.log);
}
