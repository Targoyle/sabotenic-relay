use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use crate::config::Config;
use crate::listen::REFUSALS_IN_PROGRESS_PER_LISTENER;

const LISTENERS_PER_WORKER: usize = 1;
const EVENT_LOOP_FILES_PER_WORKER: usize = 4;
const FILES_PER_WORKER: usize =
    LISTENERS_PER_WORKER + EVENT_LOOP_FILES_PER_WORKER + REFUSALS_IN_PROGRESS_PER_LISTENER;
const FILES_OF_THE_PROCESS: usize = 32;

pub fn raise_limit(config: &Config) {
    let needed = files_needed(config.limits.max_connections, config.worker_count());
    if let Some(limit) = raise_soft_limit_to_hard_limit()
        && limit < needed
    {
        tracing::warn!(
            needed,
            limit,
            "ファイル記述子の上限が足りず、limits.max_connections まで接続を受けられない"
        );
    }
}

fn files_needed(max_connections: usize, workers: usize) -> u64 {
    let files = workers
        .saturating_mul(FILES_PER_WORKER)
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
            tracing::warn!(%error, "ファイル記述子の上限を引き上げられない");
            before.current
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 必要な数は_接続の上限に_ワーカーごとの分と全体の分を足した数になる() {
        assert_eq!(files_needed(1, 1), 1 + 21 + 32);
        assert_eq!(files_needed(1000, 1), 1000 + 21 + 32);
        assert_eq!(files_needed(1000, 4), 1000 + 4 * 21 + 32);
        assert_eq!(files_needed(usize::MAX, 1024), u64::MAX);
    }

    #[test]
    fn 引き上げたあとは_ソフトの上限がハードの上限と同じになる() {
        let limit = raise_soft_limit_to_hard_limit();
        let after = getrlimit(Resource::Nofile);
        assert_eq!((after.current, after.maximum), (limit, limit));
    }
}
