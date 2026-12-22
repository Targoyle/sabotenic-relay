use std::ops::Range;

use sha2::{Digest, Sha256};

use super::{Event, Id};
use crate::json::{Controls, FormDependence, write_hex, write_string, write_uint};

impl Event {
    pub fn write_id_preimage(&self, out: &mut Vec<u8>) {
        let _ = self.write_preimage(Controls::Verbatim, out);
    }

    pub fn write_json(&self, out: &mut Vec<u8>) {
        self.write_json_parts(out);
    }

    pub(super) fn write_preimage(&self, controls: Controls, out: &mut Vec<u8>) -> FormDependence {
        self.write_preimage_head(out);
        let tags_dependence = write_tags(&self.tags, controls, out);
        out.push(b',');
        let content_dependence = write_string(&self.content, controls, out);
        out.push(b']');
        tags_dependence.or(content_dependence)
    }

    pub(super) fn write_json_and_hash_escaped_form(
        &self,
        out: &mut Vec<u8>,
    ) -> (Id, FormDependence) {
        let parts = self.write_json_parts(out);
        let json_end = out.len();
        self.write_preimage_head(out);
        let id = Sha256::new()
            .chain_update(&out[json_end..])
            .chain_update(&out[parts.tags])
            .chain_update(b",")
            .chain_update(&out[parts.content])
            .chain_update(b"]")
            .finalize()
            .into();
        out.truncate(json_end);
        (id, parts.dependence)
    }

    fn write_preimage_head(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"[0,");
        write_hex(&self.pubkey, out);
        out.push(b',');
        write_uint(self.created_at, out);
        out.push(b',');
        write_uint(self.kind.into(), out);
        out.push(b',');
    }

    fn write_json_parts(&self, out: &mut Vec<u8>) -> JsonParts {
        out.extend_from_slice(b"{\"id\":");
        write_hex(&self.id, out);
        out.extend_from_slice(b",\"pubkey\":");
        write_hex(&self.pubkey, out);
        out.extend_from_slice(b",\"created_at\":");
        write_uint(self.created_at, out);
        out.extend_from_slice(b",\"kind\":");
        write_uint(self.kind.into(), out);
        out.extend_from_slice(b",\"tags\":");
        let tags_start = out.len();
        let tags_dependence = write_tags(&self.tags, Controls::Escaped, out);
        let tags = tags_start..out.len();
        out.extend_from_slice(b",\"content\":");
        let content_start = out.len();
        let content_dependence = write_string(&self.content, Controls::Escaped, out);
        let content = content_start..out.len();
        out.extend_from_slice(b",\"sig\":");
        write_hex(&self.sig, out);
        out.push(b'}');
        JsonParts {
            tags,
            content,
            dependence: tags_dependence.or(content_dependence),
        }
    }
}

struct JsonParts {
    tags: Range<usize>,
    content: Range<usize>,
    dependence: FormDependence,
}

fn write_tags(tags: &[Vec<String>], controls: Controls, out: &mut Vec<u8>) -> FormDependence {
    let mut dependence = FormDependence::SameInBothForms;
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
            dependence = dependence.or(write_string(element, controls, out));
        }
        out.push(b']');
    }
    out.push(b']');
    dependence
}
