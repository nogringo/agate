use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};

use crate::files;
use crate::list::List;
use crate::site::Lists;
use crate::store;

const FILE: &str = "directory.json";
const MAX_NAME_CHARS: usize = 100;

/// Who the relay answers about, and by which names to find them. A sync writes it, since
/// finding out takes seconds and most of the memory of a small server.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Directory {
    /// The keys of the network and the people around the lists.
    people: BTreeMap<PublicKey, Person>,
    reporters: BTreeSet<PublicKey>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Person {
    /// The names and the NIP-05 address, in lowercase.
    names: Vec<String>,
    followers: usize,
}

impl Person {
    /// How well the names match a search, the lowest first.
    fn rank(&self, phrase: &str, words: &[&str]) -> Option<u8> {
        let names = || self.names.iter().map(String::as_str);
        let every_word = |fits: fn(&str, &str) -> bool| {
            let mut words = words.iter();
            words.all(|word| names().any(|name| fits(name, word)))
        };
        if names().any(|name| name == phrase) {
            Some(0)
        } else if names().any(|name| name.starts_with(phrase)) {
            Some(1)
        } else if every_word(|name, word| name.split_whitespace().any(|n| n.starts_with(word))) {
            Some(2)
        } else {
            every_word(|name, word| name.contains(word)).then_some(3)
        }
    }
}

impl Directory {
    pub async fn new(db: &NostrLmdb, lists: &Lists<'_>) -> Result<Self> {
        let queue = lists.queue;
        let counts = |by: &PublicKey| lists.network.hears(by) || queue.engagers.contains(by);
        let followers = lists.followers.count(counts, 1);

        let mut people = BTreeMap::new();
        let keys: Vec<PublicKey> = queue.members.union(&queue.around).copied().collect();
        for keys in keys.chunks(store::PROFILES_AT_ONCE) {
            let profiles = store::profiles(db, keys).await?;
            people.extend(keys.iter().map(|key| {
                let person = Person {
                    names: profiles.get(key).map(names).unwrap_or_default(),
                    followers: followers.get(key).copied().unwrap_or_default(),
                };
                (*key, person)
            }));
        }

        let reports = lists.indexes.iter().filter(|i| i.list == List::Reporters);
        let reporters = reports.flat_map(|index| index.authors.keys());
        Ok(Self {
            people,
            reporters: reporters.copied().collect(),
        })
    }

    /// `store` is the folder of the event store.
    pub fn load(store: &Path) -> Result<Self> {
        let path = store.join(FILE);
        let json = std::fs::read(&path).with_context(|| {
            format!("cannot read {}, which `agate sync` writes", path.display())
        })?;
        serde_json::from_slice(&json).with_context(|| format!("{} is damaged", path.display()))
    }

    pub fn save(&self, store: &Path) -> Result<()> {
        files::replace(&store.join(FILE), &serde_json::to_vec(self)?)
    }

    /// Changes each time a sync saves the directory.
    pub fn version(store: &Path) -> Option<std::time::SystemTime> {
        std::fs::metadata(store.join(FILE)).ok()?.modified().ok()
    }

    /// The store holds more than the relay serves: the profiles of authors that too few keys
    /// engaged with, and the reports of keys taken off the reporters.
    pub fn vouches(&self, event: &Event) -> bool {
        match event.kind {
            Kind::Reporting => self.reporters.contains(&event.pubkey),
            _ => self.people.contains_key(&event.pubkey),
        }
    }

    /// The people whose names match, the best match first, then the most followed.
    pub fn search(&self, query: &str) -> Vec<PublicKey> {
        let query = query.to_lowercase();
        // NIP-50: a relay ignores the `key:value` extensions that it does not support.
        let words = query.split_whitespace().filter(|word| !word.contains(':'));
        let words: Vec<&str> = words.collect();
        let phrase = words.join(" ");

        let found = self.people.iter().filter_map(|(key, person)| {
            let rank = person.rank(&phrase, &words)?;
            (!person.names.is_empty()).then_some((rank, Reverse(person.followers), *key))
        });
        let mut found: Vec<_> = found.collect();
        found.sort_unstable();
        found.into_iter().map(|(_, _, key)| key).collect()
    }
}

fn names(profile: &Metadata) -> Vec<String> {
    let address = profile.nip05.as_deref();
    let address = address.map(|address| address.strip_prefix("_@").unwrap_or(address));
    let names = [
        profile.display_name.as_deref(),
        profile.name.as_deref(),
        address,
    ];
    let names: BTreeSet<String> = names
        .into_iter()
        .flatten()
        .map(|name| name.trim().chars().take(MAX_NAME_CHARS).collect::<String>())
        .map(|name| name.to_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    names.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_exact_name_first_then_the_most_followed() {
        let [jack, mallers, copy, sparrow, hijack, quiet] =
            std::array::from_fn(|_| Keys::generate().public_key());
        let known = |key: PublicKey, profile: Metadata, followers| {
            let names = names(&profile);
            (key, Person { names, followers })
        };
        let named = |name: &str| Metadata::new().name(name);
        let directory = Directory {
            people: BTreeMap::from([
                known(jack, named("jack").display_name("Jack"), 30),
                known(mallers, named("Jack Mallers").nip05("_@strike.me"), 40),
                known(copy, named("JACK"), 2),
                known(sparrow, named("Captain Jack"), 50),
                known(hijack, named("hijack"), 60),
                known(quiet, Metadata::new(), 70),
            ]),
            reporters: BTreeSet::new(),
        };

        let found = [jack, copy, mallers, sparrow, hijack];
        assert_eq!(directory.search("Jack"), found);
        assert_eq!(directory.search("jack language:en"), found);
        assert_eq!(directory.search("mallers jack"), [mallers]);
        assert_eq!(directory.search("strike.me"), [mallers]);
        assert!(directory.search("jack dorsey").is_empty());
        assert_eq!(directory.search("").len(), 5);
    }
}
