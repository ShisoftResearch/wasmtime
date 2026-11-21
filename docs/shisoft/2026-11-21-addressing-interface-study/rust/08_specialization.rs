// min_specialization: no-op hooks given once for every mode; a mode overrides only what it stages.
#![feature(min_specialization)]
#![allow(dead_code)]
trait Addressing: 'static { const NAME: &'static str; }
trait CommitHooks: Addressing {
    fn after_commit_lp(log: &mut Vec<&'static str>);
    fn finish_outcome(log: &mut Vec<&'static str>);
}
impl<A: Addressing> CommitHooks for A {
    default fn after_commit_lp(_: &mut Vec<&'static str>) {}
    default fn finish_outcome(_: &mut Vec<&'static str>) {}
}
struct Table; impl Addressing for Table { const NAME: &'static str = "table"; }
struct Offset; impl Addressing for Offset { const NAME: &'static str = "offset"; }
impl CommitHooks for Offset {
    fn after_commit_lp(log: &mut Vec<&'static str>) { log.push("chain committed") }
    // finish_outcome inherits the default
}
fn commit<A: CommitHooks>() -> Vec<&'static str> { let mut l = vec![A::NAME]; A::after_commit_lp(&mut l); A::finish_outcome(&mut l); l }
fn main() { println!("{:?} {:?}", commit::<Table>(), commit::<Offset>()); }
