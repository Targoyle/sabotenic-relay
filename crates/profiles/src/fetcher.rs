use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rustls::ClientConfig;
use sabotenic_proto::Pubkey;

use crate::config::{Config, SourceUrl};
use crate::excerpt::excerpt;
use crate::planner::Outcome;
use crate::relay::{Delivery, RelayClient};
use crate::source::SourceClient;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub found: usize,
    pub missing: usize,
    pub failed: usize,
    pub stored: usize,
    pub duplicate: usize,
    pub outdated: usize,
    pub refused: usize,
    pub undelivered: usize,
    pub failed_sources: usize,
}

#[derive(Debug, Default)]
pub struct Report {
    pub counts: Counts,
    deliveries: HashMap<Pubkey, Delivery>,
}

impl Report {
    pub fn outcome_of(&self, pubkey: &Pubkey) -> Outcome {
        match self.deliveries.get(pubkey) {
            Some(Delivery::Undelivered) => Outcome::Failed,
            Some(_) => Outcome::Found,
            None if self.counts.failed_sources > 0 => Outcome::Failed,
            None => Outcome::Missing,
        }
    }

    fn add(&mut self, pubkey: Pubkey, delivery: Delivery) {
        let counts = &mut self.counts;
        let count = match delivery {
            Delivery::Stored => &mut counts.stored,
            Delivery::Duplicate => &mut counts.duplicate,
            Delivery::Outdated => &mut counts.outdated,
            Delivery::Refused => &mut counts.refused,
            Delivery::Undelivered => &mut counts.undelivered,
        };
        *count = count.saturating_add(1);
        self.deliveries.insert(pubkey, delivery);
    }

    fn count_outcomes(&mut self, authors: &[Pubkey]) {
        for author in authors {
            let count = match self.outcome_of(author) {
                Outcome::Found => &mut self.counts.found,
                Outcome::Missing => &mut self.counts.missing,
                Outcome::Failed => &mut self.counts.failed,
            };
            *count = count.saturating_add(1);
        }
    }
}

#[derive(Debug)]
pub struct Fetcher {
    sources: Vec<SourceUrl>,
    client: SourceClient,
    relay: RelayClient,
}

impl Fetcher {
    pub fn new(config: &Config, tls: Arc<ClientConfig>) -> Self {
        let timeout = Duration::from_secs(config.limits.request_timeout_secs);
        let sources = config.sources.iter().map(|source| source.url.clone());
        Self {
            sources: sources.collect(),
            client: SourceClient::new(tls, timeout, config.limits.max_message_bytes),
            relay: RelayClient::new(config.relay.clone(), timeout),
        }
    }

    pub fn fetch(&mut self, authors: &[Pubkey]) -> Report {
        let mut report = Report::default();
        let mut remaining = authors.to_vec();
        for (number, source) in (1..).zip(&self.sources) {
            if remaining.is_empty() {
                break;
            }
            let answer = self.client.ask(source, &remaining);
            if let Err(error) = answer.result {
                report.counts.failed_sources = report.counts.failed_sources.saturating_add(1);
                let error = excerpt(error);
                tracing::debug!(number, %source, %error, "a source did not answer completely");
            }
            for (pubkey, delivery) in self.relay.deliver(&answer.profiles) {
                report.add(pubkey, delivery);
            }
            remaining.retain(|author| !report.deliveries.contains_key(author));
        }
        report.count_outcomes(authors);
        report
    }
}
