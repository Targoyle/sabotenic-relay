use sabotenic_proto::{Event, Id};

const COMMITTED_TARGET: usize = 2;

pub fn refuse_too_little_work(min_difficulty: u32, event: &Event) -> Option<String> {
    if min_difficulty == 0 {
        return None;
    }
    let difficulty = leading_zero_bits(&event.id);
    if difficulty < min_difficulty {
        return Some(format!(
            "pow: difficulty {difficulty} is less than {min_difficulty}"
        ));
    }
    let target = committed_target(event)?;
    (target < min_difficulty)
        .then(|| format!("pow: committed target difficulty {target} is less than {min_difficulty}"))
}

fn leading_zero_bits(id: &Id) -> u32 {
    let zero_bytes = id.iter().take_while(|byte| **byte == 0);
    let first_other_byte = id.iter().find(|byte| **byte != 0);
    zero_bytes
        .chain(first_other_byte)
        .map(|byte| byte.leading_zeros())
        .sum()
}

fn committed_target(event: &Event) -> Option<u32> {
    event
        .tags
        .iter()
        .find(|tag| tag.first().is_some_and(|name| name == "nonce"))?
        .get(COMMITTED_TARGET)?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::hex;
    use sabotenic_proto::signing::SigningKey;

    use super::*;

    fn id(text: &str) -> Id {
        hex::decode(text.as_bytes()).unwrap()
    }

    fn mined(id: Id, nonce_tag: &[&str]) -> Event {
        let tags = vec![nonce_tag.iter().map(|text| (*text).to_owned()).collect()];
        let mut event = SigningKey::from_seed(1).sign_event(1, 1, tags, "");
        event.id = id;
        event
    }

    #[test]
    fn 仕様の例と同じ数え方で_先頭の_0_のビットを数える() {
        let bits = |text: &str| leading_zero_bits(&id(text));
        assert_eq!(
            bits("000000000e9d97a1ab09fc381030b346cdd7a142ad57e6df0b46dc9bef6c7e2d"),
            36
        );
        assert_eq!(bits(&format!("002f{}", "f".repeat(60))), 10);
        assert_eq!(bits(&"f".repeat(64)), 0);
        assert_eq!(bits(&format!("01{}", "0".repeat(62))), 7);
        assert_eq!(bits(&format!("{}1", "0".repeat(63))), 255);
        assert_eq!(bits(&"0".repeat(64)), 256);
    }

    #[test]
    fn 仕様の例のイベントは_自分で決めた目標の難しさまで通る() {
        let id = id("000006d8c378af1779d2feebc7603a125d99eca0ccf1085959b307f64e5dd358");
        let event = mined(id, &["nonce", "776797", "20"]);
        assert_eq!(leading_zero_bits(&id), 21);
        assert_eq!(refuse_too_little_work(0, &event), None);
        assert_eq!(refuse_too_little_work(20, &event), None);
        assert_eq!(
            refuse_too_little_work(21, &event).unwrap(),
            "pow: committed target difficulty 20 is less than 21"
        );
        assert_eq!(
            refuse_too_little_work(22, &event).unwrap(),
            "pow: difficulty 21 is less than 22"
        );
    }

    #[test]
    fn 目標の難しさが無いか読めなければ_id_だけで決める() {
        let id = id(&format!("00{}", "f".repeat(62)));
        for nonce_tag in [
            vec!["nonce", "1"],
            vec!["nonce"],
            vec!["nonce", "1", ""],
            vec!["nonce", "1", "-1"],
            vec!["nonce", "1", "99999999999999999999"],
            vec!["t", "1", "2"],
            vec![],
        ] {
            let event = mined(id, &nonce_tag);
            assert_eq!(refuse_too_little_work(8, &event), None, "{nonce_tag:?}");
            assert!(refuse_too_little_work(9, &event).is_some(), "{nonce_tag:?}");
        }
    }
}
