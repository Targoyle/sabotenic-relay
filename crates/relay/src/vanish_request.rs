use sabotenic_proto::{Event, KIND_VANISH, Pubkey};

use crate::config::{Config, PublicUrl};
use crate::policy::refuse_protected;
use crate::refused_events::EventRefusal;

const EVERY_RELAY: &str = "ALL_RELAYS";
const MAX_FUTURE_SECS: u64 = 900;

pub fn asks_to_vanish(config: &Config, event: &Event) -> bool {
    config.nips.nip62 && event.kind == KIND_VANISH
}

pub fn refuse_vanish_request(
    config: &Config,
    authenticated: &[Pubkey],
    request: &Event,
    now: u64,
) -> Option<EventRefusal> {
    if is_too_new(config, request, now) {
        return Some(EventRefusal::TooNew);
    }
    if let Some(refusal) = refuse_protected(&config.nips, authenticated, request) {
        return Some(refusal);
    }
    if !names_this_relay(request, config.server.public_url.as_ref()) {
        return Some(EventRefusal::NotForThisRelay);
    }
    if config.nips.nip40 && request.expiration().is_some_and(|at| at <= now) {
        return Some(EventRefusal::Expired);
    }
    None
}

pub fn applies_to_this_relay(config: &Config, event: &Event, now: u64) -> bool {
    asks_to_vanish(config, event)
        && !is_too_new(config, event, now)
        && names_this_relay(event, config.server.public_url.as_ref())
}

fn is_too_new(config: &Config, request: &Event, now: u64) -> bool {
    let future = match config.limits.created_at_future_secs {
        0 => MAX_FUTURE_SECS,
        secs => secs.min(MAX_FUTURE_SECS),
    };
    request.created_at > now.saturating_add(future)
}

fn names_this_relay(request: &Event, public_url: Option<&PublicUrl>) -> bool {
    request.tags.iter().any(|tag| match tag.as_slice() {
        [name, relay, ..] if name == "relay" => {
            relay == EVERY_RELAY || public_url.is_some_and(|url| url.matches(relay))
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::signing::SigningKey;

    use super::*;

    const NOW: u64 = 1_700_000_000;

    fn refuse_vanish_request(config: &Config, request: &Event, now: u64) -> Option<EventRefusal> {
        super::refuse_vanish_request(config, &[], request, now)
    }

    fn config(settings: &str) -> Config {
        let base = "[nips]\nnip62 = true\n[server]\npublic_url = \"wss://relay.example/\"\n";
        Config::from_toml(&format!("{base}{settings}")).unwrap()
    }

    fn request(created_at: u64, tags: &[&[&str]], content: &str) -> Event {
        let tags = tags
            .iter()
            .map(|tag| tag.iter().map(|&element| element.to_owned()).collect())
            .collect();
        SigningKey::from_seed(1).sign_event(created_at, KIND_VANISH, tags, content)
    }

    #[test]
    fn フラグが有効なときの_kind_62_だけを消去依頼とみなす() {
        let note = SigningKey::from_seed(1).sign_event(NOW, 1, vec![], "");
        let request = request(NOW, &[], "");
        assert!(asks_to_vanish(&config(""), &request));
        assert!(!asks_to_vanish(&config(""), &note));
        assert!(!asks_to_vanish(&Config::default(), &request));
    }

    #[test]
    fn relay_タグのどれかがこのリレーか_all_relays_を指す依頼だけを受け付ける() {
        let config = config("");
        let refusal =
            |tags: &[&[&str]]| refuse_vanish_request(&config, &request(NOW, tags, ""), NOW);
        for tags in [
            &[&["relay", "wss://relay.example/"][..]][..],
            &[&["relay", "wss://RELAY.example:443"]],
            &[&["relay", "ALL_RELAYS", "extra"]],
            &[
                &["relay"],
                &["relay", "wss://other.example"],
                &["relay", "ALL_RELAYS"],
            ],
        ] {
            assert_eq!(refusal(tags), None, "{tags:?}");
        }
        for tags in [
            &[][..],
            &[&["relay"][..]],
            &[&["relay", ""]],
            &[&["relay", "all_relays"]],
            &[&["relay", "ALL_RELAYS "]],
            &[&["relay", "wss://other.example"]],
            &[&["relay", "wss://relay.example/path"]],
            &[&["relay", "relay.example"]],
            &[&["r", "ALL_RELAYS"]],
            &[&["relay", "wss://other.example", "ALL_RELAYS"]],
        ] {
            assert_eq!(
                refusal(tags),
                Some(EventRefusal::NotForThisRelay),
                "{tags:?}"
            );
        }
    }

    #[test]
    fn 種類_長さ_過去の時刻の制限があっても受け付ける() {
        let config = config(
            "[limits]\nallowed_kinds = [1]\nmax_content_length = 3\nrefuse_data_urls = true\n\
             created_at_past_secs = 60\n",
        );
        let content = format!("data:image/png;base64,{}", "A".repeat(100));
        let request = request(NOW - 1_000_000, &[&["relay", "ALL_RELAYS"]], &content);
        assert_eq!(refuse_vanish_request(&config, &request, NOW), None);
    }

    #[test]
    fn 未来の時刻は設定にかかわらず_900_秒までに制限する() {
        for (setting, longest) in [(0, 900), (10, 10), (900, 900), (1_000_000, 900)] {
            let config = config(&format!("[limits]\ncreated_at_future_secs = {setting}\n"));
            let refusal = |created_at| {
                let request = request(created_at, &[&["relay", "ALL_RELAYS"]], "");
                refuse_vanish_request(&config, &request, NOW)
            };
            assert_eq!(refusal(NOW + longest), None, "{setting}");
            for too_new in [NOW + longest + 1, u64::MAX] {
                assert_eq!(refusal(too_new), Some(EventRefusal::TooNew), "{setting}");
            }
        }
    }

    #[test]
    fn 受け付け済みの依頼は_保護されていても_このリレーを対象にしていれば適用する() {
        let this_relay: &[&str] = &["relay", "wss://relay.example"];
        let applies = |config: &Config, created_at, tags: &[&[&str]]| {
            applies_to_this_relay(config, &request(created_at, tags, ""), NOW)
        };
        let config = config("");
        assert!(applies(&config, NOW, &[this_relay, &["-"]]));
        assert!(applies(&config, NOW + 900, &[this_relay]));
        assert!(!applies(&config, NOW + 901, &[this_relay]));
        assert!(!applies(&config, NOW, &[&["relay", "wss://other.example"]]));
        assert!(!applies(
            &Config::default(),
            NOW,
            &[&["relay", "ALL_RELAYS"]]
        ));
    }

    #[test]
    fn 保護された依頼と期限切れの依頼を拒否する() {
        let relay: &[&str] = &["relay", "ALL_RELAYS"];
        let refusal = |settings: &str, tag: &[&str]| {
            refuse_vanish_request(&config(settings), &request(NOW, &[relay, tag], ""), NOW)
        };
        assert_eq!(refusal("", &["-"]), Some(EventRefusal::Protected));
        let expired: &[&str] = &["expiration", "1"];
        assert_eq!(refusal("", expired), Some(EventRefusal::Expired));
        let mut config = config("");
        config.nips.nip40 = false;
        let request = request(NOW, &[relay, expired], "");
        assert_eq!(refuse_vanish_request(&config, &request, NOW), None);
    }

    #[test]
    fn 保護された依頼は_nip_42_が有効なら認証済みの本人からだけ受け付ける() {
        let mut config = config("");
        config.nips.nip42 = true;
        let request = request(NOW, &[&["relay", "ALL_RELAYS"], &["-"]], "");
        let other = SigningKey::from_seed(2).pubkey();
        for (authenticated, expected) in [
            (&[][..], Some(EventRefusal::AuthorNotAuthenticated)),
            (&[other], Some(EventRefusal::NotTheAuthor)),
            (&[other, request.pubkey], None),
        ] {
            let refusal = super::refuse_vanish_request(&config, authenticated, &request, NOW);
            assert_eq!(refusal, expected);
        }
    }
}
