use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use sabotenic_proto::Event;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::quota::{Quota, QuotaLimit, WhenFull};
use super::{MembershipAnswer, MembershipRequest, claim_of, join, leave, standing};
use crate::access_log::AccessLog;
use crate::admission::SourceKey;
use crate::client_address::Source;
use crate::flow::{Client, EventReservation, Inbox, LiveEvent, Receipt, WriteResult};
use crate::metrics;
use crate::moderation::{ChangeError, Key, Moderation};

const WRONG_CLAIMS: QuotaLimit = QuotaLimit {
    uses: 10,
    window: Duration::from_secs(10 * 60),
    keys: 1_024,
    keys_per_network: 128,
    when_full: WhenFull::RefuseNewKeys,
};
const CHANGES: QuotaLimit = QuotaLimit {
    uses: 4,
    window: Duration::from_secs(10 * 60),
    keys: 10_000,
    keys_per_network: 10_000,
    when_full: WhenFull::RefuseNewKeys,
};

#[derive(Debug)]
pub struct Application {
    pub client: Client,
    pub live: LiveEvent,
    pub reservation: EventReservation,
}

#[derive(Debug)]
pub struct DeskParts {
    pub requests: Receiver<Application>,
    pub moderation: Arc<Moderation>,
    pub inboxes: Vec<mpsc::Sender<Inbox>>,
    pub access_log: Option<AccessLog>,
}

#[derive(Debug)]
pub struct Desk {
    parts: DeskParts,
    wrong_claims: Quota<SourceKey>,
    changes: Quota<Key>,
}

impl Desk {
    pub fn new(parts: DeskParts) -> Self {
        Self {
            parts,
            wrong_claims: Quota::new(WRONG_CLAIMS),
            changes: Quota::new(CHANGES),
        }
    }

    pub fn run(mut self) {
        while let Ok(Application {
            client,
            live,
            reservation: _until_answered,
        }) = self.parts.requests.recv()
        {
            let answer = self.answer(client.source, &live.event, Instant::now());
            if let Some(answer) = answer {
                self.reply(client, &live.event, answer);
            }
        }
    }

    fn answer(&mut self, source: Source, event: &Event, now: Instant) -> Option<MembershipAnswer> {
        let author = Key::from(event.pubkey);
        let decided = match MembershipRequest::of(event)? {
            MembershipRequest::Join => self.join(source, author, claim_of(event), now),
            MembershipRequest::Leave => self.leave(author, now),
        };
        Some(decided.unwrap_or_else(|answer| answer))
    }

    fn join(
        &mut self,
        source: Source,
        applicant: Key,
        claim: &str,
        now: Instant,
    ) -> Result<MembershipAnswer, MembershipAnswer> {
        let moderation = &self.parts.moderation;
        moderation.read(|state| standing(state, &applicant))?;
        let source = SourceKey::from(source);
        self.wrong_claims
            .check(&source, now)
            .map_err(MembershipAnswer::TooManyWrongClaims)?;
        if !moderation.read(|state| state.membership.accepts(claim)) {
            self.wrong_claims.spend(source, now);
            return Err(MembershipAnswer::WrongClaim);
        }
        self.changes
            .check(&applicant, now)
            .map_err(MembershipAnswer::TooManyChanges)?;
        moderation
            .change(|state| join(state, applicant, claim))
            .map_err(refusal)?;
        self.changes.spend(applicant, now);
        Ok(MembershipAnswer::Joined)
    }

    fn leave(&mut self, member: Key, now: Instant) -> Result<MembershipAnswer, MembershipAnswer> {
        let moderation = &self.parts.moderation;
        if !moderation.read(|state| state.has_member(&member)) {
            return Err(MembershipAnswer::NotAMember);
        }
        self.changes
            .check(&member, now)
            .map_err(MembershipAnswer::TooManyChanges)?;
        moderation
            .change(|state| leave(state, member))
            .map_err(refusal)?;
        self.changes.spend(member, now);
        Ok(MembershipAnswer::Left)
    }

    fn reply(&self, client: Client, event: &Event, answer: MembershipAnswer) {
        metrics::count_event(answer.into());
        if let Some(log) = &self.parts.access_log {
            log.event(client, event, answer.into());
        }
        if let Some(inbox) = self.parts.inboxes.get(client.worker) {
            let receipt = Receipt {
                conn: client.conn,
                event_id: event.id,
                result: WriteResult::Membership(answer),
            };
            let _ = inbox.blocking_send(Inbox::Written {
                receipts: vec![receipt],
                delivery: None,
            });
        }
    }
}

fn refusal(error: ChangeError<MembershipAnswer>) -> MembershipAnswer {
    match error {
        ChangeError::Refused(answer) => answer,
        ChangeError::NotSaved(error) => {
            tracing::error!(%error, "cannot save a change of the member list");
            MembershipAnswer::NotSaved
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use sabotenic_proto::signing::SigningKey;

    use super::*;
    use crate::config::Config;
    use crate::moderation::{Claim, Decision};
    use crate::rate::WaitMillis;
    use crate::test_support::{TemporaryDir, temporary_dir};

    const CODE: &str = "invite-code";

    struct Stage {
        desk: Desk,
        now: Instant,
        dir: TemporaryDir,
    }

    fn stage() -> Stage {
        let dir = temporary_dir();
        let mut config = Config::default();
        config.management.state_file = dir.path().join("state").join("management.json");
        config.nips.nip43 = true;
        let moderation = Arc::new(Moderation::open(&config, None).unwrap());
        moderation
            .change(|state| state.membership.add_claim(Claim::new(CODE).unwrap()))
            .unwrap();
        let (_, requests) = std::sync::mpsc::channel();
        let parts = DeskParts {
            requests,
            moderation,
            inboxes: Vec::new(),
            access_log: None,
        };
        Stage {
            desk: Desk::new(parts),
            now: Instant::now(),
            dir,
        }
    }

    impl Stage {
        fn ask(&mut self, source: &str, seed: u64, tag: &[&str]) -> MembershipAnswer {
            let kind = if tag[0] == "claim" { 28934 } else { 28936 };
            let tag = tag.iter().map(|value| (*value).to_owned()).collect();
            let event = SigningKey::from_seed(seed).sign_event(1, kind, vec![tag], "");
            let source = source.parse::<IpAddr>().unwrap().into();
            self.desk.answer(source, &event, self.now).unwrap()
        }

        fn join(&mut self, source: &str, seed: u64, code: &str) -> MembershipAnswer {
            self.ask(source, seed, &["claim", code])
        }

        fn leave(&mut self, seed: u64) -> MembershipAnswer {
            self.ask("192.0.2.1", seed, &["-"])
        }

        fn has_member(&self, seed: u64) -> bool {
            let key = Key::from(SigningKey::from_seed(seed).pubkey());
            self.desk
                .parts
                .moderation
                .read(|state| state.has_member(&key))
        }
    }

    #[test]
    fn 参加と離脱は状態を変え_繰り返しても成功として答える() {
        let mut stage = stage();
        assert_eq!(stage.leave(1), MembershipAnswer::NotAMember);
        assert_eq!(stage.join("192.0.2.1", 1, CODE), MembershipAnswer::Joined);
        assert!(stage.has_member(1) && !stage.has_member(2));
        for code in [CODE, "wrong"] {
            let again = stage.join("192.0.2.1", 1, code);
            assert_eq!(again, MembershipAnswer::AlreadyMember);
        }
        assert_eq!(stage.leave(1), MembershipAnswer::Left);
        assert!(!stage.has_member(1));
    }

    #[test]
    fn 誤った招待コードが続くと_正しいコードでも一定時間は断り_ほかの接続元には影響しない() {
        let mut stage = stage();
        for _ in 0..WRONG_CLAIMS.uses {
            let answer = stage.join("2001:db8::1", 1, "wrong-code");
            assert_eq!(answer, MembershipAnswer::WrongClaim);
        }
        for (source, code) in [("2001:db8::1", "wrong-code"), ("2001:db8::2", CODE)] {
            let answer = stage.join(source, 2, code);
            let expected = MembershipAnswer::TooManyWrongClaims(WaitMillis(600_000));
            assert_eq!(answer, expected);
        }
        let from_elsewhere = stage.join("2001:db8:0:1::1", 2, CODE);
        assert_eq!(from_elsewhere, MembershipAnswer::Joined);
        stage.now += WRONG_CLAIMS.window;
        let later = stage.join("2001:db8::1", 1, CODE);
        assert_eq!(later, MembershipAnswer::Joined);
    }

    #[test]
    fn ipv6_の_48_ビットのネットワーク_1_つでは_ほかの接続元の参加を止められない() {
        let mut stage = stage();
        for subnet in 0..WRONG_CLAIMS.keys_per_network {
            let answer = stage.join(&format!("2001:db8:0:{subnet:x}::1"), 1, "wrong-code");
            assert_eq!(answer, MembershipAnswer::WrongClaim);
        }
        for code in ["wrong-code", CODE] {
            let answer = stage.join("2001:db8:0:ffff::1", 1, code);
            let expected = MembershipAnswer::TooManyWrongClaims(WaitMillis(600_000));
            assert_eq!(answer, expected);
        }
        for (seed, source) in (1..).zip(["2001:db8:1::1", "192.0.2.1", "2001:db8:0:1::1"]) {
            let answer = stage.join(source, seed, CODE);
            assert_eq!(answer, MembershipAnswer::Joined, "{source}");
        }
    }

    #[test]
    fn 正しいコードでの参加は_接続元が同じでも回数に数えない() {
        let mut stage = stage();
        for seed in 0..u64::from(WRONG_CLAIMS.uses) + 5 {
            let answer = stage.join("192.0.2.1", seed, CODE);
            assert_eq!(answer, MembershipAnswer::Joined, "{seed}");
        }
    }

    #[test]
    fn 参加と離脱の繰り返しは_公開鍵ごとの回数で止める() {
        let mut stage = stage();
        for turn in 0..CHANGES.uses {
            let answer = match turn % 2 {
                0 => stage.join("192.0.2.1", 1, CODE),
                _ => stage.leave(1),
            };
            assert!(answer.is_accepted(), "{turn}");
        }
        let refused = stage.join("192.0.2.1", 1, CODE);
        assert!(matches!(refused, MembershipAnswer::TooManyChanges(_)));
        assert!(!stage.has_member(1));
        assert_eq!(stage.join("192.0.2.1", 2, CODE), MembershipAnswer::Joined);
        stage.now += CHANGES.window;
        assert_eq!(stage.join("192.0.2.1", 1, CODE), MembershipAnswer::Joined);
    }

    #[test]
    fn 禁止した公開鍵は正しいコードでも参加できず_禁止も解除されない() {
        let mut stage = stage();
        let banned = Key::from(SigningKey::from_seed(1).pubkey());
        let moderation = Arc::clone(&stage.desk.parts.moderation);
        moderation
            .change(|state| state.decide_pubkey(Decision::Ban, banned, "spam".to_owned()))
            .unwrap();
        assert_eq!(stage.join("192.0.2.1", 1, CODE), MembershipAnswer::Banned);
        assert!(moderation.read(|state| state.pubkeys.bans(&banned)));
    }

    #[test]
    fn 招待コードの照合と保存の間に禁止された公開鍵も参加できない() {
        let mut stage = stage();
        let banned = Key::from(SigningKey::from_seed(1).pubkey());
        let moderation = Arc::clone(&stage.desk.parts.moderation);
        let applicant = &mut stage;
        let answer = std::thread::scope(|scope| {
            let joining = moderation.change(|state| {
                let joining = scope.spawn(move || applicant.join("192.0.2.1", 1, CODE));
                std::thread::sleep(Duration::from_millis(200));
                let decided = state.decide_pubkey(Decision::Ban, banned, String::new());
                decided.map(|()| joining)
            });
            joining.unwrap().join().unwrap()
        });
        assert_eq!(answer, MembershipAnswer::Banned);
        assert!(!stage.has_member(1));
        assert!(moderation.read(|state| state.pubkeys.bans(&banned)));
    }

    #[test]
    fn 状態を保存できなければ_参加させずに失敗を返す() {
        let mut stage = stage();
        std::fs::remove_dir_all(stage.dir.path().join("state")).unwrap();
        assert_eq!(stage.join("192.0.2.1", 1, CODE), MembershipAnswer::NotSaved);
        assert!(!stage.has_member(1));
    }
}
