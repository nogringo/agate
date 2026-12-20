use std::collections::{BTreeMap, BTreeSet};

use nostr_sdk::prelude::*;

use crate::allowlist::Allowlist;
use crate::exclusions::Exclusions;
use crate::follows::{Follower, Followers};

/// What is decided by hand on this side.
pub struct Rules {
    pub exclusions: Exclusions,
    /// How many people on the list have to follow a key to put it in the halo.
    pub min_followers: usize,
    /// Keys whose opinions on the reports show with their name, wherever they stand.
    pub moderators: BTreeSet<PublicKey>,
}

/// Who Agate knows: the people on the list, and those in its halo.
pub struct Lists<'a> {
    pub listed: &'a Allowlist,
    /// How many people on the list follow each key of the halo.
    pub halo: BTreeMap<PublicKey, usize>,
    pub rules: &'a Rules,
    followers: Followers,
}

impl<'a> Lists<'a> {
    pub fn new(listed: &'a Allowlist, mut followers: Followers, rules: &'a Rules) -> Self {
        let exclusions = &rules.exclusions;
        followers.retain(|by| listed.keys.contains(by) && !exclusions.follows.contains(by));
        let halo = followers
            .iter()
            .map(|(key, by)| (*key, by.len()))
            .filter(|(key, count)| {
                let out = listed.keys.contains(key)
                    || listed.removed.contains_key(key)
                    || exclusions.keys.contains(key);
                !out && *count >= rules.min_followers
            })
            .collect();
        Self {
            listed,
            halo,
            rules,
            followers,
        }
    }

    pub fn knows(&self, key: &PublicKey) -> bool {
        self.listed.keys.contains(key) || self.halo.contains_key(key)
    }

    /// Whether the reports of `key` are read.
    pub fn reports(&self, key: &PublicKey) -> bool {
        self.listed.keys.contains(key) && !self.rules.exclusions.reports.contains(key)
    }

    /// The people on the list who follow `key` and who count.
    pub fn followers(&self, key: &PublicKey) -> impl ExactSizeIterator<Item = &Follower> {
        self.followers.of(key)
    }

    /// Every key that someone on the list follows.
    pub fn followed(&self) -> impl Iterator<Item = &PublicKey> {
        self.followers.iter().map(|(key, _)| key)
    }

    /// The halo, the most followed first.
    pub fn most_followed(&self) -> Vec<(&PublicKey, usize)> {
        let mut halo: Vec<_> = self.halo.iter().map(|(key, by)| (key, *by)).collect();
        halo.sort_by_key(|(_, by)| std::cmp::Reverse(*by));
        halo
    }
}

#[cfg(test)]
pub mod tests {
    use anyhow::Result;

    use super::*;

    pub fn following(key: &Keys, followed: &[&Keys]) -> Result<Event> {
        let tags = followed.iter().map(|key| Tag::public_key(key.public_key()));
        let list = EventBuilder::new(Kind::ContactList, "").tags(tags);
        Ok(list.finalize(key)?)
    }

    pub fn listing(listed: &[&Keys]) -> Allowlist {
        Allowlist {
            keys: listed.iter().map(|keys| keys.public_key()).collect(),
            ..Allowlist::default()
        }
    }

    pub fn rules(min_followers: usize) -> Rules {
        Rules {
            exclusions: Exclusions::default(),
            min_followers,
            moderators: BTreeSet::new(),
        }
    }

    #[test]
    fn puts_in_the_halo_who_enough_people_on_the_list_follow() -> Result<()> {
        let [
            ann,
            bob,
            friend,
            poster,
            spammer,
            compromised,
            stranger,
            outsider,
        ] = std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key();
        let follows = [
            following(
                &ann,
                &[&ann, &bob, &poster, &spammer, &compromised, &stranger],
            )?,
            following(&bob, &[&poster, &spammer, &compromised])?,
            following(&friend, &[&bob, &stranger, &outsider])?,
            // Who is in the halo, or nowhere, brings no one in.
            following(&poster, &[&stranger, &outsider])?,
            following(&outsider, &[&stranger])?,
        ];
        let followers = || Followers::from_lists(&follows);
        let mut listed = listing(&[&ann, &bob, &friend]);
        let removal = crate::allowlist::Note {
            label: "compromised".to_owned(),
            text: "the key leaked".to_owned(),
            address: None,
        };
        listed.removed.insert(key(&compromised), removal);

        let mut rules = rules(2);
        rules.exclusions.keys.insert(key(&spammer));
        let lists = Lists::new(&listed, followers(), &rules);
        assert_eq!(lists.halo, [(key(&poster), 2), (key(&stranger), 2)].into());
        assert!(lists.knows(&key(&bob)) && lists.knows(&key(&poster)));
        assert!(!lists.knows(&key(&compromised)) && !lists.knows(&key(&outsider)));
        // Following oneself does not count.
        assert_eq!(lists.followers(&key(&ann)).len(), 0);
        assert_eq!(lists.followers(&key(&outsider)).len(), 1);

        // Friend follows back everyone.
        rules.exclusions.follows.insert(key(&friend));
        rules.exclusions.reports.insert(key(&bob));
        let lists = Lists::new(&listed, followers(), &rules);
        assert_eq!(lists.halo, [(key(&poster), 2)].into());
        assert!(lists.knows(&key(&friend)));
        assert!(lists.reports(&key(&friend)) && !lists.reports(&key(&bob)));
        assert!(!lists.reports(&key(&poster)));
        Ok(())
    }
}
