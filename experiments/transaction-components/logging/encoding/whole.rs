use super::*;

pub(super) struct WholeEncoding;
impl PublicationEncoding for WholeEncoding {
    fn encode(id: usize, base: u64, version: u64, old: Object, new: Object) -> Vec<u8> {
        encode(id, base, version, old, new)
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
fn encode(id: usize, _base: u64, version: u64, _old: Object, new: Object) -> Vec<u8> {
    let mut b = vec![0, id as u8];
    b.extend(version.to_le_bytes());
    for v in new {
        b.extend(v.to_le_bytes());
    }
    b
}
fn decode(b: &[u8], _versions: &[(u64, Object)]) -> Result<(usize, u64, Object), &'static str> {
    if b.first() != Some(&0) {
        return Err("bad whole tag");
    }
    let id = *b.get(1).ok_or("truncated")? as usize;
    if id >= 2 {
        return Err("bad object");
    }
    let v = word(b, 2)?;
    let object = {
        if b.len() != 42 {
            return Err("bad image length");
        }
        [word(b, 10)?, word(b, 18)?, word(b, 26)?, word(b, 34)?]
    };
    Ok((id, v, object))
}
