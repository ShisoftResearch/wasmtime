// const_trait_impl: derived facts and compatibility rules as const trait methods instead of a
// growing list of associated consts; callable in const context through a generic bound.
#![feature(const_trait_impl)]
#![allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)] enum Reclamation { NonMoving, Moving }
#[derive(Clone, Copy, PartialEq, Eq, Debug)] enum SurvivorProof { Witness, Copy }
const trait GcRecordFormat {
    fn witnesses_survivors() -> bool;
    fn copies_survivors() -> bool;
    // A derived fact with a default body: today a free `const fn survivor_proof<A: Addressing>`.
    fn survivor_proof(r: Reclamation) -> SurvivorProof {
        if Self::witnesses_survivors() && (!Self::copies_survivors() || matches!(r, Reclamation::NonMoving)) {
            SurvivorProof::Witness
        } else { SurvivorProof::Copy }
    }
}
struct OffsetFormat;
const impl GcRecordFormat for OffsetFormat {
    fn witnesses_survivors() -> bool { true }
    fn copies_survivors() -> bool { false }
}
// A compatibility rule evaluated at compile time for any format.
const fn rule5<F: [const] GcRecordFormat>() -> bool { matches!(F::survivor_proof(Reclamation::NonMoving), SurvivorProof::Witness) }
const _: () = assert!(rule5::<OffsetFormat>());
fn main() { println!("{:?}", OffsetFormat::survivor_proof(Reclamation::Moving)); }
