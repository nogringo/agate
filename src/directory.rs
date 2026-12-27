use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};

use crate::files;
use crate::lists::{Lists, Place};
use crate::store;

const FILE: &str = "directory.json";
const MAX_NAME_CHARS: usize = 100;

/// Who the relay answers about, and by which names to find them. A sync writes it, since
/// finding out takes seconds and most of the memory of a small server.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Directory {
    /// Everyone that Agate knows. Those taken out of the halo are only there for the assertions.
    people: BTreeMap<PublicKey, Person>,
    reporters: BTreeSet<PublicKey>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Person {
    /// The names and the NIP-05 address, in lowercase.
    names: Vec<String>,
    standing: Standing,
    /// When the standing last changed.
    since: Timestamp,
}

/// What Agate says of someone.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Standing {
    pub place: Place,
    /// How many people on the list follow them.
    pub followers: usize,
    /// How many people on the list reported them.
    pub reporters: usize,
}

impl Person {
    /// Whether they are on the list or in its halo.
    fn is_in(&self) -> bool {
        self.standing.place != Place::TakenOut
    }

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
    /// Whoever stands as in `last`, the directory of the last sync, keeps the date they had there.
    pub async fn new(db: &NostrLmdb, lists: &Lists<'_>, last: &Self) -> Result<Self> {
        let now = Timestamp::now();
        let mut people = BTreeMap::new();
        let places: Vec<(PublicKey, Place)> = lists.places().collect();
        for places in places.chunks(store::PROFILES_AT_ONCE) {
            let keys: Vec<PublicKey> = places.iter().map(|(key, _)| *key).collect();
            let profiles = store::profiles(db, &keys).await?;
            people.extend(places.iter().map(|(key, place)| {
                let standing = Standing {
                    place: *place,
                    followers: lists.followers(key).len(),
                    reporters: lists.reporters(key).len(),
                };
                let same = last
                    .people
                    .get(key)
                    .filter(|last| last.standing == standing);
                let person = Person {
                    names: profiles.get(key).map(names).unwrap_or_default(),
                    standing,
                    since: same.map_or(now, |last| last.since),
                };
                (*key, person)
            }));
        }
        let reporters = lists.listed.keys.iter().filter(|key| lists.reports(key));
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

    /// The store holds more than the relay serves: the profiles of the moderators and of those
    /// taken out of the halo, and the reports that are ignored.
    pub fn vouches(&self, event: &Event) -> bool {
        match event.kind {
            Kind::Reporting => self.reporters.contains(&event.pubkey),
            _ => self.people.get(&event.pubkey).is_some_and(Person::is_in),
        }
    }

    /// What Agate says of `key`, and since when. Nothing when it does not know it.
    pub fn standing(&self, key: &PublicKey) -> Option<(Standing, Timestamp)> {
        let person = self.people.get(key)?;
        Some((person.standing, person.since))
    }

    /// The people whose names match, the best match first, then the most followed.
    pub fn search(&self, query: &str) -> Vec<PublicKey> {
        let query = query.to_lowercase();
        // NIP-50: a relay ignores the `key:value` extensions that it does not support.
        let words = query.split_whitespace().filter(|word| !word.contains(':'));
        let words: Vec<&str> = words.collect();
        let phrase = words.join(" ");

        let people = self.people.iter().filter(|(_, person)| person.is_in());
        let found = people.filter_map(|(key, person)| {
            let rank = person.rank(&phrase, &words)?;
            let followers = Reverse(person.standing.followers);
            (!person.names.is_empty()).then_some((rank, followers, *key))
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
    use crate::follows::Followers;
    use crate::lists::tests::{following, listing, rules};
    use crate::reporters::Reporters;

    #[test]
    fn finds_the_exact_name_first_then_the_most_followed() {
        let [jack, mallers, copy, sparrow, hijack, quiet, reported] =
            std::array::from_fn(|_| Keys::generate().public_key());
        let placed = |place, key: PublicKey, profile: Metadata, followers| {
            let standing = Standing {
                place,
                followers,
                reporters: 0,
            };
            let person = Person {
                names: names(&profile),
                standing,
                since: Timestamp::now(),
            };
            (key, person)
        };
        let known = |key, profile, followers| placed(Place::Halo, key, profile, followers);
        let named = |name: &str| Metadata::new().name(name);
        let directory = Directory {
            people: BTreeMap::from([
                known(jack, named("jack").display_name("Jack"), 30),
                known(mallers, named("Jack Mallers").nip05("_@strike.me"), 40),
                known(copy, named("JACK"), 2),
                known(sparrow, named("Captain Jack"), 50),
                known(hijack, named("hijack"), 60),
                known(quiet, Metadata::new(), 70),
                placed(Place::TakenOut, reported, named("jack"), 80),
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

    #[tokio::test]
    async fn dates_a_standing_from_its_last_change() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [ann, bob, steady, gaining] = std::array::from_fn(|_| Keys::generate());
        let (listed, rules) = (listing(&[&ann, &bob]), rules(1));
        let read = async |follows: &[Event], last: &Directory| {
            let followers = Followers::from_lists(follows);
            let lists = Lists::new(&listed, followers, Reporters::default(), &rules);
            Directory::new(&db, &lists, last).await
        };

        let anns = following(&ann, &[&steady, &gaining])?;
        let mut last = read(std::slice::from_ref(&anns), &Directory::default()).await?;
        let before = Timestamp::from_secs(1_000);
        last.people
            .values_mut()
            .for_each(|person| person.since = before);

        let next = read(&[anns, following(&bob, &[&gaining])?], &last).await?;
        let since = |keys: &Keys| next.standing(&keys.public_key()).map(|(_, since)| since);
        assert_eq!(since(&steady), Some(before));
        assert!(since(&gaining).is_some_and(|since| since > before));
        assert_eq!(since(&Keys::generate()), None);

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
