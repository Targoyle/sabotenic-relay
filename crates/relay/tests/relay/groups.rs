use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

use sabotenic_proto::signing::SigningKey;
use sabotenic_proto::{Event, hex};
use sabotenic_relay::config::{Config, Creators, PublicUrl};
use serde_json::{Value, json};

use crate::auth::start;
use crate::commands::{run, run_with_input, succeeded};
use crate::common::*;
use crate::membership::stop_in_time;
use crate::relay_key::use_key;
use crate::restricted_reads::challenged_client;
use crate::sync::{expect_refusal, open_empty, set_of, synchronize};

const OPERATOR: u64 = 1;
const MEMBER: u64 = 2;
const OTHER_MEMBER: u64 = 3;
const OUTSIDER: u64 = 4;
const TECH: &str = "tech";
const STATES: [u16; 4] = [39000, 39001, 39002, 39003];
const NOT_AUTHENTICATED: &str =
    "auth-required: this group does not exist, or only authenticated authors can write to it";
const NOT_FOUND: &str = "invalid: the group does not exist on this relay";

pub fn support_groups(config: &mut Config) {
    config.nips.nip29 = true;
    config.nips.nip42 = true;
    config.server.public_url =
        Some(PublicUrl::try_from("wss://relay.example/".to_owned()).unwrap());
    config.management.admins = vec![SigningKey::from_seed(OPERATOR).pubkey()];
    use_key(config);
}

fn pubkey(seed: u64) -> String {
    hex::encode(&SigningKey::from_seed(seed).pubkey())
}

fn event_at(created_at: u64, seed: u64, kind: u16, group: &str, tags: &[&[&str]]) -> Event {
    static SENT: AtomicU64 = AtomicU64::new(0);
    let content = format!("n{}", SENT.fetch_add(1, Ordering::Relaxed));
    let tags = std::iter::once(&["h", group][..])
        .chain(tags.iter().copied())
        .map(|tag| tag.iter().map(|value| (*value).to_owned()).collect())
        .collect();
    SigningKey::from_seed(seed).sign_event(created_at, kind, tags, content)
}

fn event(seed: u64, kind: u16, group: &str, tags: &[&[&str]]) -> Event {
    event_at(now(), seed, kind, group, tags)
}

struct Person {
    seed: u64,
    client: Client,
}

impl Person {
    fn join(relay: &TestRelay, seed: u64) -> Self {
        let client = challenged_client(relay, &[seed]);
        Self { seed, client }
    }

    fn send(&mut self, kind: u16, group: &str, tags: &[&[&str]]) -> Event {
        let event = event(self.seed, kind, group, tags);
        self.client.publish_accepted(&event);
        event
    }

    fn refusal_of(&mut self, kind: u16, group: &str, tags: &[&[&str]]) -> String {
        let (accepted, reason) = self.client.publish(&event(self.seed, kind, group, tags));
        assert!(!accepted, "受理された");
        reason
    }

    fn sees(&mut self, filter: Value) -> Vec<Value> {
        let events = self.client.query("seen", filter);
        self.client.send(json!(["CLOSE", "seen"]));
        events
    }

    fn sees_ids(&mut self, filter: Value) -> BTreeSet<String> {
        let events = self.sees(filter);
        let ids = events.iter().map(|event| event["id"].as_str().unwrap());
        ids.map(str::to_owned).collect()
    }

    fn members(&mut self, group: &str) -> BTreeSet<String> {
        let lists = self.sees(json!({"kinds": [39002], "#d": [group]}));
        assert!(lists.len() <= 1, "{lists:?}");
        let tags = lists
            .iter()
            .flat_map(|list| list["tags"].as_array().unwrap());
        tags.filter(|tag| tag[0] == "p")
            .map(|tag| tag[1].as_str().unwrap().to_owned())
            .collect()
    }

    fn wait_for_members(&mut self, group: &str, seeds: &[u64]) {
        let expected: BTreeSet<_> = seeds.iter().map(|seed| pubkey(*seed)).collect();
        wait_until("メンバーの一覧が更新される", || {
            self.members(group) == expected
        });
    }

    fn found(&mut self, group: &str, flags: &[&str]) {
        self.send(9007, group, &[]);
        let flags: Vec<[&str; 1]> = flags.iter().map(|flag| [*flag]).collect();
        let mut tags: Vec<&[&str]> = vec![&["name", "A group"]];
        tags.extend(flags.iter().map(|flag| &flag[..]));
        self.send(9002, group, &tags);
    }

    fn add(&mut self, group: &str, seed: u64) {
        self.send(9000, group, &[&["p", &pubkey(seed)]]);
    }
}

fn ids(events: &[&Event]) -> BTreeSet<String> {
    events.iter().map(|event| hex_id(event)).collect()
}

#[test]
fn 作成から投稿まで進み_参加と状態の変化をリレーの鍵で署名して発行する() {
    let relay = start(support_groups);
    let relay_pubkey = relay.information()["self"].clone();
    assert_eq!(relay.information()["nip29"], json!({"subgroups": true}));
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["restricted"]);
    let mut watcher = relay.connect();
    watcher.recv();
    let founder = watcher.query("live", json!({"kinds": [9000, 9001], "#h": [TECH]}));
    assert_eq!(founder.len(), 1);
    assert_eq!(
        founder[0]["tags"],
        json!([["h", TECH], ["p", pubkey(OPERATOR), "admin"]])
    );

    let mut member = Person::join(&relay, MEMBER);
    let refused = "restricted: only members can write to this group";
    assert_eq!(member.refusal_of(1, TECH, &[]), refused);
    member.send(9021, TECH, &[]);
    let added = watcher.recv()[2].clone();
    assert_eq!(
        (&added["kind"], &added["pubkey"]),
        (&json!(9000), &relay_pubkey)
    );
    assert_eq!(added["tags"], json!([["h", TECH], ["p", pubkey(MEMBER)]]));
    let post = member.send(1, TECH, &[]);
    operator.wait_for_members(TECH, &[OPERATOR, MEMBER]);

    let states = operator.sees(json!({"kinds": STATES, "#d": [TECH]}));
    assert_eq!(states.len(), 4);
    assert!(states.iter().all(|state| state["pubkey"] == relay_pubkey));
    let metadata = states.iter().find(|state| state["kind"] == 39000).unwrap();
    assert_eq!(
        metadata["tags"],
        json!([["d", TECH], ["name", "A group"], ["restricted"]])
    );

    member.send(9022, TECH, &[]);
    assert_eq!(watcher.recv()[2]["kind"], 9001);
    assert_eq!(member.refusal_of(1, TECH, &[]), refused);
    operator.wait_for_members(TECH, &[OPERATOR]);
    let posts = json!({"kinds": [1], "#h": [TECH]});
    assert_eq!(member.sees_ids(posts), ids(&[&post]));
}

#[test]
fn 状態イベントは_誰が送っても受け付けない() {
    let relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    for kind in 39000..=39005 {
        let event = SigningKey::from_seed(OPERATOR).sign_event(
            now(),
            kind,
            vec![vec!["d".to_owned(), TECH.to_owned()]],
            "",
        );
        let refused = "blocked: group state events are only created by this relay";
        assert_eq!(operator.client.publish(&event), (false, refused.to_owned()));
    }
}

#[test]
fn 再起動しても_権限と設定が同じで_変わっていない状態イベントは発行し直さない() {
    let mut relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["restricted", "closed"]);
    operator.send(9000, TECH, &[&["p", &pubkey(MEMBER), "admin"]]);
    let mut member = Person::join(&relay, MEMBER);
    member.send(9009, TECH, &[&["code", "pizza"]]);
    member.send(9007 + 3, TECH, &[&["e", &"ab".repeat(32)]]);
    operator.wait_for_members(TECH, &[OPERATOR, MEMBER]);
    let states = json!({"kinds": [39000, 39001, 39002, 39003, 39005], "#d": [TECH]});
    wait_until("最後の変更までの状態が発行される", || {
        let all = operator.sees(states.clone());
        let tags_of = |kind: u16| {
            let state = all.iter().find(|state| state["kind"] == kind);
            state.map_or(Vec::new(), |state| {
                state["tags"].as_array().unwrap().clone()
            })
        };
        all.len() == 5
            && tags_of(39000).contains(&json!(["closed"]))
            && tags_of(39001).contains(&json!(["p", pubkey(MEMBER), "admin"]))
    });
    let before = operator.sees_ids(states.clone());

    relay.restart();
    let mut operator = Person::join(&relay, OPERATOR);
    let mut member = Person::join(&relay, MEMBER);
    let mut other = Person::join(&relay, OTHER_MEMBER);
    let closed = "restricted: this group is closed; joining requires a valid invite code";
    assert_eq!(other.refusal_of(9021, TECH, &[]), closed);
    assert_eq!(operator.sees_ids(states), before);
    other.send(9021, TECH, &[&["code", "pizza"]]);
    other.send(1, TECH, &[]);
    member.send(9001, TECH, &[&["p", &pubkey(OTHER_MEMBER)]]);
    let refused = "restricted: only members can write to this group";
    assert_eq!(other.refusal_of(1, TECH, &[]), refused);
    operator.wait_for_members(TECH, &[OPERATOR, MEMBER]);
}

#[test]
fn 停止は時間内に終わり_発行していなかった状態は次の起動で発行する() {
    for nip43 in [false, true] {
        let situation = |time: &str| format!("nip43 = {nip43}、{time}");
        let relay = start(|config| {
            support_groups(config);
            config.nips.nip43 = nip43;
            config.management.state_file = config.storage.path.with_file_name("management.json");
        });
        let mut relay = stop_in_time(relay, &situation("グループが無い"));
        relay.restart();
        let mut operator = Person::join(&relay, OPERATOR);
        let groups: Vec<_> = (0..20).map(|n| format!("group-{n}")).collect();
        for group in &groups {
            operator.found(group, &[]);
            operator.send(9000, group, &[&["p", &pubkey(MEMBER)]]);
        }
        let mut relay = stop_in_time(relay, &situation("変更の直後"));
        drop(operator);
        relay.restart();
        let mut operator = Person::join(&relay, OPERATOR);
        for group in &groups {
            operator.wait_for_members(group, &[OPERATOR, MEMBER]);
        }
        stop_in_time(relay, &situation("発行し直した後"));
    }
}

#[test]
fn 署名の鍵を変えて再起動すると_すべての状態を新しい鍵で発行し直す() {
    let mut relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &[]);
    operator.wait_for_members(TECH, &[OPERATOR]);
    relay.stop();
    let path = relay.folder().join("relay.key");
    std::fs::write(&path, "0c".repeat(32)).unwrap();
    relay.restart();
    let renewed = relay.information()["self"].clone();
    let mut operator = Person::join(&relay, OPERATOR);
    let states = json!({"kinds": STATES, "#d": [TECH], "authors": [renewed]});
    wait_until("新しい鍵で発行し直す", || {
        operator.sees(states.clone()).len() == STATES.len()
    });
}

#[test]
fn 除外や退会のあとは_続いている購読にも_非公開グループのイベントを渡さない() {
    let relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["private", "closed"]);
    operator.add(TECH, MEMBER);
    operator.add(TECH, OTHER_MEMBER);
    let mut people = [MEMBER, OTHER_MEMBER, OUTSIDER].map(|seed| Person::join(&relay, seed));
    for person in &mut people {
        assert!(
            person
                .client
                .query("by kind", json!({"kinds": [1]}))
                .is_empty()
        );
    }
    let [member, other, outsider] = &mut people;
    let first = operator.send(1, TECH, &[]);
    for person in [&mut *member, &mut *other] {
        assert_eq!(person.client.recv()[2]["id"], hex_id(&first));
    }
    operator.send(9001, TECH, &[&["p", &pubkey(MEMBER)]]);
    let second = operator.send(1, TECH, &[]);
    assert_eq!(other.client.recv()[2]["id"], hex_id(&second));
    other.send(9022, TECH, &[]);
    operator.send(1, TECH, &[]);
    for person in [member, other, outsider] {
        person.client.expect_silence();
        assert!(person.sees(json!({"kinds": [1]})).is_empty());
        assert!(person.sees(json!({"ids": [hex_id(&first)]})).is_empty());
    }
}

fn replies(client: &mut Client, message: &Value, last: &[&str]) -> Vec<Value> {
    client.send(message.clone());
    let mut replies = Vec::new();
    loop {
        let reply = client.recv();
        let is_last = last.contains(&reply[0].as_str().unwrap());
        replies.push(reply);
        if is_last {
            return replies;
        }
    }
}

#[test]
fn 隠したグループへの応答は_存在しないグループへの応答と見分けられない() {
    let relay = start(|config| {
        support_groups(config);
        config.nips.nip50 = true;
        config.nips.nip77 = true;
    });
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found("hidden", &["private", "hidden", "closed", "restricted"]);
    operator.add("hidden", MEMBER);
    let post = operator.send(1, "hidden", &[]);
    operator.wait_for_members("hidden", &[OPERATOR, MEMBER]);

    for seeds in [&[][..], &[OUTSIDER]] {
        let mut client = challenged_client(&relay, seeds);
        let mut answers = ["hidden", "absent"].map(|group| {
            let mut answers = Vec::new();
            for filter in [
                json!({"#h": [group]}),
                json!({"#h": [group], "kinds": [1]}),
                json!({"#h": [group], "kinds": [9021], "limit": 1}),
                json!({"#d": [group]}),
                json!({"#d": [group], "kinds": STATES}),
                json!({"#h": [group], "search": "group"}),
                json!({"#h": [group], "limit": 0}),
            ] {
                answers.push(replies(
                    &mut client,
                    &json!(["REQ", "q", filter]),
                    &["EOSE", "CLOSED"],
                ));
                client.send(json!(["CLOSE", "q"]));
                answers.push(replies(
                    &mut client,
                    &json!(["COUNT", "q", filter]),
                    &["COUNT", "CLOSED"],
                ));
            }
            for tags in [json!({"#h": [group]}), json!({"#d": [group]})] {
                let found = synchronize(&mut client, "n", &tags, &set_of([]), 60_000);
                assert!(found.need.is_empty(), "{group}");
            }
            let author = seeds.first().copied().unwrap_or(OUTSIDER);
            for (kind, tags) in [
                (1, vec![]),
                (20_001, vec![]),
                (9000, vec![["p", "ab"]]),
                (9001, vec![["p", "ab"]]),
                (9002, vec![["name", "x"]]),
                (9005, vec![["e", "ab"]]),
                (9008, vec![]),
                (9009, vec![["code", "x"]]),
                (9010, vec![]),
                (9021, vec![]),
                (9021, vec![["code", "x"]]),
                (9022, vec![]),
                (1, vec![["previous", "00000000"]]),
            ] {
                let tags: Vec<&[&str]> = tags.iter().map(|tag| &tag[..]).collect();
                let (accepted, reason) = client.publish(&event(author, kind, group, &tags));
                assert!(!accepted, "{kind}");
                let expected = match (seeds, kind) {
                    ([], 9021) | ([_, ..], _) => NOT_FOUND,
                    ([], _) => NOT_AUTHENTICATED,
                };
                assert_eq!(reason, expected, "{kind}");
                answers.push(vec![json!(reason)]);
            }
            answers
        });
        let [hidden, absent] = &mut answers;
        assert_eq!(hidden, absent);

        let everything = client.query("all", json!({}));
        assert!(everything.is_empty(), "{everything:?}");
        client.send(json!(["CLOSE", "all"]));
        assert!(
            client
                .query("ids", json!({"ids": [hex_id(&post)]}))
                .is_empty()
        );
        client.send(json!(["COUNT", "c", {"kinds": [1, 9000, 39000, 39002]}]));
        assert_eq!(client.recv()[2]["count"], 0);
    }
    let mut member = Person::join(&relay, MEMBER);
    assert_eq!(member.sees_ids(json!({"kinds": [1]})), ids(&[&post]));
    assert_eq!(member.sees(json!({"kinds": STATES})).len(), STATES.len());
}

#[test]
fn 非公開グループの投稿だけを求める要求は_メンバー以外には_closed_で拒否する() {
    let relay = start(|config| {
        support_groups(config);
        config.nips.nip77 = true;
    });
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["private"]);
    let post = operator.send(1, TECH, &[]);
    operator.wait_for_members(TECH, &[OPERATOR]);
    let filter = json!({"#h": [TECH], "kinds": [1]});
    for (seeds, prefix) in [(&[][..], "auth-required"), (&[OUTSIDER], "restricted")] {
        let mut client = challenged_client(&relay, seeds);
        let reason = format!(
            "{prefix}: the requested events are only served to their authors or recipients, or to the members of the group"
        );
        for label in ["REQ", "COUNT"] {
            client.send(json!([label, "q", filter]));
            assert_eq!(client.recv(), json!(["CLOSED", "q", reason]));
        }
        open_empty(&mut client, "n", &filter);
        expect_refusal(&mut client, "n", prefix);
        let states = json!({"kinds": STATES, "#d": [TECH]});
        assert_eq!(client.query("states", states).len(), STATES.len());
    }
    let mut operator = Person::join(&relay, OPERATOR);
    assert_eq!(operator.sees_ids(filter), ids(&[&post]));
}

#[test]
fn 参加の申請は本人と管理者だけに_招待コードは管理者だけに渡す() {
    let relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &[]);
    operator.add(TECH, OTHER_MEMBER);
    let invite = operator.send(9009, TECH, &[&["code", "pizza"]]);
    let mut member = Person::join(&relay, MEMBER);
    let request = member.send(9021, TECH, &[&["code", "pizza"]]);
    let filter = json!({"kinds": [9009, 9021]});
    assert_eq!(operator.sees_ids(filter.clone()), ids(&[&invite, &request]));
    assert_eq!(member.sees_ids(filter.clone()), ids(&[&request]));
    for seed in [OTHER_MEMBER, OUTSIDER] {
        assert!(Person::join(&relay, seed).sees(filter.clone()).is_empty());
    }
}

#[test]
fn 削除したイベントは再送しても受け付けず_グループを削除すると投稿と状態が消える() {
    let mut relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &[]);
    operator.add(TECH, MEMBER);
    let mut member = Person::join(&relay, MEMBER);
    let posts: Vec<_> = (0..40).map(|_| member.send(1, TECH, &[])).collect();
    operator.send(9005, TECH, &[&["e", &hex_id(&posts[0])]]);
    assert!(member.sees(json!({"ids": [hex_id(&posts[0])]})).is_empty());
    let (accepted, reason) = member.client.publish(&posts[0]);
    assert!(!accepted && reason.starts_with("blocked: "), "{reason}");
    assert_eq!(member.sees(json!({"kinds": [1]})).len(), 39);
    operator.wait_for_members(TECH, &[OPERATOR, MEMBER]);

    let deletion = operator.send(9008, TECH, &[]);
    assert!(member.sees(json!({"kinds": [1]})).is_empty());
    assert!(member.sees(json!({"#d": [TECH]})).is_empty());
    assert_eq!(member.refusal_of(1, TECH, &[]), NOT_FOUND);
    relay.restart();
    let mut operator = Person::join(&relay, OPERATOR);
    let mut member = Person::join(&relay, MEMBER);
    assert!(member.sees(json!({"#h": [TECH]})).is_empty());
    assert!(member.sees(json!({"#d": [TECH]})).is_empty());
    assert_eq!(
        operator.sees_ids(json!({"kinds": [9008]})),
        ids(&[&deletion])
    );
    wait_until("同じ ID で作り直せる", || {
        let founding = event(OPERATOR, 9007, TECH, &[]);
        operator.client.publish(&founding).0
    });
    operator.wait_for_members(TECH, &[OPERATOR]);
    assert!(operator.sees(json!({"kinds": [1, 9002, 9005]})).is_empty());
    assert_eq!(operator.sees(json!({"kinds": [9000]})).len(), 1);
}

#[test]
fn 削除したグループの古い管理イベントを_ほかの人が再送しても受け付けない() {
    let mut relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    let founding = operator.send(9007, TECH, &[]);
    let promotion = operator.send(9000, TECH, &[&["p", &pubkey(OUTSIDER), "admin"]]);
    operator.send(9001, TECH, &[&["p", &pubkey(OUTSIDER)]]);
    operator.send(9008, TECH, &[]);
    let mut outsider = Person::join(&relay, OUTSIDER);
    let deleted = "invalid: a group with this id was deleted; ";
    wait_until("グループのイベントを消し終える", || {
        let (accepted, reason) = outsider.client.publish(&founding);
        let is_still_stored = reason == "duplicate: already have this event";
        assert_eq!(accepted, is_still_stored, "{reason:?}");
        reason.starts_with(deleted)
    });
    let states = json!({"kinds": STATES, "#d": [TECH]});
    assert!(operator.sees(states).is_empty());
    for client in [&mut outsider.client, &mut operator.client] {
        let (accepted, reason) = client.publish(&promotion);
        assert!(!accepted, "{reason:?}");
    }
    drop((operator, outsider));
    relay.restart();
    let mut outsider = Person::join(&relay, OUTSIDER);
    let (accepted, reason) = outsider.client.publish(&founding);
    assert!(!accepted && reason.starts_with(deleted), "{reason}");
    assert!(!outsider.client.publish(&promotion).0);

    let mut operator = Person::join(&relay, OPERATOR);
    wait_until("同じ ID で作り直せる", || {
        operator.client.publish(&event(OPERATOR, 9007, TECH, &[])).0
    });
    let (accepted, reason) = operator.client.publish(&promotion);
    assert!(!accepted);
    assert_eq!(reason, "invalid: the event is older than the group");
    assert!(!outsider.client.publish(&promotion).0);
    operator.wait_for_members(TECH, &[OPERATOR]);
}

fn count(person: &mut Person, filter: Value) -> u64 {
    person.client.send(json!(["COUNT", "count", filter]));
    let reply = person.client.recv();
    assert_eq!(reply[0], "COUNT", "{reply}");
    reply[2]["count"].as_u64().unwrap()
}

fn delete_and_found_again(admin: &mut Person, group: &str, founder: u64) {
    admin.send(9008, group, &[]);
    wait_until("同じ ID で作り直せる", || {
        let founding = event(founder, 9007, group, &[]);
        admin.client.publish(&founding).0
    });
}

#[test]
fn 作り直したグループに_以前の投稿を再送しても_受け付けない() {
    for max_event_age_secs in [3600, 0] {
        let relay = start(|config| {
            support_groups(config);
            config.groups.max_event_age_secs = max_event_age_secs;
        });
        let mut operator = Person::join(&relay, OPERATOR);
        operator.found(TECH, &["private"]);
        operator.add(TECH, MEMBER);
        let mut member = Person::join(&relay, MEMBER);
        let post = member.send(1, TECH, &[]);
        operator.send(9008, TECH, &[]);
        wait_until("同じ ID で作り直せる", || {
            operator.client.publish(&event(OPERATOR, 9007, TECH, &[])).0
        });
        let mut outsider = Person::join(&relay, OUTSIDER);
        for client in [&mut outsider.client, &mut member.client] {
            let (accepted, reason) = client.publish(&post);
            assert!(!accepted);
            assert_eq!(reason, "invalid: the event is older than the group");
        }
        assert!(outsider.sees(json!({"kinds": [1]})).is_empty());
    }
}

#[test]
fn 隠したグループの削除の記録は_同じ_id_で作り直した人に見えない() {
    let relay = start(|config| {
        support_groups(config);
        config.groups.creators = Creators::Anyone;
        config.nips.nip77 = true;
    });
    let mut former = Person::join(&relay, MEMBER);
    former.found(TECH, &["hidden", "private", "closed"]);
    delete_and_found_again(&mut former, TECH, OUTSIDER);
    let mut founder = Person::join(&relay, OUTSIDER);
    let mut operator = Person::join(&relay, OPERATOR);
    for filter in [
        json!({"kinds": [9008]}),
        json!({"kinds": [9008], "#h": [TECH]}),
        json!({"kinds": [9007, 9008], "authors": [pubkey(MEMBER)], "#h": [TECH]}),
    ] {
        assert!(founder.sees(filter.clone()).is_empty(), "{filter}");
        assert_eq!(count(&mut founder, filter.clone()), 0, "{filter}");
        assert_eq!(former.sees(filter.clone()).len(), 1, "{filter}");
        assert_eq!(operator.sees(filter.clone()).len(), 1, "{filter}");
        assert_eq!(count(&mut operator, filter.clone()), 1, "{filter}");
        for (person, expected) in [(&mut founder, 0), (&mut former, 1), (&mut operator, 1)] {
            let client = &mut person.client;
            let found = synchronize(client, "n", &filter, &set_of([]), 60_000);
            assert_eq!(found.need.len(), expected, "{filter}");
        }
    }
}

#[test]
fn 以前の鍵で署名した_隠したグループの状態は_同じ_id_で作り直しても見えない() {
    let mut relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["private", "hidden"]);
    operator.add(TECH, MEMBER);
    operator.wait_for_members(TECH, &[OPERATOR, MEMBER]);
    let former_key = relay.information()["self"].clone();
    drop(operator);
    relay.stop();
    std::fs::write(relay.folder().join("relay.key"), "0c".repeat(32)).unwrap();
    relay.restart();
    assert_ne!(relay.information()["self"], former_key);
    let mut operator = Person::join(&relay, OPERATOR);
    let former_states = json!({"kinds": STATES, "authors": [former_key]});
    assert!(!operator.sees(former_states.clone()).is_empty());
    delete_and_found_again(&mut operator, TECH, OPERATOR);
    let mut outsider = Person::join(&relay, OUTSIDER);
    for person in [&mut outsider, &mut operator] {
        assert!(person.sees(former_states.clone()).is_empty());
    }
}

#[test]
fn 作り直したグループに_時刻が先の以前の投稿を再送しても_受け付けない() {
    let relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["private"]);
    let ahead = event_at(now() + 600, OPERATOR, 1, TECH, &[]);
    operator.client.publish_accepted(&ahead);
    delete_and_found_again(&mut operator, TECH, OPERATOR);
    let mut outsider = Person::join(&relay, OUTSIDER);
    let (accepted, reason) = outsider.client.publish(&ahead);
    assert!(!accepted);
    assert!(reason.starts_with("blocked: "), "{reason}");
    assert!(outsider.sees(json!({"kinds": [1]})).is_empty());
}

#[test]
fn 値の無い_h_タグを先に置いても_グループの判定を避けられない() {
    let relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["restricted", "private"]);
    let live = json!({"kinds": [1, 5, 9000, 20_001, 30_000], "#h": [TECH]});
    let mut reader = Person::join(&relay, OPERATOR);
    reader.client.query("live", live);
    let mut outsider = Person::join(&relay, OUTSIDER);
    let author = pubkey(OUTSIDER);
    let sign = |kind: u16, groups: &[&[&str]]| {
        let others: [&[&str]; 2] = [&["p", &author], &["d", "x"]];
        let tags = groups.iter().chain(&others);
        let tags = tags.map(|tag| tag.iter().map(|value| (*value).to_owned()).collect());
        SigningKey::from_seed(OUTSIDER).sign_event(now(), kind, tags.collect(), "forged")
    };
    let repeated = "invalid: the event has more than one h tag";
    let missing = "invalid: the event has no h tag with a value";
    for kind in [1, 5, 9000, 20_001, 30_000] {
        for (groups, expected) in [
            (&[&["h"][..], &["h", TECH]][..], repeated),
            (&[&["h", ""], &["h", TECH]], repeated),
            (&[&["h", TECH], &["h"]], repeated),
            (&[&["h"]], missing),
        ] {
            let (accepted, reason) = outsider.client.publish(&sign(kind, groups));
            assert_eq!((accepted, reason.as_str()), (false, expected), "{kind}");
        }
    }
    let post = operator.send(1, TECH, &[]);
    assert_eq!(reader.client.recv()[2]["id"], hex_id(&post));
}

#[test]
fn 非公開のグループが残っていれば_無効にしたままでは起動せず_明示すれば起動する() {
    let mut relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["private"]);
    let post = operator.send(1, TECH, &[]);
    drop(operator);
    relay.stop();
    relay.adjust(|config| config.nips.nip29 = false);
    let reason = relay.reason_not_to_start();
    for setting in ["nips.nip29 to true", "groups.expose_when_disabled to true"] {
        assert!(reason.contains(setting), "{reason}");
    }
    relay.adjust(|config| config.groups.expose_when_disabled = true);
    relay.restart();
    let mut reader = challenged_client(&relay, &[]);
    let posts = reader.query("all", json!({"kinds": [1]}));
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["id"], hex_id(&post));
}

#[test]
fn 招待コードが残っていれば_公開のグループだけでも_無効にしたままでは起動しない() {
    let mut relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["closed"]);
    operator.send(9009, TECH, &[&["code", "pizza"]]);
    let mut outsider = Person::join(&relay, OUTSIDER);
    assert!(outsider.sees(json!({"kinds": [9009]})).is_empty());
    drop((operator, outsider));
    relay.stop();
    relay.adjust(|config| config.nips.nip29 = false);
    let reason = relay.reason_not_to_start();
    assert!(reason.contains("invite codes"), "{reason}");
}

#[test]
fn 書き出したイベントだけから復元すると_グループの台帳が無いため起動しない() {
    let mut original = start(support_groups);
    let mut operator = Person::join(&original, OPERATOR);
    operator.found(TECH, &["private"]);
    operator.wait_for_members(TECH, &[OPERATOR]);
    wait_until("状態を発行する", || {
        !operator.sees(json!({"kinds": [39000]})).is_empty()
    });
    drop(operator);
    original.stop();
    let mut restored = start(support_groups);
    restored.stop();
    for relay in [&original, &restored] {
        let settings = format!("[storage]\npath = {:?}\n", relay.folder().join("db"));
        std::fs::write(relay.folder().join("relay.toml"), settings).unwrap();
    }
    let output = succeeded(run(original.folder(), &["export"]));
    let input = &output.stdout;
    succeeded(run_with_input(restored.folder(), &["import"], input));
    let reason = restored.reason_not_to_start();
    let expected = format!("the state of the group {TECH:?} signed by this relay");
    assert!(reason.contains(&expected), "{reason}");
}

#[test]
fn 消去を依頼した人は_グループから外れ_その人が行った管理の結果は残る() {
    let mut relay = start(|config| {
        support_groups(config);
        config.nips.nip62 = true;
    });
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &["private", "closed"]);
    operator.send(9000, TECH, &[&["p", &pubkey(MEMBER), "admin"]]);
    let mut member = Person::join(&relay, MEMBER);
    member.add(TECH, OTHER_MEMBER);
    member.send(9009, TECH, &[&["code", "pizza"]]);
    operator.wait_for_members(TECH, &[OPERATOR, MEMBER, OTHER_MEMBER]);

    let request = |created_at| {
        let tags = vec![vec!["relay".to_owned(), "ALL_RELAYS".to_owned()]];
        SigningKey::from_seed(MEMBER).sign_event(created_at, 62, tags, "")
    };
    member.client.publish_accepted(&request(now() - 1000));
    operator.wait_for_members(TECH, &[OPERATOR, MEMBER, OTHER_MEMBER]);
    member.client.publish_accepted(&request(now()));
    assert!(member.sees(json!({"kinds": [1, 9000]})).is_empty());
    operator.wait_for_members(TECH, &[OPERATOR, OTHER_MEMBER]);

    relay.restart();
    let mut operator = Person::join(&relay, OPERATOR);
    operator.wait_for_members(TECH, &[OPERATOR, OTHER_MEMBER]);
    assert!(
        operator
            .sees(json!({"authors": [pubkey(MEMBER)], "kinds": [9000, 9009]}))
            .is_empty()
    );
    Person::join(&relay, OTHER_MEMBER).send(1, TECH, &[]);
    let closed = "restricted: this group is closed; joining requires a valid invite code";
    let mut outsider = Person::join(&relay, OUTSIDER);
    assert_eq!(
        outsider.refusal_of(9021, TECH, &[&["code", "pizza"]]),
        closed
    );
}

#[test]
fn 管理イベントは作者の削除依頼では消えず_期限を付けたものは拒否する() {
    let relay = start(support_groups);
    let mut operator = Person::join(&relay, OPERATOR);
    operator.found(TECH, &[]);
    let invite = operator.send(9009, TECH, &[&["code", "pizza"]]);
    let post = operator.send(1, TECH, &[]);
    let targets = [hex_id(&invite), hex_id(&post)];
    operator.send(5, TECH, &[&["e", &targets[0]], &["e", &targets[1]]]);
    assert_eq!(operator.sees_ids(json!({"ids": targets})), ids(&[&invite]));
    let far = (now() + 1000).to_string();
    let reason = operator.refusal_of(
        9001,
        TECH,
        &[&["p", &pubkey(MEMBER)], &["expiration", &far]],
    );
    assert_eq!(
        reason,
        "invalid: moderation events must not have an expiration tag"
    );
}

#[test]
fn 作成できる人を限定しなければ_誰でも作成できる() {
    for creators in [Creators::Admin, Creators::Anyone] {
        let relay = start(|config| {
            support_groups(config);
            config.groups.creators = creators;
        });
        let mut outsider = Person::join(&relay, OUTSIDER);
        let (accepted, reason) = outsider.client.publish(&event(OUTSIDER, 9007, TECH, &[]));
        assert_eq!(accepted, creators == Creators::Anyone, "{reason}");
        assert_eq!(reason.starts_with("restricted: "), !accepted, "{reason}");
    }
}

#[test]
fn 無効にすると_グループのイベントをほかのイベントと同じに扱う() {
    let relay = start(|config| {
        support_groups(config);
        config.nips.nip29 = false;
    });
    assert!(relay.information().get("nip29").is_none());
    let mut author = Person::join(&relay, OUTSIDER);
    let mut reader = challenged_client(&relay, &[]);
    assert!(reader.query("live", json!({"#h": [TECH]})).is_empty());
    let mut published = Vec::new();
    for kind in [
        1, 9, 9000, 9001, 9002, 9005, 9007, 9008, 9009, 9010, 9020, 9021, 9022, 39000,
    ] {
        let tags: [&[&str]; 2] = [&["d", TECH], &["private"]];
        let event = author.send(kind, TECH, &tags);
        assert_eq!(reader.recv()[2]["id"], hex_id(&event), "{kind}");
        published.push(event);
    }
    let old = event_at(
        now() - 100_000,
        OUTSIDER,
        1,
        TECH,
        &[&["previous", "00000000"]],
    );
    author.client.publish_accepted(&old);
    assert_eq!(reader.recv()[2]["id"], hex_id(&old));
    published.push(old);
    reader.send(json!(["CLOSE", "live"]));

    let filter = json!({"#h": [TECH]});
    reader.send(json!(["REQ", "stored", filter]));
    for _ in &published {
        assert_eq!(reader.recv()[0], "EVENT");
    }
    assert_eq!(reader.recv(), json!(["EOSE", "stored", ["finish"]]));
    reader.send(json!(["COUNT", "c", filter]));
    assert_eq!(reader.recv()[2]["count"], published.len());
    let request = author.send(5, TECH, &[&["e", &hex_id(&published[2])]]);
    published.remove(2);
    published.push(request);
    let expected = published.iter().collect::<Vec<_>>();
    assert_eq!(author.sees_ids(filter), ids(&expected));
}
