use sabotenic_proto::{EventView, KIND_GIFT_WRAP, Pubkey, hex};

pub(crate) const RECIPIENT_TAG: u8 = b'p';

pub(crate) fn gift_wrap_recipients<E: EventView>(ev: &E) -> impl Iterator<Item = Pubkey> {
    let tags = (ev.kind() == KIND_GIFT_WRAP).then(|| ev.indexed_tags());
    tags.into_iter()
        .flatten()
        .filter(|(name, _)| *name == RECIPIENT_TAG)
        .filter_map(|(_, value)| hex::decode(value))
}

pub(crate) fn is_gift_wrap_for<E: EventView>(ev: &E, pubkey: &Pubkey) -> bool {
    if ev.kind() != KIND_GIFT_WRAP {
        return false;
    }
    let recipient = hex::encode(pubkey);
    ev.indexed_tags()
        .any(|(name, value)| name == RECIPIENT_TAG && value == recipient.as_bytes())
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::Event;

    use super::*;

    fn event(kind: u16, tags: &[(&str, String)]) -> Event {
        Event {
            id: [0; 32],
            pubkey: [9; 32],
            created_at: 1,
            kind,
            tags: tags
                .iter()
                .map(|(name, value)| vec![name.to_string(), value.clone()])
                .collect(),
            content: String::new(),
            sig: [0; 64],
        }
    }

    #[test]
    fn 宛先は_gift_wrap_の_p_タグにある小文字16進数の公開鍵だけになる() {
        let hex_of = |n: u8| hex::encode(&[n; 32]);
        let tags = [
            ("p", hex_of(0xa1)),
            ("e", hex_of(2)),
            ("P", hex_of(3)),
            ("p", hex_of(0xa4).to_uppercase()),
            ("p", "a5".to_string()),
            ("p", hex_of(6)),
        ];
        let wrap = event(KIND_GIFT_WRAP, &tags);
        let found: Vec<Pubkey> = gift_wrap_recipients(&wrap).collect();
        assert_eq!(found, [[0xa1; 32], [6; 32]]);
        for n in [0xa1, 2, 3, 0xa4, 0xa5, 6, 9] {
            let pubkey = [n; 32];
            assert_eq!(is_gift_wrap_for(&wrap, &pubkey), found.contains(&pubkey));
        }

        for kind in [1, 4, 13, 1058, 1060, 21059] {
            let other = event(kind, &tags);
            assert_eq!(gift_wrap_recipients(&other).count(), 0, "kind {kind}");
            assert!(!is_gift_wrap_for(&other, &[0xa1; 32]), "kind {kind}");
        }
    }
}
