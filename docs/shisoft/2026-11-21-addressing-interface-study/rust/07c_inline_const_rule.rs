// STABLE alternative for compatibility rules in generic code: an inline const assertion,
// evaluated once per instantiation (a post-monomorphization error, but a compile error).
#![allow(dead_code)]
trait Addressing { const GC_WITNESSES_SURVIVORS: bool; const GC_COPIES_SURVIVORS: bool; }
struct Offset; impl Addressing for Offset { const GC_WITNESSES_SURVIVORS: bool = true; const GC_COPIES_SURVIVORS: bool = false; }
struct Broken; impl Addressing for Broken { const GC_WITNESSES_SURVIVORS: bool = false; const GC_COPIES_SURVIVORS: bool = false; }
fn certify<A: Addressing>() -> u32 {
    const { assert!(A::GC_WITNESSES_SURVIVORS || A::GC_COPIES_SURVIVORS, "a mode needs one survivor proof") };
    1
}
fn main() { println!("{}", certify::<Offset>()); #[cfg(reject)] certify::<Broken>(); }
