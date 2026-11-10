use super::*;

#[derive(Default)]
pub(super) struct Dense(pub(super) Vec<Option<Record>>);
impl Resolver for Dense {
    fn put(&mut self, r: Record) {
        let i = usize::try_from(r.object.object_index).unwrap();
        if self.0.len() <= i {
            self.0.resize(i.checked_add(1).unwrap(), None);
        }
        self.0[i] = Some(r);
    }
    fn get(&self, id: ObjectId) -> Option<&Record> {
        self.0.get(usize::try_from(id.object_index).ok()?)?.as_ref()
    }
    fn remove(&mut self, id: ObjectId) {
        if let Some(s) = self.0.get_mut(id.object_index as usize) {
            *s = None;
        }
    }
}
