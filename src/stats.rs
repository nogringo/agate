use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};

use crate::checks::{Checks, Verdict};
use crate::files;
use crate::journal::DAY;
use crate::usage::{MIN_PEOPLE, RelayUse, ServerUse, Usage};

const SHOWN: usize = 100;
const WEEK: u64 = 7 * DAY;

/// How many people on the list use what.
#[derive(Serialize)]
pub struct Stats {
    generated_at: Timestamp,
    people: usize,
    min_people: usize,
    /// A list that no one has is left out.
    relays: BTreeMap<RelayUse, Ranking>,
    blossom: BTreeMap<ServerUse, Ranking>,
    lightning: Ranking,
    nip05: Ranking,
}

#[derive(Debug, Default, PartialEq, Serialize)]
struct Ranking {
    /// Who names at least one.
    people: usize,
    names: usize,
    /// The names that a single person uses.
    alone: usize,
    #[serde(flatten)]
    tested: Tested,
    top: Vec<Row>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Row {
    name: String,
    people: usize,
    #[serde(flatten)]
    tested: Tested,
}

/// How many times someone names something that was tested, that works for them, and where
/// nothing answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
struct Tested {
    #[serde(skip_serializing_if = "is_zero")]
    tested: usize,
    #[serde(skip_serializing_if = "is_zero")]
    working: usize,
    #[serde(skip_serializing_if = "is_zero")]
    silent: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

impl Tested {
    fn add(&mut self, verdict: Option<Verdict>) {
        let known = verdict.filter(|verdict| *verdict != Verdict::Unclear);
        self.tested += usize::from(known.is_some());
        self.working += usize::from(known == Some(Verdict::Right));
        self.silent += usize::from(known == Some(Verdict::Gone));
    }
}

impl Ranking {
    /// `named` holds what each person names, once each, and whether it works for them.
    fn new(people: usize, named: impl Iterator<Item = (String, Option<Verdict>)>) -> Self {
        let mut names: BTreeMap<String, (usize, Tested)> = BTreeMap::new();
        let mut tested = Tested::default();
        for (name, verdict) in named {
            let (people, of_name) = names.entry(name).or_default();
            *people += 1;
            of_name.add(verdict);
            tested.add(verdict);
        }
        let alone = names.values().filter(|(people, _)| *people == 1).count();
        let count = names.len();
        let shared = names.into_iter().filter(|(_, (n, _))| *n >= MIN_PEOPLE);
        let rows = shared.map(|(name, (people, tested))| Row {
            name,
            people,
            tested,
        });
        let mut top: Vec<Row> = rows.collect();
        top.sort_by_key(|row| Reverse(row.people));
        top.truncate(SHOWN);
        Self {
            people,
            names: count,
            alone,
            tested,
            top,
        }
    }
}

impl Stats {
    pub async fn new(
        db: &NostrLmdb,
        people: &BTreeSet<PublicKey>,
        checks: &Checks,
    ) -> Result<Self> {
        let usage = Usage::load(db, people).await?;
        Ok(Self::of(&usage, people.len(), checks))
    }

    pub fn of(usage: &Usage, people: usize, checks: &Checks) -> Self {
        let relays = usage.relays.iter().map(|(what_for, named)| {
            let names = named.values().flatten();
            let names = names.map(|relay| (bare(relay), checks.relay(relay)));
            (*what_for, Ranking::new(named.len(), names))
        });
        let blossom = usage.servers.iter().map(|(what_for, named)| {
            let names = named.values().flatten();
            let names = names.map(|host| (host.clone(), checks.server(host)));
            (*what_for, Ranking::new(named.len(), names))
        });
        let lightning = usage.lightning.iter().map(|(key, address)| {
            let verdict = checks.lightning(key, address);
            (address.domain().to_owned(), verdict)
        });
        let nip05 = usage.nip05.iter().map(|(key, address)| {
            let verdict = checks.nip05(key, address);
            (address.domain().to_owned(), verdict)
        });
        Self {
            generated_at: Timestamp::now(),
            people,
            min_people: MIN_PEOPLE,
            relays: relays.collect(),
            blossom: blossom.collect(),
            lightning: Ranking::new(usage.lightning.len(), lightning),
            nip05: Ranking::new(usage.nip05.len(), nip05),
        }
    }

    /// Adds these stats to `history`, one JSON object per line, unless the last ones there are
    /// less than a week old. Relays do not keep what an event replaced, so the past cannot be
    /// counted later.
    pub fn record(&self, history: &Path) -> Result<bool> {
        #[derive(Deserialize)]
        struct Dated {
            generated_at: Timestamp,
        }
        let text = files::read(history)?.unwrap_or_default();
        let last = text.lines().rev();
        let last = last.filter_map(|line| serde_json::from_str::<Dated>(line).ok());
        let age = |last: Dated| {
            let (now, then) = (self.generated_at.as_secs(), last.generated_at.as_secs());
            now.saturating_sub(then)
        };
        if last.map(age).next().is_some_and(|age| age < WEEK) {
            return Ok(false);
        }
        let mut line = serde_json::to_vec(self)?;
        line.push(b'\n');
        // The end of the file may have been lost in a crash.
        if !text.is_empty() && !text.ends_with('\n') {
            line.insert(0, b'\n');
        }
        let mut options = OpenOptions::new();
        let mut file = options.create(true).append(true).open(history)?;
        file.write_all(&line)?;
        file.sync_data()?;
        Ok(true)
    }
}

/// The address of a relay as people write it. Every relay counted here is a `wss://` one.
fn bare(relay: &RelayUrl) -> String {
    let url = relay.as_str_without_trailing_slash();
    url.strip_prefix("wss://").unwrap_or(url).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_the_names_that_enough_people_use() {
        let named = [
            ("small.example", MIN_PEOPLE, Some(Verdict::Right)),
            ("large.example", MIN_PEOPLE + 2, Some(Verdict::Unclear)),
            ("rare.example", MIN_PEOPLE - 1, Some(Verdict::Gone)),
            ("own.example", 1, Some(Verdict::Wrong)),
        ];
        let named = named.into_iter();
        let named = named.flat_map(|(name, n, verdict)| vec![(name.to_owned(), verdict); n]);
        let ranking = Ranking::new(12, named);
        let rows: Vec<_> = ranking
            .top
            .iter()
            .map(|row| (row.name.as_str(), row.people, row.tested.working))
            .collect();
        assert_eq!(rows, [("large.example", 7, 0), ("small.example", 5, 5)]);
        assert_eq!((ranking.people, ranking.names, ranking.alone), (12, 4, 1));
        let Tested {
            tested,
            working,
            silent,
        } = ranking.tested;
        assert_eq!((tested, working, silent), (10, 5, 4));
    }

    #[test]
    fn counts_a_relay_once_per_person_whatever_the_slash() -> Result<()> {
        let mut usage = Usage::default();
        for _ in 0..MIN_PEOPLE {
            let relays = ["wss://a.example/", "wss://a.example", "wss://a.example/ann"];
            let relays = relays.map(RelayUrl::parse);
            let relays = relays.into_iter().collect::<Result<_, _>>()?;
            let named = usage.relays.entry(RelayUse::Search).or_default();
            named.insert(Keys::generate().public_key(), relays);
        }
        let stats = Stats::of(&usage, 9, &Checks::default());
        assert_eq!(stats.relays.len(), 1);
        let rows = stats.relays[&RelayUse::Search].top.iter();
        let rows: Vec<_> = rows.map(|row| (row.name.as_str(), row.people)).collect();
        assert_eq!(rows, [("a.example", 5), ("a.example/ann", 5)]);
        Ok(())
    }

    #[test]
    fn records_the_stats_once_a_week() -> Result<()> {
        let key = Keys::generate().public_key();
        let history = std::env::temp_dir().join(format!("agate-test-{key}.jsonl"));
        let on = |days: u64| Stats {
            generated_at: Timestamp::from_secs((100 + days) * DAY),
            ..Stats::of(&Usage::default(), 0, &Checks::default())
        };
        assert!(on(0).record(&history)?);
        assert!(!on(6).record(&history)?);

        // A line cut short by a crash does not swallow the next one.
        let mut file = OpenOptions::new().append(true).open(&history)?;
        file.write_all(b"{\"generated_at\":1,\"peo")?;
        assert!(on(7).record(&history)?);
        assert!(!on(8).record(&history)?);
        assert_eq!(std::fs::read_to_string(&history)?.lines().count(), 3);

        std::fs::remove_file(history)?;
        Ok(())
    }
}
