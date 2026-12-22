use super::Event;
use crate::json::{Controls, write_hex, write_string, write_uint};

impl Event {
    pub fn write_id_preimage(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"[0,");
        write_hex(&self.pubkey, out);
        out.push(b',');
        write_uint(self.created_at, out);
        out.push(b',');
        write_uint(self.kind.into(), out);
        out.push(b',');
        write_tags(&self.tags, Controls::Verbatim, out);
        out.push(b',');
        write_string(&self.content, Controls::Verbatim, out);
        out.push(b']');
    }

    pub fn write_json(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"{\"id\":");
        write_hex(&self.id, out);
        out.extend_from_slice(b",\"pubkey\":");
        write_hex(&self.pubkey, out);
        out.extend_from_slice(b",\"created_at\":");
        write_uint(self.created_at, out);
        out.extend_from_slice(b",\"kind\":");
        write_uint(self.kind.into(), out);
        out.extend_from_slice(b",\"tags\":");
        write_tags(&self.tags, Controls::Escaped, out);
        out.extend_from_slice(b",\"content\":");
        write_string(&self.content, Controls::Escaped, out);
        out.extend_from_slice(b",\"sig\":");
        write_hex(&self.sig, out);
        out.push(b'}');
    }
}

fn write_tags(tags: &[Vec<String>], controls: Controls, out: &mut Vec<u8>) {
    out.push(b'[');
    for (i, tag) in tags.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.push(b'[');
        for (i, element) in tag.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            write_string(element, controls, out);
        }
        out.push(b']');
    }
    out.push(b']');
}
