use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;

use sabotenic_proto::{Filter, Pubkey};

use crate::config::{ListenAddress, Profiles};
use crate::metrics::{self, ProfileNotice};

const KIND_PROFILE: u16 = 0;

#[derive(Debug)]
pub struct Notifier {
    socket: UnixDatagram,
    receiver: PathBuf,
    max_authors: usize,
}

impl Notifier {
    pub fn open(config: &Profiles) -> io::Result<Option<Self>> {
        let Some(ListenAddress::Unix(receiver)) = &config.wanted_socket else {
            return Ok(None);
        };
        let socket = UnixDatagram::unbound()?;
        socket.set_nonblocking(true)?;
        Ok(Some(Self {
            socket,
            receiver: receiver.clone(),
            max_authors: config.max_authors,
        }))
    }

    pub fn notify_of(&self, filters: &[Filter]) {
        let Some(wanted) = wanted_by(filters, self.max_authors) else {
            return;
        };
        let datagram: Vec<u8> = wanted.into_iter().flatten().copied().collect();
        metrics::count_profile_notice(match self.socket.send_to(&datagram, &self.receiver) {
            Ok(_) => ProfileNotice::Sent,
            Err(_) => ProfileNotice::Dropped,
        });
    }
}

fn wanted_by(filters: &[Filter], max_authors: usize) -> Option<Vec<&Pubkey>> {
    let wanted: Vec<_> = filters.iter().filter_map(only_profiles_of).collect();
    let count: usize = wanted.iter().map(|authors| authors.len()).sum();
    (1..=max_authors)
        .contains(&count)
        .then(|| wanted.into_iter().flatten().collect())
}

fn only_profiles_of(filter: &Filter) -> Option<&[Pubkey]> {
    let Filter {
        ids: None,
        authors: Some(authors),
        kinds: Some(kinds),
        tags,
        since: None,
        until: None,
        limit,
        search: None,
    } = filter
    else {
        return None;
    };
    let asks_for_stored_profiles =
        !kinds.is_empty() && kinds.iter().all(|kind| *kind == KIND_PROFILE) && *limit != Some(0);
    (asks_for_stored_profiles && tags.is_empty()).then_some(authors)
}

#[cfg(test)]
mod tests {
    use sabotenic_proto::TagFilter;

    use super::*;

    const ALICE: Pubkey = [1; 32];
    const BOB: Pubkey = [2; 32];

    fn profiles_of(authors: &[Pubkey]) -> Filter {
        Filter {
            authors: Some(authors.to_vec()),
            kinds: Some(vec![0]),
            ..Filter::default()
        }
    }

    #[test]
    fn 公開鍵を指定してプロフィールだけを求めるフィルターを対象にする() {
        let one = profiles_of(&[ALICE]);
        assert_eq!(wanted_by(std::slice::from_ref(&one), 8), Some(vec![&ALICE]));
        let limited = Filter {
            limit: Some(1),
            ..profiles_of(&[ALICE, BOB])
        };
        assert_eq!(wanted_by(&[limited], 8), Some(vec![&ALICE, &BOB]));
    }

    #[test]
    fn ほかの条件があるフィルターは対象にしない() {
        let base = || profiles_of(&[ALICE]);
        let others = [
            Filter::default(),
            Filter {
                authors: None,
                ..base()
            },
            Filter {
                kinds: None,
                ..base()
            },
            Filter {
                kinds: Some(Vec::new()),
                ..base()
            },
            Filter {
                kinds: Some(vec![0, 3]),
                ..base()
            },
            Filter {
                kinds: Some(vec![1]),
                ..base()
            },
            Filter {
                ids: Some(vec![[3; 32]]),
                ..base()
            },
            Filter {
                tags: vec![TagFilter {
                    name: b'p',
                    values: vec![b"x".to_vec()],
                }],
                ..base()
            },
            Filter {
                since: Some(1),
                ..base()
            },
            Filter {
                until: Some(1),
                ..base()
            },
            Filter {
                limit: Some(0),
                ..base()
            },
            Filter {
                search: Some("a".to_owned()),
                ..base()
            },
        ];
        for other in others {
            assert_eq!(
                wanted_by(std::slice::from_ref(&other), 8),
                None,
                "{other:?}"
            );
            assert_eq!(wanted_by(&[other, base()], 8), Some(vec![&ALICE]));
        }
    }

    #[test]
    fn 公開鍵の合計が上限を超える要求と_公開鍵の無い要求は対象にしない() {
        let one = || profiles_of(&[ALICE]);
        assert_eq!(wanted_by(&[], 8), None);
        assert_eq!(wanted_by(&[profiles_of(&[])], 8), None);
        assert_eq!(
            wanted_by(&[one(), profiles_of(&[BOB])], 2),
            Some(vec![&ALICE, &BOB])
        );
        assert_eq!(wanted_by(&[one(), one(), one()], 2), None);
        assert_eq!(wanted_by(&[profiles_of(&[ALICE; 9])], 8), None);
    }
}
