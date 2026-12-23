use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};

pub fn pin_current_thread(worker: usize) {
    let pinned = sched_getaffinity(None).and_then(|allowed| {
        let Some(cpu) = pick_cpu(&allowed, worker) else {
            return Ok(());
        };
        let mut only = CpuSet::new();
        only.set(cpu);
        sched_setaffinity(None, &only)
    });
    if let Err(error) = pinned {
        tracing::warn!(%error, worker, "cannot pin the worker to a core");
    }
}

fn pick_cpu(allowed: &CpuSet, worker: usize) -> Option<usize> {
    let cpus: Vec<usize> = (0..CpuSet::MAX_CPU)
        .filter(|cpu| allowed.is_set(*cpu))
        .collect();
    cpus.get(worker.checked_rem(cpus.len())?).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 利用可能なコアを順に割り当て_末尾で先頭に折り返す() {
        let mut allowed = CpuSet::new();
        for cpu in [1, 4, 6] {
            allowed.set(cpu);
        }
        let picked: Vec<_> = (0..4).map(|worker| pick_cpu(&allowed, worker)).collect();
        assert_eq!(picked, [Some(1), Some(4), Some(6), Some(1)]);
        assert_eq!(pick_cpu(&CpuSet::new(), 0), None);
    }

    #[test]
    fn 固定したスレッドは_1_つのコアだけを使う() {
        std::thread::spawn(|| {
            pin_current_thread(0);
            assert_eq!(sched_getaffinity(None).unwrap().count(), 1);
        })
        .join()
        .unwrap();
    }
}
