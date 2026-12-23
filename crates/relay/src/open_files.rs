use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use crate::config::{Config, ListenAddress};
use crate::listen::REFUSALS_IN_PROGRESS_PER_LISTENER;

const FILES_PER_EVENT_LOOP: usize = 4;
const FILES_PER_LISTENER: usize = 1 + REFUSALS_IN_PROGRESS_PER_LISTENER;
const FILES_OF_THE_PROCESS: usize = 32;

pub fn raise_limit(config: &Config) {
    let workers = config.worker_count();
    let threads = match config.server.listen {
        ListenAddress::Tcp(_) => Threads {
            with_event_loop: workers,
            with_listener: workers,
        },
        ListenAddress::Unix(_) => Threads {
            with_event_loop: workers.saturating_add(1),
            with_listener: 1,
        },
    };
    let needed = files_needed(config.limits.max_connections, threads);
    if let Some(limit) = raise_soft_limit_to_hard_limit()
        && limit < needed
    {
        tracing::warn!(
            needed,
            limit,
            "file descriptor limit is too low to accept limits.max_connections connections"
        );
    }
}

#[derive(Debug, Clone, Copy)]
struct Threads {
    with_event_loop: usize,
    with_listener: usize,
}

fn files_needed(max_connections: usize, threads: Threads) -> u64 {
    let files = threads
        .with_event_loop
        .saturating_mul(FILES_PER_EVENT_LOOP)
        .saturating_add(threads.with_listener.saturating_mul(FILES_PER_LISTENER))
        .saturating_add(FILES_OF_THE_PROCESS)
        .saturating_add(max_connections);
    u64::try_from(files).unwrap_or(u64::MAX)
}

fn raise_soft_limit_to_hard_limit() -> Option<u64> {
    let before = getrlimit(Resource::Nofile);
    let raised = Rlimit {
        current: before.maximum,
        maximum: before.maximum,
    };
    match setrlimit(Resource::Nofile, raised) {
        Ok(()) => raised.current,
        Err(error) => {
            tracing::warn!(%error, "cannot raise the file descriptor limit");
            before.current
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 必要な数は_接続の上限に_スレッドごとの分と全体の分を足した数になる() {
        let needed = |max_connections, with_event_loop, with_listener| {
            let threads = Threads {
                with_event_loop,
                with_listener,
            };
            files_needed(max_connections, threads)
        };
        assert_eq!(needed(1, 1, 1), 1 + 21 + 32);
        assert_eq!(needed(1000, 1, 1), 1000 + 21 + 32);
        assert_eq!(needed(1000, 4, 4), 1000 + 4 * 21 + 32);
        assert_eq!(needed(1000, 5, 1), 1000 + 5 * 4 + 17 + 32);
        assert_eq!(needed(usize::MAX, 1024, 1024), u64::MAX);
    }

    #[test]
    fn 引き上げたあとは_ソフトの上限がハードの上限と同じになる() {
        let limit = raise_soft_limit_to_hard_limit();
        let after = getrlimit(Resource::Nofile);
        assert_eq!((after.current, after.maximum), (limit, limit));
    }
}
