use std::collections::HashMap;

use proptest::prelude::*;

use super::*;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

const fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn key(number: u16) -> Pubkey {
    let mut key = [0; 32];
    key[..2].copy_from_slice(&number.to_be_bytes());
    key
}

fn keys(numbers: impl IntoIterator<Item = u16>) -> Vec<Pubkey> {
    numbers.into_iter().map(key).collect()
}

fn limits() -> Limits {
    Limits {
        batch_wait_ms: 200,
        min_interval_ms: 1000,
        max_authors_per_request: 3,
        authors_per_day: 86_400,
        authors_burst: 10,
        max_waiting: 5,
        max_waiting_secs: 30,
        max_remembered: 4,
        refresh_secs: 1000,
        retry_missing_secs: 100,
        retry_failed_secs: 10,
        ..Limits::default()
    }
}

fn want_all(planner: &mut Planner, now: Duration, numbers: impl IntoIterator<Item = u16>) {
    for number in numbers {
        assert_eq!(planner.want(now, key(number)), Admission::Queued);
    }
}

#[test]
fn 最初の公開鍵が届いてから一定時間待ち_その間に届いた分をまとめて問い合わせる() {
    let mut planner = Planner::new(&limits());
    assert_eq!(planner.next_step(ms(0)), Step::WaitForNotice);
    want_all(&mut planner, ms(50), [1]);
    assert_eq!(planner.next_step(ms(50)), Step::WaitUntil(ms(250)));
    want_all(&mut planner, ms(200), [2]);
    assert_eq!(planner.next_step(ms(249)), Step::WaitUntil(ms(250)));
    assert_eq!(planner.next_step(ms(250)), Step::Ask(keys([1, 2])));
}

#[test]
fn 一度に問い合わせる上限の数が集まれば待たず_残りは間隔を空けて問い合わせる() {
    let mut planner = Planner::new(&limits());
    want_all(&mut planner, ms(0), 1..=5);
    assert_eq!(planner.next_step(ms(0)), Step::Ask(keys(1..=3)));
    planner.finish(ms(100), |_| Outcome::Found);
    assert_eq!(planner.next_step(ms(300)), Step::WaitUntil(ms(1000)));
    assert_eq!(planner.next_step(ms(1000)), Step::Ask(keys([4, 5])));
}

#[test]
fn 待機中と問い合わせ中の公開鍵は_重ねて待機させない() {
    let mut planner = Planner::new(&limits());
    want_all(&mut planner, ms(0), [1]);
    assert_eq!(planner.want(ms(1), key(1)), Admission::AlreadyQueued);
    assert_eq!(planner.next_step(ms(200)), Step::Ask(keys([1])));
    assert_eq!(planner.want(ms(201), key(1)), Admission::AlreadyQueued);
    want_all(&mut planner, ms(202), [2]);
    assert_eq!(planner.next_step(ms(5000)), Step::WaitForNotice);
    planner.finish(ms(5000), |_| Outcome::Found);
    assert_eq!(planner.next_step(ms(5000)), Step::Ask(keys([2])));
}

#[test]
fn 前回の結果に応じた時間が過ぎるまで問い合わせない() {
    for (outcome, secs) in [
        (Outcome::Found, 1000),
        (Outcome::Missing, 100),
        (Outcome::Failed, 10),
    ] {
        let mut planner = Planner::new(&limits());
        want_all(&mut planner, ms(0), [1]);
        assert_eq!(planner.next_step(ms(200)), Step::Ask(keys([1])));
        planner.finish(ms(500), |_| outcome);
        let again_at = ms(500 + secs * 1000);
        let just_before = again_at - ms(1);
        assert_eq!(planner.want(just_before, key(1)), Admission::AskedRecently);
        assert_eq!(planner.want(again_at, key(1)), Admission::Queued);
    }
}

#[test]
fn 待機の上限を超えた分は受け付けず_件数を数える() {
    let mut planner = Planner::new(&limits());
    want_all(&mut planner, ms(0), 1..=5);
    for number in 6..=9 {
        assert_eq!(planner.want(ms(0), key(number)), Admission::NoRoom);
    }
    let discarded = planner.take_discarded();
    assert_eq!((discarded.no_room, discarded.too_old), (4, 0));
    assert_eq!(planner.take_discarded(), Discarded::default());
    assert_eq!(planner.next_step(ms(0)), Step::Ask(keys(1..=3)));
    assert_eq!(planner.want(ms(0), key(6)), Admission::Queued);
}

#[test]
fn 待機が長引いた公開鍵は捨て_もう一度通知されれば待機させる() {
    let mut planner = Planner::new(&limits());
    want_all(&mut planner, ms(0), [1]);
    want_all(&mut planner, ms(1), [2]);
    assert_eq!(planner.next_step(ms(30_001)), Step::Ask(keys([2])));
    assert_eq!(planner.take_discarded().too_old, 1);
    assert_eq!(planner.want(ms(30_002), key(1)), Admission::Queued);
}

#[test]
fn 公開鍵の数の上限を使い切ると_回復した分だけ問い合わせる() {
    let mut planner = Planner::new(&Limits {
        authors_burst: 4,
        max_waiting: 100,
        min_interval_ms: 0,
        ..limits()
    });
    want_all(&mut planner, ms(0), 0..10);
    assert_eq!(planner.next_step(ms(0)), Step::Ask(keys(0..3)));
    planner.finish(ms(0), |_| Outcome::Missing);
    assert_eq!(planner.next_step(ms(0)), Step::Ask(keys([3])));
    planner.finish(ms(0), |_| Outcome::Missing);
    assert_eq!(planner.next_step(ms(0)), Step::WaitUntil(ms(1000)));
    assert_eq!(planner.next_step(ms(1000)), Step::Ask(keys([4])));
    planner.finish(ms(1000), |_| Outcome::Missing);
    assert_eq!(planner.next_step(ms(3500)), Step::Ask(keys([5, 6])));
}

#[test]
fn 時刻の上限でも_panic_しない() {
    let mut planner = Planner::new(&limits());
    want_all(&mut planner, Duration::MAX, 1..=3);
    assert_eq!(planner.next_step(Duration::MAX), Step::Ask(keys(1..=3)));
    planner.finish(Duration::MAX, |_| Outcome::Found);
    assert_eq!(planner.next_step(Duration::MAX), Step::WaitForNotice);
}

#[derive(Debug, Clone)]
enum Action {
    Want(u16),
    Advance(u64),
    Step,
    Finish(Vec<Outcome>),
}

fn actions() -> impl Strategy<Value = Vec<Action>> {
    let outcome = prop_oneof![
        Just(Outcome::Found),
        Just(Outcome::Missing),
        Just(Outcome::Failed)
    ];
    let action = prop_oneof![
        6 => (0..60u16).prop_map(Action::Want),
        3 => (0..5000u64).prop_map(Action::Advance),
        4 => Just(Action::Step),
        3 => prop::collection::vec(outcome, 60).prop_map(Action::Finish),
    ];
    prop::collection::vec(action, 0..300)
}

fn small_limits() -> impl Strategy<Value = Limits> {
    (
        (0..500u64, 0..3000u64, 1..8usize),
        (1..2_000_000u32, 1..20u32),
        (0..20usize, 1..20u64, 1..20usize),
        (1..60u64, 1..60u64, 1..60u64),
    )
        .prop_map(|(pace, allowance, room, again)| Limits {
            batch_wait_ms: pace.0,
            min_interval_ms: pace.1,
            max_authors_per_request: pace.2,
            authors_per_day: allowance.0,
            authors_burst: allowance.1,
            max_waiting: room.0,
            max_waiting_secs: room.1,
            max_remembered: room.2,
            refresh_secs: again.0,
            retry_missing_secs: again.1,
            retry_failed_secs: again.2,
            ..Limits::default()
        })
}

fn number_of(pubkey: &Pubkey) -> usize {
    usize::from(u16::from_be_bytes([pubkey[0], pubkey[1]]))
}

proptest! {
    #[test]
    fn どの順に通知と結果が届いても_上限を守り続ける(
        limits in small_limits(),
        actions in actions(),
    ) {
        let mut planner = Planner::new(&limits);
        let mut now = Duration::ZERO;
        let mut in_progress: Option<Vec<Pubkey>> = None;
        let mut last_asked_at: Option<Duration> = None;
        let mut asked_total = 0u128;
        let mut settled: HashMap<Pubkey, Duration> = HashMap::new();
        for action in actions {
            match action {
                Action::Want(number) => {
                    let admission = planner.want(now, key(number));
                    if admission == Admission::AskedRecently {
                        prop_assert!(settled.get(&key(number)).is_some_and(|at| now < *at));
                    }
                }
                Action::Advance(by) => now += ms(by),
                Action::Step => match planner.next_step(now) {
                    Step::WaitForNotice => {}
                    Step::WaitUntil(at) => {
                        prop_assert!(at > now);
                        prop_assert!(in_progress.is_none());
                    }
                    Step::Ask(authors) => {
                        prop_assert!(in_progress.is_none());
                        prop_assert!(!authors.is_empty());
                        prop_assert!(authors.len() <= limits.max_authors_per_request);
                        if let Some(last) = last_asked_at {
                            prop_assert!(now - last >= ms(limits.min_interval_ms));
                        }
                        last_asked_at = Some(now);
                        asked_total += authors.len() as u128;
                        let recovered = u128::from(limits.authors_per_day) * now.as_millis()
                            / u128::from(DAY_MS);
                        let allowed = u128::from(limits.authors_burst) + recovered + 1;
                        prop_assert!(asked_total <= allowed);
                        in_progress = Some(authors);
                    }
                },
                Action::Finish(outcomes) => {
                    let outcome_of = |pubkey: &Pubkey| outcomes[number_of(pubkey)];
                    planner.finish(now, outcome_of);
                    for pubkey in in_progress.take().unwrap_or_default() {
                        let secs = match outcome_of(&pubkey) {
                            Outcome::Found => limits.refresh_secs,
                            Outcome::Missing => limits.retry_missing_secs,
                            Outcome::Failed => limits.retry_failed_secs,
                        };
                        settled.insert(pubkey, now + Duration::from_secs(secs));
                    }
                }
            }
            prop_assert!(planner.waiting.len() <= limits.max_waiting);
            prop_assert!(planner.remembered.len() <= limits.max_remembered);
            let unanswered = planner.waiting.len() + planner.asked.len();
            prop_assert_eq!(planner.unanswered.len(), unanswered);
        }
    }

    #[test]
    fn 示された時刻まで待てば_必ず問い合わせるか_待機が空になる(
        limits in small_limits(),
        numbers in prop::collection::vec(0..60u16, 1..40),
    ) {
        let mut planner = Planner::new(&limits);
        for number in numbers {
            planner.want(Duration::ZERO, key(number));
        }
        let mut now = Duration::ZERO;
        while !planner.waiting.is_empty() {
            let waiting = planner.waiting.len();
            if let Step::WaitUntil(at) = planner.next_step(now) {
                now = at;
                let step = planner.next_step(now);
                prop_assert!(!matches!(step, Step::WaitUntil(_)), "{:?}", step);
            }
            planner.finish(now, |_| Outcome::Found);
            prop_assert!(planner.waiting.len() < waiting);
        }
    }
}
