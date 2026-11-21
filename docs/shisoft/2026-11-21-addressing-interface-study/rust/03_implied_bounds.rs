// Stable: bounds written on an associated type (or as supertrait / associated-type-bound sugar) are
// implied wherever the trait is in scope. So the one sub-trait bound that generic state code needs
// (`K::Addressing: MutatorAddressing`) can live once, on the bundle.
#![allow(dead_code)]
trait Addressing { type Components: Components<Addressing = Self>; }
trait MutatorHooks: Addressing { fn invalidate(state: &State<Self::Components>); }
trait Components: Sized + 'static {
    // Bound stated once here; every `K: Components` user gets it for free.
    type Addressing: Addressing<Components = Self> + MutatorHooks;
}
struct State<K: Components>(core::marker::PhantomData<K>, core::cell::Cell<u32>);
impl<K: Components> State<K> {
    // No `where K::Addressing: MutatorHooks` needed.
    fn invalidate_mutator(&self) { K::Addressing::invalidate(self) }
}
struct Table; struct Build;
impl Addressing for Table { type Components = Build; }
impl MutatorHooks for Table { fn invalidate(s: &State<Build>) { s.1.set(s.1.get() + 1) } }
impl Components for Build { type Addressing = Table; }
// Associated type bounds in supertrait position (stable since 1.79) are implied as well.
trait FullComponents: Components<Addressing: MutatorHooks> {}
fn main() { let s = State::<Build>(Default::default(), Default::default()); s.invalidate_mutator(); println!("{}", s.1.get()); }
