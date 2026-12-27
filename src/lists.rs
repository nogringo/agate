use std::collections::{BTreeMap, BTreeSet};

use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};

use crate::allowlist::Allowlist;
use crate::exclusions::Exclusions;
use crate::follows::{Follower, Followers};
use crate::reporters::Reporters;

/// How many people on the list have to report a key to take it out of the halo.
const MIN_REPORTERS: usize = 2;

/// What is decided by hand on this side.
pub struct Rules {
    pub exclusions: Exclusions,
    /// How many people on the list have to follow a key to put it in the halo.
    pub min_followers: usize,
    /// Keys whose opinions on the reports show with their name, wherever they stand.
    pub moderators: BTreeSet<PublicKey>,
}

/// Where Agate has a key that it knows.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    List,
    Halo,
    TakenOut,
}

/// Who Agate knows: the people on the list, those in its halo, and those that the reports took
/// out of it.
pub struct Lists<'a> {
    pub listed: &'a Allowlist,
    /// How many people on the list follow each key of the halo.
    pub halo: BTreeMap<PublicKey, usize>,
    /// The same for the keys that would be in the halo without the reports.
    pub taken_out: BTreeMap<PublicKey, usize>,
    pub rules: &'a Rules,
    followers: Followers,
    reporters: Reporters,
}

impl<'a> Lists<'a> {
    pub fn new(
        listed: &'a Allowlist,
        mut followers: Followers,
        mut reporters: Reporters,
        rules: &'a Rules,
    ) -> Self {
        let exclusions = &rules.exclusions;
        followers.retain(|by| listed.keys.contains(by) && !exclusions.follows.contains(by));
        reporters.retain(|by| listed.keys.contains(by) && !exclusions.reports.contains(by));
        let (taken_out, halo) = followers
            .iter()
            .map(|(key, by)| (*key, by.len()))
            .filter(|(key, count)| {
                let out = listed.keys.contains(key)
                    || listed.removed.contains_key(key)
                    || exclusions.keys.contains(key);
                !out && *count >= rules.min_followers
            })
            .partition(|(key, _)| {
                !exclusions.keep.contains(key) && reporters.of(key).len() >= MIN_REPORTERS
            });
        Self {
            listed,
            halo,
            taken_out,
            rules,
            followers,
            reporters,
        }
    }

    pub fn knows(&self, key: &PublicKey) -> bool {
        self.listed.keys.contains(key)
            || self.halo.contains_key(key)
            || self.taken_out.contains_key(key)
    }

    /// Every key that Agate knows, with its place.
    pub fn places(&self) -> impl Iterator<Item = (PublicKey, Place)> {
        let listed = self.listed.keys.iter().map(|key| (*key, Place::List));
        let halo = self.halo.keys().map(|key| (*key, Place::Halo));
        let taken_out = self.taken_out.keys().map(|key| (*key, Place::TakenOut));
        listed.chain(halo).chain(taken_out)
    }

    /// Whether the reports of `key` are read.
    pub fn reports(&self, key: &PublicKey) -> bool {
        self.listed.keys.contains(key) && !self.rules.exclusions.reports.contains(key)
    }

    /// The people on the list who follow `key` and who count.
    pub fn followers(&self, key: &PublicKey) -> impl ExactSizeIterator<Item = &Follower> {
        self.followers.of(key)
    }

    /// The people on the list who reported `key` and whose reports are read.
    pub fn reporters(&self, key: &PublicKey) -> impl ExactSizeIterator<Item = &PublicKey> {
        self.reporters.of(key)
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

    pub fn reporting(key: &Keys, reported: &Keys) -> Result<Event> {
        let report = EventBuilder::new(Kind::Reporting, "");
        let report = report.tag(Tag::public_key(reported.public_key()));
        Ok(report.finalize(key)?)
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
        let lists = Lists::new(&listed, followers(), Reporters::default(), &rules);
        assert_eq!(lists.halo, [(key(&poster), 2), (key(&stranger), 2)].into());
        assert!(lists.knows(&key(&bob)) && lists.knows(&key(&poster)));
        assert!(!lists.knows(&key(&compromised)) && !lists.knows(&key(&outsider)));
        // Following oneself does not count.
        assert_eq!(lists.followers(&key(&ann)).len(), 0);
        assert_eq!(lists.followers(&key(&outsider)).len(), 1);

        // Friend follows back everyone.
        rules.exclusions.follows.insert(key(&friend));
        rules.exclusions.reports.insert(key(&bob));
        let lists = Lists::new(&listed, followers(), Reporters::default(), &rules);
        assert_eq!(lists.halo, [(key(&poster), 2)].into());
        assert!(lists.knows(&key(&friend)));
        assert!(lists.reports(&key(&friend)) && !lists.reports(&key(&bob)));
        assert!(!lists.reports(&key(&poster)));
        Ok(())
    }

    #[test]
    fn takes_out_of_the_halo_who_two_people_on_the_list_reported() -> Result<()> {
        let [ann, bob, carl, once, twice, bot, outsider] =
            std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key();
        let followed = [&carl, &once, &twice, &bot];
        let follows = [following(&ann, &followed)?, following(&bob, &followed)?];
        let reports = [
            // The same person reporting twice, and someone who is not on the list.
            reporting(&ann, &once)?,
            reporting(&ann, &once)?,
            reporting(&outsider, &once)?,
            reporting(&ann, &twice)?,
            reporting(&carl, &twice)?,
            reporting(&ann, &bot)?,
            reporting(&bob, &bot)?,
            // Carl was read: reports do not take him off the list.
            reporting(&ann, &carl)?,
            reporting(&bob, &carl)?,
        ];
        let listed = listing(&[&ann, &bob, &carl]);
        let [alone, mut by_hand, mut excluded] = std::array::from_fn(|_| rules(2));
        let lists = |rules| {
            let followers = Followers::from_lists(&follows);
            Lists::new(&listed, followers, Reporters::from_reports(&reports), rules)
        };

        let reported = lists(&alone);
        assert_eq!(reported.halo, [(key(&once), 2)].into());
        assert_eq!(
            reported.taken_out,
            [(key(&twice), 2), (key(&bot), 2)].into()
        );
        // Their reports still have to be judged.
        assert!(reported.knows(&key(&twice)) && reported.knows(&key(&carl)));
        assert_eq!(reported.reporters(&key(&twice)).len(), 2);

        by_hand.exclusions.keep.insert(key(&bot));
        by_hand.exclusions.reports.insert(key(&carl));
        let by_hand = lists(&by_hand);
        assert!(by_hand.taken_out.is_empty());
        assert_eq!(by_hand.halo.len(), 3);

        // `keep` answers the reports, not an exclusion.
        excluded.exclusions.keep.insert(key(&bot));
        excluded.exclusions.keys.insert(key(&bot));
        assert!(!lists(&excluded).knows(&key(&bot)));
        Ok(())
    }
}
