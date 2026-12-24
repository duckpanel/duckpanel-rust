// One PT_NOTE segment per call. A malformed note leaves subsequent segments usable.
pub(crate) fn build_id(mut notes: &[u8]) -> Option<&[u8]> {
    while notes.len() >= 12 {
        let word = |i| u32::from_ne_bytes(notes[i..i + 4].try_into().unwrap()) as usize;
        let name = word(0);
        let len = word(4);
        let kind = word(8);
        notes = &notes[12..];
        let Some(owner) = notes.get(..name) else {
            break;
        };
        let Some(data) = notes.get(name.next_multiple_of(4)..) else {
            break;
        };
        let Some(desc) = data.get(..len) else { break };
        if kind == 3 && owner == b"GNU\0" {
            return Some(desc);
        }
        let Some(rest) = data.get(len.next_multiple_of(4)..) else {
            break;
        };
        notes = rest;
    }
    None
}
