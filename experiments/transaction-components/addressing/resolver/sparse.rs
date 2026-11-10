use super::*;

#[derive(Default)]
pub(super) struct Sparse(pub(super) BTreeMap<ObjectId, Record>);
impl Resolver for Sparse {
    fn put(&mut self, r: Record) {
        self.0.insert(r.object, r);
    }
    fn get(&self, id: ObjectId) -> Option<&Record> {
        self.0.get(&id)
    }
    fn remove(&mut self, id: ObjectId) {
        self.0.remove(&id);
    }
}
