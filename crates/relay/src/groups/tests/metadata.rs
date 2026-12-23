use sabotenic_proto::hex;

use super::simulation::*;
use crate::config::{Creators, Groups};
use crate::groups::*;

const TECH: &str = "tech";

fn edit(simulation: &mut Simulation, tags: &[Tag]) -> Result<(), GroupRefusal> {
    let result = simulation.send(ALICE, KIND_EDIT_METADATA, TECH, tags);
    result.map(|_| ())
}

fn published(simulation: &Simulation) -> &[Tag] {
    simulation.state_tags(TECH, KIND_GROUP_METADATA).unwrap()
}

#[test]
fn 編集した項目をすべて_39000_に反映し_次の編集で省略した項目は消える() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let all = [
        tag(&["name", "Pizza Lovers"]),
        tag(&["picture", "https://relay.example/pizza.png"]),
        tag(&["banner", "https://relay.example/banner.png"]),
        tag(&["about", "ピザが好きな人の集まり"]),
        tag(&["private"]),
        tag(&["restricted"]),
        tag(&["hidden"]),
        tag(&["closed"]),
        tag(&["supported_kinds", "9", "11"]),
    ];
    let mut reversed = all.to_vec();
    reversed.reverse();
    edit(&mut simulation, &reversed).unwrap();
    assert_eq!(published(&simulation), all);

    edit(&mut simulation, &all[..1]).unwrap();
    assert_eq!(published(&simulation), &all[..1]);
    assert_eq!(
        simulation.group(TECH).metadata(),
        &Metadata {
            name: "Pizza Lovers".to_owned(),
            ..Metadata::default()
        }
    );
}

#[test]
fn 値の無い項目と空の項目は省略とみなし_知らないタグは無視する() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let tags = [
        tag(&["name"]),
        tag(&["about", ""]),
        tag(&["public"]),
        tag(&["color", "red"]),
        tag(&["private", "false"]),
    ];
    edit(&mut simulation, &tags).unwrap();
    assert_eq!(published(&simulation), [tag(&["private"])]);
}

#[test]
fn 対応する_kind_の一覧は_空と省略を区別し_不正な値を拒否する() {
    let mut simulation = Simulation::with(Groups {
        creators: Creators::Anyone,
        max_supported_kinds: 3,
        ..Groups::default()
    });
    simulation
        .send(ALICE, KIND_CREATE_GROUP, TECH, &[])
        .unwrap();
    edit(&mut simulation, &[tag(&["supported_kinds"])]).unwrap();
    assert_eq!(published(&simulation), [tag(&["supported_kinds"])]);
    edit(
        &mut simulation,
        &[tag(&["supported_kinds", "11", "9", "9"])],
    )
    .unwrap();
    assert_eq!(
        published(&simulation),
        [tag(&["supported_kinds", "9", "11"])]
    );
    for text in ["", "x", "-1", "+9", "09", " 9", "65536"] {
        let result = edit(&mut simulation, &[tag(&["supported_kinds", text])]);
        let refusal = GroupRefusal::MalformedTag {
            tag: "supported_kinds",
        };
        assert_eq!(result, Err(refusal), "{text:?}");
    }
    let result = edit(
        &mut simulation,
        &[tag(&["supported_kinds", "1", "2", "3", "4"])],
    );
    assert!(matches!(result, Err(GroupRefusal::TooMany { max: 3, .. })));
}

#[test]
fn 長すぎる項目と_同じ項目の繰り返しを拒否する() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let settings = simulation.settings.clone();
    for (name, max_bytes) in [
        ("name", settings.max_name_bytes),
        ("picture", settings.max_url_bytes),
        ("banner", settings.max_url_bytes),
        ("about", settings.max_about_bytes),
    ] {
        let longest = tag(&[name, &"a".repeat(max_bytes)]);
        edit(&mut simulation, std::slice::from_ref(&longest)).unwrap();
        let result = edit(&mut simulation, &[tag(&[name, &"a".repeat(max_bytes + 1)])]);
        let refusal = GroupRefusal::LongTag {
            tag: name,
            max_bytes,
        };
        assert_eq!(result, Err(refusal));
        let result = edit(&mut simulation, &[longest.clone(), longest]);
        assert_eq!(result, Err(GroupRefusal::RepeatedTag { tag: name }));
    }
}

#[test]
fn 音声と映像の指定は拒否する() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let result = edit(&mut simulation, &[tag(&["name", "x"]), tag(&["livekit"])]);
    assert_eq!(result, Err(GroupRefusal::LiveKit));
    assert!(published(&simulation).is_empty());
}

#[test]
fn ピンの一覧は_届いた順のまま全体を置き換え_空の一覧で消える() {
    let mut simulation = Simulation::with_groups(&[TECH]);
    let author = hex::encode(&BOB);
    let event = |byte: u8| tag(&["e", &hex::encode(&[byte; 32])]);
    let address = |text: &str| tag(&["a", &format!("30023:{author}:{text}")]);
    let mut pin = |tags: &[Tag]| {
        simulation
            .send(ALICE, KIND_UPDATE_PINS, TECH, tags)
            .unwrap();
        let pins = simulation.state_tags(TECH, KIND_GROUP_PINS);
        pins.unwrap().to_vec()
    };
    let first = [event(1), address("a:b"), event(2), address("")];
    assert_eq!(pin(&first), first);
    let second = [event(2), event(1)];
    assert_eq!(pin(&second), second);
    assert!(pin(&[]).is_empty());
}

#[test]
fn ピンの一覧は_不正な値と重複と上限超過を拒否する() {
    let mut simulation = Simulation::with(Groups {
        creators: Creators::Anyone,
        max_pins: 2,
        max_address_bytes: 80,
        ..Groups::default()
    });
    simulation
        .send(ALICE, KIND_CREATE_GROUP, TECH, &[])
        .unwrap();
    let mut pin = |tags: &[Tag]| simulation.send(ALICE, KIND_UPDATE_PINS, TECH, tags);
    let author = hex::encode(&BOB);
    let event = |byte: u8| tag(&["e", &hex::encode(&[byte; 32])]);
    for malformed in [tag(&["e"]), tag(&["e", "01"])] {
        assert_eq!(
            pin(&[malformed]),
            Err(GroupRefusal::MalformedTag { tag: "e" })
        );
    }
    for address in [
        "".to_owned(),
        "30023".to_owned(),
        format!("30023:{author}"),
        "30023:b0:x".to_owned(),
        format!("x:{author}:x"),
        format!("030023:{author}:x"),
    ] {
        let refusal = GroupRefusal::MalformedTag { tag: "a" };
        assert_eq!(pin(&[tag(&["a", &address])]), Err(refusal), "{address:?}");
    }
    let long = tag(&["a", &format!("30023:{author}:{}", "x".repeat(20))]);
    assert!(matches!(
        pin(&[long]),
        Err(GroupRefusal::LongTag { tag: "a", .. })
    ));
    assert_eq!(pin(&[event(1), event(1)]), Err(GroupRefusal::RepeatedPin));
    pin(&[event(1), event(2)]).unwrap();
    let result = pin(&[event(1), event(2), event(3)]);
    assert!(matches!(result, Err(GroupRefusal::TooMany { max: 2, .. })));
}
