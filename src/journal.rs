use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};

use crate::files;

pub const DAY: u64 = 86_400;
pub const MONTH: u64 = 30 * DAY;

/// What was read about a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    /// All that there is to read about a key on the list.
    Visit,
    /// Its profile and its relays, for a key of the halo.
    Introduction,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    at: Timestamp,
    key: PublicKey,
    step: Step,
}

/// When each key was last read, one JSON object per line. It is written as the work goes, so
/// a sync that is cut short loses the keys it was reading and no other.
pub struct Journal {
    path: PathBuf,
    last: HashMap<(PublicKey, Step), Timestamp>,
}

impl Journal {
    pub fn load(path: &Path) -> Result<Self> {
        let text = files::read(path)?.unwrap_or_default();
        // A line cut short by a crash only means that its key is read again.
        let entries = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Entry>(line).ok());
        Ok(Self {
            path: path.to_owned(),
            last: entries.map(|e| ((e.key, e.step), e.at)).collect(),
        })
    }

    pub fn write(&mut self, keys: &[PublicKey], step: Step, at: Timestamp) -> Result<()> {
        let entries = keys.iter().map(|key| Entry {
            at,
            key: *key,
            step,
        });
        let lines = lines(entries)?;
        let mut options = OpenOptions::new();
        let mut file = options.create(true).append(true).open(&self.path)?;
        file.write_all(&lines)?;
        file.sync_data()?;
        self.last.extend(keys.iter().map(|key| ((*key, step), at)));
        Ok(())
    }

    /// Forgets the keys that `known` does not pick: the store drops what it held about them,
    /// so one that comes back has to be read again.
    pub fn keep(&mut self, known: impl Fn(&PublicKey) -> bool) -> Result<()> {
        let before = self.last.len();
        self.last.retain(|(key, _), _| known(key));
        match self.last.len() < before {
            true => self.tidy(),
            false => Ok(()),
        }
    }

    /// Drops the visits that a later one replaced, and the lines that cannot be read.
    pub fn tidy(&self) -> Result<()> {
        let entries = self.last.iter().map(|((key, step), at)| Entry {
            at: *at,
            key: *key,
            step: *step,
        });
        files::replace(&self.path, &lines(entries)?)
    }

    pub fn last(&self, key: &PublicKey, step: Step) -> Option<Timestamp> {
        self.last.get(&(*key, step)).copied()
    }

    /// Whether `step` was never done for `key`, or at least `every` seconds ago.
    pub fn due(&self, key: &PublicKey, step: Step, every: u64, now: Timestamp) -> bool {
        let age = |at: Timestamp| now.as_secs().saturating_sub(at.as_secs());
        self.last(key, step).is_none_or(|at| age(at) >= every)
    }
}

fn lines(entries: impl Iterator<Item = Entry>) -> Result<Vec<u8>> {
    let mut lines = Vec::new();
    for entry in entries {
        serde_json::to_writer(&mut lines, &entry)?;
        lines.push(b'\n');
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_the_last_visit_and_reads_again_a_key_that_came_back() -> Result<()> {
        let [ann, bob] = std::array::from_fn(|_| Keys::generate().public_key());
        let at = Timestamp::from_secs;
        let path = std::env::temp_dir().join(format!("agate-test-{ann}.jsonl"));
        let mut journal = Journal::load(&path)?;
        journal.write(&[ann, bob], Step::Visit, at(20))?;
        journal.write(&[ann], Step::Visit, at(DAY))?;

        // The end of the file was lost in a crash.
        let mut file = OpenOptions::new().append(true).open(&path)?;
        file.write_all(b"{\"at\":1,\"ke")?;
        let mut journal = Journal::load(&path)?;
        assert_eq!(journal.last(&ann, Step::Visit), Some(at(DAY)));
        assert!(!journal.due(&ann, Step::Visit, DAY, at(2 * DAY - 1)));
        assert!(journal.due(&ann, Step::Visit, DAY, at(2 * DAY)));
        assert!(journal.due(&ann, Step::Introduction, MONTH, at(0)));

        journal.keep(|key| *key == ann)?;
        for journal in [&journal, &Journal::load(&path)?] {
            assert_eq!(journal.last(&ann, Step::Visit), Some(at(DAY)));
            assert_eq!(journal.last(&bob, Step::Visit), None);
        }
        assert_eq!(std::fs::read_to_string(&path)?.lines().count(), 1);

        std::fs::remove_file(path)?;
        Ok(())
    }
}
