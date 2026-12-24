use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::store::scan;

/// Who reported each key.
#[derive(Default)]
pub struct Reporters(BTreeMap<PublicKey, BTreeSet<PublicKey>>);

impl Reporters {
    pub async fn load(db: &NostrLmdb) -> Result<Self> {
        let mut reporters = Self::default();
        let add = |report: Event| reporters.add(&report);
        scan(db, Filter::new().kind(Kind::Reporting), add).await?;
        Ok(reporters)
    }

    fn add(&mut self, report: &Event) {
        for key in reported(report) {
            self.0.entry(key).or_default().insert(report.pubkey);
        }
    }

    #[cfg(test)]
    pub fn from_reports(reports: &[Event]) -> Self {
        let mut reporters = Self::default();
        reports.iter().for_each(|report| reporters.add(report));
        reporters
    }

    /// Only counts the reporters that `counts` picks, and forgets the keys left without any.
    pub fn retain(&mut self, counts: impl Fn(&PublicKey) -> bool) {
        self.0.retain(|_, by| {
            by.retain(&counts);
            !by.is_empty()
        });
    }

    pub fn of(&self, key: &PublicKey) -> impl ExactSizeIterator<Item = &PublicKey> {
        static NOBODY: BTreeSet<PublicKey> = BTreeSet::new();
        self.0.get(key).unwrap_or(&NOBODY).iter()
    }
}

/// The keys that a report is about. No one reports themselves.
pub fn reported(report: &Event) -> BTreeSet<PublicKey> {
    let tags = report.tags.iter().filter(|tag| tag.kind() == "p");
    let keys = tags.filter_map(|tag| PublicKey::from_hex(tag.content()?).ok());
    keys.filter(|key| *key != report.pubkey).collect()
}
