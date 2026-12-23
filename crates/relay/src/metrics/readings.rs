use std::sync::Arc;

use sabotenic_store::{Stats, Store};
use tokio::sync::mpsc;

use super::Metrics;
use super::counter::Totals;
use super::labels::MemoryUse;
use crate::flow::EventBudget;
use crate::memory::MemoryTotal;
use crate::query::QueryJob;
use crate::sync_memory::SyncMemory;

#[derive(Debug)]
pub struct Readings {
    pub metrics: Metrics,
    pub store: Store,
    pub queries: mpsc::WeakSender<QueryJob>,
    pub event_budget: EventBudget,
    pub send_memory: MemoryTotal,
    pub max_send_memory: usize,
    pub subscription_memory: MemoryTotal,
    pub max_subscription_memory: usize,
    pub sync_memory: Arc<SyncMemory>,
    pub max_sync_memory: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryGauge {
    pub of: MemoryUse,
    pub used: usize,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub totals: Totals,
    pub memory: [MemoryGauge; MemoryUse::COUNT],
    pub queries_waiting: usize,
    pub database: Option<Stats>,
}

impl Readings {
    pub fn read(&self) -> Snapshot {
        let database = self.store.stats();
        if let Err(error) = &database {
            tracing::warn!(%error, "cannot read the database usage for the metrics");
        }
        Snapshot {
            totals: self.metrics.totals(),
            memory: [
                MemoryGauge {
                    of: MemoryUse::Send,
                    used: self.send_memory.used(),
                    limit: self.max_send_memory,
                },
                MemoryGauge {
                    of: MemoryUse::SubscriptionsAndQueries,
                    used: self.subscription_memory.used(),
                    limit: self.max_subscription_memory,
                },
                MemoryGauge {
                    of: MemoryUse::WriteQueue,
                    used: self.event_budget.used(),
                    limit: self.event_budget.capacity(),
                },
                MemoryGauge {
                    of: MemoryUse::Syncs,
                    used: self.sync_memory.used(),
                    limit: self.max_sync_memory,
                },
            ],
            queries_waiting: self
                .queries
                .upgrade()
                .map_or(0, |queue| queue.max_capacity() - queue.capacity()),
            database: database.ok(),
        }
    }
}
