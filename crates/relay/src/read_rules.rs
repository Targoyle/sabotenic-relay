use sabotenic_store::{ReadRules, Readers};

use crate::config::Nips;

const KIND_DIRECT_MESSAGE: u16 = 4;
const KIND_APP_DATA: u16 = 78;
const KIND_GIFT_WRAP: u16 = 1059;
const KIND_DRAFT_CHECKPOINT: u16 = 1234;
const KIND_EPHEMERAL_GIFT_WRAP: u16 = 21059;
const KIND_ADDRESSABLE_APP_DATA: u16 = 30078;
const KIND_DRAFT_WRAP: u16 = 31234;

const DIRECT_MESSAGES: [u16; 1] = [KIND_DIRECT_MESSAGE];
const DRAFTS: [u16; 2] = [KIND_DRAFT_WRAP, KIND_DRAFT_CHECKPOINT];
const GIFT_WRAPS: [u16; 2] = [KIND_GIFT_WRAP, KIND_EPHEMERAL_GIFT_WRAP];
pub const APP_DATA: [u16; 2] = [KIND_APP_DATA, KIND_ADDRESSABLE_APP_DATA];

pub fn read_rules(nips: &Nips) -> ReadRules {
    let by_nip = [
        (nips.nip04, &DIRECT_MESSAGES[..], Readers::AuthorAndTagged),
        (nips.nip37, &DRAFTS[..], Readers::Author),
        (nips.nip59, &GIFT_WRAPS[..], Readers::AuthorAndTagged),
        (nips.nip78, &APP_DATA[..], Readers::Author),
    ];
    let enabled = by_nip.into_iter().filter(|(is_enabled, ..)| *is_enabled);
    ReadRules::new(
        enabled.flat_map(|(_, kinds, readers)| kinds.iter().map(move |kind| (*kind, readers))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 有効な_nip_の_kind_だけを制限する() {
        use Readers::{Author, AuthorAndTagged};
        type Enable = fn(&mut Nips);
        let cases: [(Enable, &[u16], Readers); 4] = [
            (|nips| nips.nip04 = true, &[4], AuthorAndTagged),
            (|nips| nips.nip37 = true, &[1234, 31234], Author),
            (|nips| nips.nip59 = true, &[1059, 21059], AuthorAndTagged),
            (|nips| nips.nip78 = true, &[78, 30078], Author),
        ];
        assert!(read_rules(&Nips::default()).is_empty());
        for (enable, kinds, readers) in cases {
            let mut nips = Nips::default();
            enable(&mut nips);
            let rules = read_rules(&nips);
            for kind in 0..=u16::MAX {
                let expected = kinds.contains(&kind).then_some(readers);
                assert_eq!(rules.readers_of(kind), expected, "{kind}");
            }
        }
    }
}
