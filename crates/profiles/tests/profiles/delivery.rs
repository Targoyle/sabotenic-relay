use std::path::Path;

use sabotenic_profiles::config::Config;
use sabotenic_profiles::fetcher::{Counts, Fetcher, Report};
use sabotenic_profiles::planner::Outcome;
use sabotenic_proto::{Event, Pubkey};
use tempfile::{TempDir, tempdir};

use crate::common::{
    FakeRelay, FakeSource, client_trusting_test_authority, has_nothing_more, json_of, next, ok,
    profile, pubkeys, send, settings, sorted,
};

fn fetcher(dir: &Path, sources: &[&FakeSource], extra: &str) -> Fetcher {
    let config = Config::from_toml(&settings(dir, sources, extra)).unwrap();
    Fetcher::new(&config, client_trusting_test_authority())
}

fn outcomes(report: &Report, authors: &[Pubkey]) -> Vec<Outcome> {
    authors
        .iter()
        .map(|author| report.outcome_of(author))
        .collect()
}

struct Stage {
    dir: TempDir,
    source: FakeSource,
}

impl Stage {
    fn with_profiles_of(seeds: impl IntoIterator<Item = u64>) -> Self {
        let events = seeds.into_iter().map(|seed| profile(seed, 10, "{}"));
        Self {
            dir: tempdir().unwrap(),
            source: FakeSource::answering(events.collect()),
        }
    }

    fn relay(&self, answer: impl Fn(&Event) -> Vec<String> + Send + 'static) -> FakeRelay {
        FakeRelay::start(&self.dir.path().join("relay.sock"), answer)
    }

    fn fetch(&self, authors: &[Pubkey], extra: &str) -> Report {
        fetcher(self.dir.path(), &[&self.source], extra).fetch(authors)
    }
}

#[test]
fn 二つ目の取り込み元には_見つからなかった公開鍵だけを問い合わせる() {
    let dir = tempdir().unwrap();
    let relay = FakeRelay::storing_everything(&dir.path().join("relay.sock"));
    let newest = profile(1, 20, "新しい");
    let first = FakeSource::answering(vec![
        profile(1, 10, "古い"),
        newest.clone(),
        profile(1, 5, "もっと古い"),
    ]);
    let second = FakeSource::answering(vec![profile(1, 30, "問い合わせない"), profile(2, 1, "")]);
    let authors = pubkeys([1, 2, 3]);
    let report = fetcher(dir.path(), &[&first, &second], "").fetch(&authors);
    assert_eq!(next(&first.requests), sorted(pubkeys([1, 2, 3])));
    assert_eq!(next(&second.requests), sorted(pubkeys([2, 3])));
    assert_eq!(next(&relay.published).event, newest);
    assert_eq!(next(&relay.published).event, profile(2, 1, ""));
    assert!(has_nothing_more(&relay.published));
    let expected = [Outcome::Found, Outcome::Found, Outcome::Missing];
    assert_eq!(outcomes(&report, &authors), expected);
    let counts = Counts {
        found: 2,
        missing: 1,
        stored: 2,
        ..Counts::default()
    };
    assert_eq!(report.counts, counts);
}

#[test]
fn すべて見つかれば_次の取り込み元には接続しない() {
    let dir = tempdir().unwrap();
    let _relay = FakeRelay::storing_everything(&dir.path().join("relay.sock"));
    let first = FakeSource::answering(vec![profile(1, 10, "{}")]);
    let second = FakeSource::answering(vec![]);
    let report = fetcher(dir.path(), &[&first, &second], "").fetch(&pubkeys([1]));
    assert_eq!(report.counts.found, 1);
    assert!(has_nothing_more(&second.requests));
}

#[test]
fn どれかの取り込み元が失敗したら_見つからなかった公開鍵も失敗とする() {
    let dir = tempdir().unwrap();
    let _relay = FakeRelay::storing_everything(&dir.path().join("relay.sock"));
    let closing = FakeSource::start(|socket, _| {
        send(socket, r#"["CLOSED","profiles","error: x"]"#);
    });
    let complete = FakeSource::answering(vec![profile(1, 10, "{}")]);
    let authors = pubkeys([1, 2]);
    for sources in [[&closing, &complete], [&complete, &closing]] {
        let report = fetcher(dir.path(), &sources, "").fetch(&authors);
        let expected = [Outcome::Found, Outcome::Failed];
        assert_eq!(outcomes(&report, &authors), expected);
        assert_eq!(report.counts.failed_sources, 1);
    }
}

#[test]
fn リレーの応答を結果ごとに数える() {
    let stage = Stage::with_profiles_of(1..=4);
    let [stored, duplicate, outdated, _] = [1, 2, 3, 4].map(|seed| profile(seed, 10, "{}").id);
    let _relay = stage.relay(move |event| {
        let another = profile(9, 1, "{}");
        let (accepted, reason) = match event.id {
            id if id == stored => (true, ""),
            id if id == duplicate => (true, "duplicate: already have this event"),
            id if id == outdated => (false, "duplicate: a newer version is stored"),
            _ => (false, "blocked: this public key is banned"),
        };
        vec![
            r#"["NOTICE","x"]"#.to_owned(),
            "not json".to_owned(),
            ok(&another, false, "error: x"),
            ok(event, accepted, reason),
        ]
    });
    let authors = pubkeys(1..=4);
    let report = stage.fetch(&authors, "");
    let counts = Counts {
        found: 4,
        stored: 1,
        duplicate: 1,
        outdated: 1,
        refused: 1,
        ..Counts::default()
    };
    assert_eq!(report.counts, counts);
    assert_eq!(outcomes(&report, &authors), [Outcome::Found; 4]);
}

#[test]
fn リレーが今は保存できないと答えたら_残りを送らず失敗とする() {
    for reason in [
        "rate-limited: slow down",
        "error: could not store the event",
    ] {
        let stage = Stage::with_profiles_of(1..=3);
        let relay = stage.relay(move |event| vec![ok(event, false, reason)]);
        let authors = pubkeys(1..=3);
        let report = stage.fetch(&authors, "");
        assert_eq!(report.counts.undelivered, 3);
        assert_eq!(outcomes(&report, &authors), [Outcome::Failed; 3]);
        next(&relay.published);
        assert!(has_nothing_more(&relay.published));
    }
}

#[test]
fn リレーが停止中か応答しなければ失敗とし_再び動けば送れる() {
    let stage = Stage::with_profiles_of([1]);
    let authors = pubkeys([1]);
    let short = "[limits]\nrequest_timeout_secs = 1\n";
    let mut fetcher = fetcher(stage.dir.path(), &[&stage.source], short);
    assert_eq!(fetcher.fetch(&authors).counts.undelivered, 1);
    let silent = stage.relay(|_| vec![]);
    assert_eq!(fetcher.fetch(&authors).counts.undelivered, 1);
    drop(silent);
    let _relay = stage.relay(|event| vec![ok(event, true, "")]);
    let report = fetcher.fetch(&authors);
    assert_eq!(report.counts.stored, 1);
    assert_eq!(report.outcome_of(&authors[0]), Outcome::Found);
}

#[test]
fn 設定したヘッダーを付けて接続し_受け取ったイベントの内容を変えずに送る() {
    let stage = Stage {
        dir: tempdir().unwrap(),
        source: FakeSource::answering(vec![profile(1, 10, "\u{1}\n\"\\/日本語😀")]),
    };
    let relay = stage.relay(|event| vec![ok(event, true, "")]);
    let extra = "[relay.headers]\nX-Real-IP = \"127.0.0.1\"\nhost = \"relay.example\"\n";
    let report = stage.fetch(&pubkeys([1]), extra);
    assert_eq!(report.counts.stored, 1);
    let published = next(&relay.published);
    assert_eq!(published.headers["x-real-ip"], "127.0.0.1");
    assert_eq!(published.headers["host"], "relay.example");
    published.event.verify(&mut Vec::new()).unwrap();
    let expected = json_of(&profile(1, 10, "\u{1}\n\"\\/日本語😀"));
    assert_eq!(json_of(&published.event), expected);
}

#[test]
fn ループバックのポートで待ち受けるリレーにも送れる() {
    let stage = Stage::with_profiles_of(1..=2);
    let (relay, address) = FakeRelay::on_loopback(|event| vec![ok(event, true, "")]);
    let text = settings(stage.dir.path(), &[&stage.source], "");
    let unix = format!("unix:{}", stage.dir.path().join("relay.sock").display());
    let text = text.replace(&unix, &format!("ws://{address}"));
    let config = Config::from_toml(&text).unwrap();
    let report = Fetcher::new(&config, client_trusting_test_authority()).fetch(&pubkeys([1, 2]));
    assert_eq!(report.counts.stored, 2);
    let published = next(&relay.published);
    assert_eq!(published.headers["host"], address.to_string());
}
