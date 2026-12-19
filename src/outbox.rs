use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::store::scan;

/// How many of a key's relays have to answer before the others are left alone.
const RELAYS_PER_KEY: usize = 3;
/// NIP-65 asks for 2 to 4 relays per marker: what follows in a longer list is not read.
const LISTED_RELAYS: usize = 10;

/// NIP-65: where each key writes its own events, and where it reads what others address to it.
#[derive(Default)]
pub struct RelayLists {
    pub write: HashMap<PublicKey, Vec<RelayUrl>>,
    pub read: HashMap<PublicKey, Vec<RelayUrl>>,
}

impl RelayLists {
    pub async fn load(db: &NostrLmdb, keys: &[PublicKey]) -> Result<Self> {
        let mut lists = Self::default();
        let relay_lists = Filter::new().kind(Kind::RelayList).authors(keys.to_vec());
        scan(db, relay_lists, |list| lists.add(&list)).await?;
        Ok(lists)
    }

    fn add(&mut self, list: &Event) {
        let (mut write, mut read) = (Vec::new(), Vec::new());
        for (relay, marker) in nip65::extract_relay_list(list) {
            if !relay.scheme().is_secure() || relay.is_onion() || relay.is_local_addr() {
                continue;
            }
            if marker != Some(RelayMetadata::Read) && !write.contains(&relay) {
                write.push(relay.clone());
            }
            if marker != Some(RelayMetadata::Write) && !read.contains(&relay) {
                read.push(relay);
            }
        }
        write.truncate(LISTED_RELAYS);
        read.truncate(LISTED_RELAYS);
        self.write.insert(list.pubkey, write);
        self.read.insert(list.pubkey, read);
    }
}

/// Which relays to ask about which keys.
pub struct Plan {
    /// The relays shared by the most keys come first.
    pub relays: Vec<(RelayUrl, Vec<PublicKey>)>,
    answered: HashMap<PublicKey, usize>,
}

impl Plan {
    /// `asked` are the relays that were asked about every key already.
    pub fn new<'a>(
        lists: &HashMap<PublicKey, Vec<RelayUrl>>,
        keys: impl IntoIterator<Item = &'a PublicKey>,
        asked: &[RelayUrl],
    ) -> Self {
        let mut by_relay: BTreeMap<&RelayUrl, Vec<PublicKey>> = BTreeMap::new();
        let mut answered: HashMap<PublicKey, usize> = HashMap::new();
        for key in keys {
            for relay in lists.get(key).into_iter().flatten() {
                if asked.contains(relay) {
                    *answered.entry(*key).or_default() += 1;
                } else {
                    by_relay.entry(relay).or_default().push(*key);
                }
            }
        }
        let mut relays: Vec<_> = by_relay
            .into_iter()
            .map(|(relay, keys)| (relay.clone(), keys))
            .collect();
        relays.sort_by_key(|(_, keys)| Reverse(keys.len()));
        Self { relays, answered }
    }

    /// The keys that too few relays answered about so far.
    pub fn pending(&self, keys: &[PublicKey]) -> Vec<PublicKey> {
        let answered = |key: &PublicKey| self.answered.get(key).copied().unwrap_or(0);
        keys.iter()
            .filter(|key| answered(key) < RELAYS_PER_KEY)
            .copied()
            .collect()
    }

    pub fn answered(&mut self, keys: &[PublicKey]) {
        for key in keys {
            *self.answered.entry(*key).or_default() += 1;
        }
    }

    /// Whether one relay of the key at least answered about it.
    pub fn reached(&self, key: &PublicKey) -> bool {
        self.answered.contains_key(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(relay: &str) -> RelayUrl {
        RelayUrl::parse(relay).unwrap()
    }

    fn relay_list(keys: &Keys, relays: &[&[&str]]) -> Result<Event> {
        let tags = relays
            .iter()
            .map(|relay| Tag::parse([&["r"], *relay].concat()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(EventBuilder::new(Kind::RelayList, "")
            .tags(tags)
            .finalize(keys)?)
    }

    #[test]
    fn splits_a_relay_list_by_marker_and_drops_what_cannot_be_reached() -> Result<()> {
        let keys = Keys::generate();
        let list = relay_list(
            &keys,
            &[
                &["wss://both.example"],
                &["wss://write.example", "write"],
                &["wss://read.example", "read"],
                &["wss://both.example/"],
                &["ws://plain.example"],
                &["wss://hidden.onion"],
                &["wss://192.168.1.10"],
            ],
        )?;

        let mut lists = RelayLists::default();
        lists.add(&list);
        let key = keys.public_key();
        assert_eq!(
            lists.write[&key],
            [url("wss://both.example"), url("wss://write.example")]
        );
        assert_eq!(
            lists.read[&key],
            [url("wss://both.example"), url("wss://read.example")]
        );
        Ok(())
    }

    #[test]
    fn asks_the_most_shared_relays_first_until_enough_answered() {
        let [ann, bob, carl] = std::array::from_fn(|_| Keys::generate().public_key());
        let (seed, shared) = (url("wss://seed.example"), url("wss://shared.example"));
        let relays = |names: &[&str]| names.iter().map(|name| url(name)).collect::<Vec<_>>();
        let lists = HashMap::from([
            (
                ann,
                relays(&[
                    "wss://seed.example",
                    "wss://ann.example",
                    "wss://shared.example",
                ]),
            ),
            (
                bob,
                relays(&[
                    "wss://shared.example",
                    "wss://b1.example",
                    "wss://b2.example",
                    "wss://b3.example",
                ]),
            ),
        ]);

        let mut plan = Plan::new(&lists, [&ann, &bob, &carl], &[seed]);
        let order: Vec<&RelayUrl> = plan.relays.iter().map(|(relay, _)| relay).collect();
        assert_eq!(order[0], &shared);
        assert_eq!(order.len(), 5);
        assert_eq!(plan.relays[0].1, [ann, bob]);

        // The seed relay counts for ann, who lists it.
        plan.answered(&[ann, bob]);
        plan.answered(&[ann, bob]);
        assert_eq!(plan.pending(&[ann, bob]), [bob]);
        plan.answered(&[bob]);
        assert!(plan.pending(&[ann, bob]).is_empty());
        assert!(plan.reached(&ann) && plan.reached(&bob) && !plan.reached(&carl));
    }
}
