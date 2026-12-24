use std::cmp::Reverse;
use std::collections::HashSet;

use nostr_sdk::prelude::*;

use crate::journal::{DAY, Journal, MONTH, Step};
use crate::lists::Lists;

/// A follow list weighs about 30 KB, and a relay answers for all of these at once.
const LISTED_AT_ONCE: usize = 100;
const HALO_AT_ONCE: usize = 1_000;

/// The keys to read in one go.
#[derive(Debug, PartialEq)]
pub struct Batch {
    pub keys: Vec<PublicKey>,
    /// `Visit` for keys on the list, `Introduction` for the others.
    pub step: Step,
}

/// The keys to read next, without those in `skip`: those on the list every day, then those
/// of the halo every month, with those that the reports took out of it.
pub fn next(
    lists: &Lists,
    journal: &Journal,
    skip: &HashSet<PublicKey>,
    now: Timestamp,
) -> Option<Batch> {
    let due = |step, every| {
        move |key: &&PublicKey| !skip.contains(key) && journal.due(key, step, every, now)
    };
    let take = |keys: Vec<&PublicKey>, most, step| {
        let keys: Vec<PublicKey> = keys.into_iter().take(most).copied().collect();
        (!keys.is_empty()).then_some(Batch { keys, step })
    };

    let listed = lists.listed.keys.iter().filter(due(Step::Visit, DAY));
    let mut listed: Vec<&PublicKey> = listed.collect();
    listed.sort_by_key(|key| journal.last(key, Step::Visit));
    take(listed, LISTED_AT_ONCE, Step::Visit).or_else(|| {
        let step = Step::Introduction;
        let halo = lists.halo.keys().chain(lists.taken_out.keys());
        let mut halo: Vec<&PublicKey> = halo.filter(due(step, MONTH)).collect();
        halo.sort_by_key(|key| {
            let followers = lists.followers(key).len();
            (journal.last(key, step).is_some(), Reverse(followers))
        });
        take(halo, HALO_AT_ONCE, step)
    })
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;
    use crate::follows::Followers;
    use crate::lists::tests::{following, listing, reporting, rules};
    use crate::reporters::Reporters;

    #[test]
    fn takes_the_list_first_then_the_most_followed_of_the_halo() -> Result<()> {
        let [ann, bob, carl, dora] = std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key();
        let follows = [
            following(&ann, &[&carl, &dora])?,
            following(&bob, &[&dora])?,
        ];
        // Whoever judges the reports on Dora needs to know who she is.
        let reports = [reporting(&ann, &dora)?, reporting(&bob, &dora)?];
        let (listed, rules) = (listing(&[&ann, &bob]), rules(1));
        let lists = Lists::new(
            &listed,
            Followers::from_lists(&follows),
            Reporters::from_reports(&reports),
            &rules,
        );
        assert!(lists.taken_out.contains_key(&key(&dora)));

        let path = std::env::temp_dir().join(format!("agate-test-{}.jsonl", key(&ann)));
        let mut journal = Journal::load(&path)?;
        let day = |days: u64| Timestamp::from_secs((100 + days) * DAY);
        let nobody = HashSet::new();
        let batch = |keys: &[&Keys], step| {
            let keys = keys.iter().map(|keys| keys.public_key()).collect();
            Some(Batch { keys, step })
        };

        journal.write(&[key(&ann)], Step::Visit, day(0))?;
        assert_eq!(
            next(&lists, &journal, &nobody, day(0)),
            batch(&[&bob], Step::Visit)
        );
        // No relay answered about Bob: the others do not wait.
        let halo = batch(&[&dora, &carl], Step::Introduction);
        assert_eq!(next(&lists, &journal, &[key(&bob)].into(), day(0)), halo);
        journal.write(&[key(&bob)], Step::Visit, day(0))?;
        assert_eq!(next(&lists, &journal, &nobody, day(0)), halo);
        journal.write(&[key(&dora)], Step::Introduction, day(0))?;
        // A day later the list comes first again, the one that waited the longest before.
        journal.write(
            &[key(&ann)],
            Step::Visit,
            Timestamp::from_secs(100 * DAY + 1),
        )?;
        assert_eq!(
            next(&lists, &journal, &nobody, day(2)),
            batch(&[&bob, &ann], Step::Visit)
        );
        // Dora was read before, so she waits behind someone who never was.
        let listed = [key(&ann), key(&bob)].into();
        assert_eq!(
            next(&lists, &journal, &listed, day(31)),
            batch(&[&carl, &dora], Step::Introduction)
        );
        journal.write(&[key(&carl), key(&dora)], Step::Introduction, day(31))?;
        assert_eq!(next(&lists, &journal, &listed, day(31)), None);

        std::fs::remove_file(path)?;
        Ok(())
    }
}
