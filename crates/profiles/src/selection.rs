use std::collections::{BTreeMap, BTreeSet};

use sabotenic_proto::{Event, EventError, EventLimits, Id, Pubkey, VerifyError};

const KIND_PROFILE: u16 = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub pubkey: Pubkey,
    pub id: Id,
    pub created_at: u64,
    pub json: String,
}

impl Profile {
    fn is_replaced_by(&self, event: &Event) -> bool {
        event.created_at > self.created_at
            || event.created_at == self.created_at && event.id < self.id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unusable {
    #[error(transparent)]
    Malformed(#[from] EventError),
    #[error("event is not a profile")]
    NotAProfile,
    #[error("event has an author who was not asked for")]
    UnrequestedAuthor,
    #[error(transparent)]
    Forged(#[from] VerifyError),
}

#[derive(Debug)]
pub struct Selection {
    authors: BTreeSet<Pubkey>,
    limits: EventLimits,
    newest: BTreeMap<Pubkey, Profile>,
}

impl Selection {
    pub fn new(authors: &[Pubkey], max_event_bytes: usize) -> Self {
        Self {
            authors: authors.iter().copied().collect(),
            limits: EventLimits {
                max_bytes: max_event_bytes,
                ..EventLimits::default()
            },
            newest: BTreeMap::new(),
        }
    }

    pub fn offer(&mut self, json: &str) -> Result<(), Unusable> {
        let event = Event::from_json_str(json, &self.limits)?;
        if event.kind != KIND_PROFILE {
            return Err(Unusable::NotAProfile);
        }
        if !self.authors.contains(&event.pubkey) {
            return Err(Unusable::UnrequestedAuthor);
        }
        let current = self.newest.get(&event.pubkey);
        if current.is_some_and(|current| !current.is_replaced_by(&event)) {
            return Ok(());
        }
        let mut json = Vec::new();
        event.verify_and_write_json(&mut json)?;
        let json = String::from_utf8(json).map_err(|_| EventError::InvalidUtf8)?;
        let profile = Profile {
            pubkey: event.pubkey,
            id: event.id,
            created_at: event.created_at,
            json,
        };
        self.newest.insert(event.pubkey, profile);
        Ok(())
    }

    pub fn into_profiles(self) -> Vec<Profile> {
        self.newest.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use sabotenic_proto::hex;
    use sabotenic_proto::signing::SigningKey;
    use serde_json::{Value, json};

    use super::*;

    const MAX_BYTES: usize = 10_000;

    fn json_of(event: &Event) -> String {
        let mut json = Vec::new();
        event.write_json(&mut json);
        String::from_utf8(json).unwrap()
    }

    fn profile(key: &SigningKey, created_at: u64, content: &str) -> Event {
        key.sign_event(created_at, 0, vec![], content)
    }

    fn selection(keys: &[&SigningKey]) -> Selection {
        let authors: Vec<Pubkey> = keys.iter().map(|key| key.pubkey()).collect();
        Selection::new(&authors, MAX_BYTES)
    }

    #[test]
    fn 公開鍵ごとに最も新しい_1_件を_届いた順によらず選ぶ() {
        let (alice, bob) = (SigningKey::from_seed(1), SigningKey::from_seed(2));
        let events = [
            profile(&alice, 10, "古い"),
            profile(&alice, 30, "新しい"),
            profile(&alice, 20, "中間"),
            profile(&bob, 5, "別の人"),
        ];
        for order in [[0, 1, 2, 3], [3, 2, 1, 0], [1, 0, 3, 2]] {
            let mut selection = selection(&[&alice, &bob]);
            for index in order {
                selection.offer(&json_of(&events[index])).unwrap();
            }
            let mut chosen: Vec<_> = selection.into_profiles().iter().map(|p| p.id).collect();
            let mut expected = vec![events[1].id, events[3].id];
            chosen.sort_unstable();
            expected.sort_unstable();
            assert_eq!(chosen, expected);
        }
    }

    #[test]
    fn 作成時刻が同じなら_id_の小さい方を選ぶ() {
        let key = SigningKey::from_seed(1);
        let events = ["a", "b", "c"].map(|content| profile(&key, 10, content));
        let smallest = events.iter().map(|event| event.id).min().unwrap();
        for first in 0..3 {
            let mut selection = selection(&[&key]);
            for index in 0..3 {
                let event = &events[(first + index) % 3];
                selection.offer(&json_of(event)).unwrap();
            }
            assert_eq!(selection.into_profiles()[0].id, smallest);
        }
    }

    #[test]
    fn 別人のイベントと別の_kind_と偽造されたイベントは使わない() {
        let (alice, mallory) = (SigningKey::from_seed(1), SigningKey::from_seed(2));
        let genuine = profile(&alice, 10, "{}");
        let note = alice.sign_event(10, 1, vec![], "{}");
        let changed = Event {
            content: "{\"name\":\"x\"}".to_owned(),
            ..genuine.clone()
        };
        let mut wrong_signature = genuine.clone();
        wrong_signature.sig[0] ^= 1;
        let signed_by_another = Event {
            sig: mallory.sign_id(&genuine.id),
            ..genuine.clone()
        };
        let mut selection = selection(&[&alice]);
        for (event, reason) in [
            (profile(&mallory, 10, "{}"), Unusable::UnrequestedAuthor),
            (note, Unusable::NotAProfile),
            (changed, Unusable::Forged(VerifyError::IdMismatch)),
            (
                wrong_signature,
                Unusable::Forged(VerifyError::InvalidSignature),
            ),
            (
                signed_by_another,
                Unusable::Forged(VerifyError::InvalidSignature),
            ),
        ] {
            assert_eq!(selection.offer(&json_of(&event)), Err(reason));
        }
        assert!(selection.offer("{}").is_err());
        assert!(selection.offer("\"x\"").is_err());
        let large = profile(&alice, 10, &"a".repeat(MAX_BYTES));
        assert_eq!(
            selection.offer(&json_of(&large)),
            Err(Unusable::Malformed(EventError::TooLarge { max: MAX_BYTES }))
        );
        assert_eq!(selection.into_profiles(), []);
    }

    #[test]
    fn 新しく見せかけた偽造では_正しいイベントを置き換えられない() {
        let key = SigningKey::from_seed(1);
        let genuine = profile(&key, 10, "{}");
        let forged = Event {
            created_at: 20,
            ..genuine.clone()
        };
        let mut selection = selection(&[&key]);
        selection.offer(&json_of(&genuine)).unwrap();
        assert!(selection.offer(&json_of(&forged)).is_err());
        assert_eq!(selection.into_profiles()[0].id, genuine.id);
    }

    #[test]
    fn ほかの実装の書き方の_json_でも_id_を変えずに書き直す() {
        let key = SigningKey::from_seed(1);
        let event = profile(&key, 10, "改行\n/ と制御文字 \u{1} \u{7f} 😀");
        let fields = json!({
            "sig": hex::encode(&event.sig),
            "extra": {"seen": ["x"]},
            "kind": 0,
            "content": event.content,
            "tags": event.tags,
            "created_at": 10,
            "pubkey": hex::encode(&event.pubkey),
            "id": hex::encode(&event.id),
        });
        let received = serde_json::to_string_pretty(&fields)
            .unwrap()
            .replace('/', "\\/")
            .replace('改', "\\u6539")
            .replace('😀', "\\ud83d\\ude00");
        let mut selection = selection(&[&key]);
        selection.offer(&received).unwrap();
        let sent = &selection.into_profiles()[0].json;
        assert_eq!(*sent, json_of(&event));
        let limits = EventLimits::default();
        let read_again = Event::from_json(sent.as_bytes(), &limits).unwrap();
        assert_eq!(read_again, event);
        read_again.verify(&mut Vec::new()).unwrap();
        assert!(serde_json::from_str::<Value>(sent).is_ok());
    }

    proptest! {
        #[test]
        fn どのような内容と時刻でも_規則どおりの_1_件が残る(
            versions in prop::collection::vec((0..5u64, any::<String>()), 1..8),
        ) {
            let key = SigningKey::from_seed(1);
            let events: Vec<Event> = versions
                .iter()
                .map(|(created_at, content)| profile(&key, *created_at, content))
                .collect();
            let mut selection = Selection::new(&[key.pubkey()], 1_000_000);
            for event in &events {
                selection.offer(&json_of(event)).unwrap();
            }
            let expected = events
                .iter()
                .min_by_key(|event| (std::cmp::Reverse(event.created_at), event.id))
                .unwrap();
            let chosen = selection.into_profiles();
            prop_assert_eq!(chosen.len(), 1);
            prop_assert_eq!(chosen[0].id, expected.id);
            prop_assert_eq!(&chosen[0].json, &json_of(expected));
        }
    }
}
