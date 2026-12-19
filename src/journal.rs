use std::collections::{BTreeSet, HashMap};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};

use crate::files;

pub const DAY: u64 = 86_400;
pub const WEEK: u64 = 7 * DAY;
pub const MONTH: u64 = 30 * DAY;

/// What was read about a key, or what became of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    /// Its relay list and its profile, for a key that the store keeps them of.
    Introduction,
    /// Who it follows.
    Follows,
    /// What it did since the last time.
    Activity,
    /// All that it ever did.
    History,
    /// Its works, and what the network did with them.
    Works,
    /// It became part of the network, or stopped being part of it.
    Joined,
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub at: Timestamp,
    pub key: PublicKey,
    pub step: Step,
    /// How many works there were.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub found: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// What was done about each key and when, one JSON object per line. It is written as the
/// work goes, so a sync that is cut short loses the keys it was reading and no other.
pub struct Journal {
    path: PathBuf,
    entries: Vec<Entry>,
    /// Where the last entry of each step is, per key that did not leave the network since.
    last: HashMap<(PublicKey, Step), usize>,
}

impl Journal {
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        let mut journal = Self {
            path: path.to_owned(),
            entries: Vec::new(),
            last: HashMap::new(),
        };
        // A line cut short by a crash only means that its key is read again.
        for entry in text.lines().filter_map(|l| serde_json::from_str(l).ok()) {
            journal.add(entry);
        }
        Ok(journal)
    }

    fn add(&mut self, entry: Entry) {
        if entry.step == Step::Left {
            // The store drops what a key that left did, so all of it has to be read again.
            self.last.retain(|(key, _), _| *key != entry.key);
        }
        self.last
            .insert((entry.key, entry.step), self.entries.len());
        self.entries.push(entry);
    }

    pub fn write(&mut self, entries: Vec<Entry>) -> Result<()> {
        let mut lines = String::new();
        for entry in &entries {
            lines.push_str(&serde_json::to_string(entry)?);
            lines.push('\n');
        }
        let mut options = OpenOptions::new();
        let mut file = options.create(true).append(true).open(&self.path)?;
        file.write_all(lines.as_bytes())?;
        file.sync_data()?;
        entries.into_iter().for_each(|entry| self.add(entry));
        Ok(())
    }

    /// Forgets the visits older than a month that a later one replaced, and the lines that
    /// cannot be read.
    pub fn tidy(&mut self, now: Timestamp) -> Result<()> {
        let current: BTreeSet<usize> = self.last.values().copied().collect();
        let keep = |(i, entry): &(usize, &Entry)| {
            let moved = matches!(entry.step, Step::Joined | Step::Left);
            moved || current.contains(i) || age(entry.at, now) < MONTH
        };
        let kept: Vec<Entry> = self
            .entries
            .iter()
            .enumerate()
            .filter(keep)
            .map(|(_, e)| *e)
            .collect();
        let mut lines = Vec::new();
        for entry in &kept {
            serde_json::to_writer(&mut lines, entry)?;
            lines.push(b'\n');
        }
        files::replace(&self.path, &lines)?;
        (self.entries, self.last) = (Vec::new(), HashMap::new());
        kept.into_iter().for_each(|entry| self.add(entry));
        Ok(())
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn last(&self, key: &PublicKey, step: Step) -> Option<&Entry> {
        self.last.get(&(*key, step)).map(|at| &self.entries[*at])
    }

    /// Whether `step` was never done for `key`, or at least `every` seconds ago.
    pub fn due(&self, key: &PublicKey, step: Step, every: u64, now: Timestamp) -> bool {
        self.last(key, step)
            .is_none_or(|last| age(last.at, now) >= every)
    }

    /// How many keys the network held each time it changed, the oldest first. Past `most`
    /// points, only the last change of each stretch of time is kept.
    pub fn growth(&self, most: u64) -> Vec<(Timestamp, usize)> {
        let mut network = BTreeSet::new();
        let mut growth: Vec<(Timestamp, usize)> = Vec::new();
        for entry in &self.entries {
            match entry.step {
                Step::Joined => network.insert(entry.key),
                Step::Left => network.remove(&entry.key),
                _ => continue,
            };
            growth.push((entry.at, network.len()));
        }
        let (Some((first, _)), Some((last, _))) = (growth.first(), growth.last()) else {
            return growth;
        };
        let stretch = age(*first, *last) / most + 1;
        let place = |(at, _): &(Timestamp, usize)| age(*first, *at) / stretch;
        growth
            .chunk_by(|a, b| place(a) == place(b))
            .filter_map(|changes| changes.last().copied())
            .collect()
    }

    /// Writes down who joined the network and who left it since the last time.
    pub fn follow(&mut self, network: &BTreeSet<PublicKey>, now: Timestamp) -> Result<()> {
        let known: BTreeSet<PublicKey> = self
            .last
            .keys()
            .filter(|(_, step)| *step == Step::Joined)
            .map(|(key, _)| *key)
            .collect();
        let moved = |keys: &BTreeSet<PublicKey>, others, step| {
            let entry = |key: &PublicKey| Entry {
                at: now,
                key: *key,
                step,
                found: 0,
            };
            keys.difference(others).map(entry).collect::<Vec<_>>()
        };
        let left = moved(&known, network, Step::Left);
        let joined = moved(network, &known, Step::Joined);
        if left.is_empty() && joined.is_empty() {
            return Ok(());
        }
        self.write([left, joined].concat())
    }
}

fn age(at: Timestamp, now: Timestamp) -> u64 {
    now.as_secs().saturating_sub(at.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Timestamp {
        Timestamp::from_secs(seconds)
    }

    fn entry(key: PublicKey, step: Step, seconds: u64) -> Entry {
        Entry {
            at: at(seconds),
            key,
            step,
            found: 0,
        }
    }

    #[test]
    fn tells_how_the_network_grew() -> Result<()> {
        let [ann, bob, cat] = std::array::from_fn(|_| Keys::generate().public_key());
        let path = std::env::temp_dir().join(format!("agate-test-{ann}.jsonl"));
        let mut journal = Journal::load(&path)?;
        assert!(journal.growth(10).is_empty());

        journal.follow(&BTreeSet::from([ann, bob]), at(10))?;
        journal.write(vec![entry(ann, Step::Activity, 15)])?;
        journal.follow(&BTreeSet::from([ann, cat]), at(20))?;
        journal.follow(&BTreeSet::from([ann, bob, cat]), at(110))?;
        journal.tidy(at(2 * MONTH))?;
        assert_eq!(
            journal.growth(100),
            [(at(10), 2), (at(20), 2), (at(110), 3)]
        );
        assert_eq!(journal.growth(2), [(at(20), 2), (at(110), 3)]);

        std::fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn remembers_the_last_visit_and_reads_again_a_key_that_came_back() -> Result<()> {
        let [ann, bob] = std::array::from_fn(|_| Keys::generate().public_key());
        let path = std::env::temp_dir().join(format!("agate-test-{ann}.jsonl"));
        let mut journal = Journal::load(&path)?;
        journal.follow(&BTreeSet::from([ann]), at(10))?;
        journal.write(vec![
            entry(ann, Step::Works, 20),
            entry(ann, Step::Works, DAY),
        ])?;

        // The end of the file was lost in a crash.
        let mut file = OpenOptions::new().append(true).open(&path)?;
        file.write_all(b"{\"at\":1,\"ke")?;
        let mut journal = Journal::load(&path)?;
        assert_eq!(journal.last(&ann, Step::Works).unwrap().at, at(DAY));
        assert!(!journal.due(&ann, Step::Works, DAY, at(2 * DAY - 1)));
        assert!(journal.due(&ann, Step::Works, DAY, at(2 * DAY)));
        assert!(journal.due(&bob, Step::Works, DAY, at(0)));

        journal.tidy(at(20 + MONTH))?;
        let steps: Vec<(Step, u64)> = Journal::load(&path)?
            .entries()
            .iter()
            .map(|entry| (entry.step, entry.at.as_secs()))
            .collect();
        assert_eq!(steps, [(Step::Joined, 10), (Step::Works, DAY)]);

        journal.follow(&BTreeSet::from([bob]), at(3 * DAY))?;
        assert!(journal.last(&ann, Step::Works).is_none());
        let before = journal.entries().len();
        journal.follow(&BTreeSet::from([bob]), at(4 * DAY))?;
        assert_eq!(journal.entries().len(), before);

        std::fs::remove_file(path)?;
        Ok(())
    }
}
