use super::*;

pub(super) struct DeltaEncoding;
impl PublicationEncoding for DeltaEncoding {
    fn encode(id: usize, base: u64, version: u64, old: Object, new: Object) -> Vec<u8> {
        encode(id, base, version, old, new)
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
fn encode(id: usize, base: u64, version: u64, old: Object, new: Object) -> Vec<u8> {
    let mut b = vec![1, id as u8];
    b.extend(version.to_le_bytes());
    b.extend(base.to_le_bytes());
    let changes: Vec<_> = (0..4).filter(|&i| old[i] != new[i]).collect();
    b.push(changes.len() as u8);
    for i in changes {
        b.push(i as u8);
        b.extend(new[i].to_le_bytes());
    }
    b
}
fn decode(b: &[u8], versions: &[(u64, Object)]) -> Result<(usize, u64, Object), &'static str> {
    if b.first() != Some(&1) {
        return Err("bad delta tag");
    }
    let id = *b.get(1).ok_or("truncated")? as usize;
    if id >= 2 {
        return Err("bad object");
    }
    let v = word(b, 2)?;
    let object = {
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
    };
    Ok((id, v, object))
}
