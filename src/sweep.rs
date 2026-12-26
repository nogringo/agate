use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::cases::Cases;
use crate::lists::Lists;
use crate::store::scan;
use crate::usage;

const IDS_PER_REQUEST: usize = 500;

/// Deletes what is of no use any more. What stays is who the people that Agate knows are, the
/// reports of the list, and the opinions on them.
pub async fn sweep(db: &NostrLmdb, lists: &Lists<'_>, cases: &Cases) -> Result<usize> {
    let opinions = cases.proofs();
    let lists_read = usage::lists();
    let mut useless = Vec::new();
    let judge = |event: Event| {
        let by = &event.pubkey;
        let useful = match event.kind {
            Kind::Metadata => lists.knows(by) || cases.moderators.contains(by),
            Kind::RelayList => lists.knows(by),
            Kind::Reporting | Kind::EventDeletion => lists.listed.keys.contains(by),
            Kind::Label => opinions.contains(&event.id),
            kind => lists_read.contains(&kind) && lists.listed.keys.contains(by),
        };
        if !useful {
            useless.push(event.id);
        }
    };
    scan(db, Filter::new(), judge).await?;

    for ids in useless.chunks(IDS_PER_REQUEST) {
        db.delete(Filter::new().ids(ids.iter().copied())).await?;
    }
    Ok(useless.len())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::follows::Followers;
    use crate::lists::tests::{following, listing, rules};
    use crate::reporters::Reporters;

    #[tokio::test]
    async fn only_keeps_what_the_lists_need() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [ann, poster, stranger, moderator] = std::array::from_fn(|_| Keys::generate());
        let profile = |of: &Keys| EventBuilder::new(Kind::Metadata, "{}").finalize(of);
        let report = |by: &Keys| {
            EventBuilder::new(Kind::Reporting, "spam")
                .tag(Tag::public_key(stranger.public_key()))
                .finalize(by)
        };
        let servers = |of: &Keys| EventBuilder::new(Kind::BlossomServerList, "").finalize(of);
        let useful = [
            profile(&ann)?,
            profile(&poster)?,
            profile(&moderator)?,
            EventBuilder::new(Kind::RelayList, "").finalize(&poster)?,
            servers(&ann)?,
            report(&ann)?,
        ];
        let useless = [
            profile(&stranger)?,
            servers(&poster)?,
            report(&poster)?,
            // What Agate stored before it only had a list and its halo.
            EventBuilder::new(Kind::LongFormTextNote, "")
                .tag(Tag::identifier("why"))
                .finalize(&ann)?,
        ];
        for event in useful.iter().chain(&useless) {
            db.save_event(event).await?;
        }

        let mut rules = rules(1);
        rules.moderators.insert(moderator.public_key());
        let listed = listing(&[&ann]);
        let followers = Followers::from_lists(&[following(&ann, &[&poster])?]);
        let lists = Lists::new(&listed, followers, Reporters::default(), &rules);
        let cases = Cases::new(&db, &lists).await?;
        assert_eq!(sweep(&db, &lists, &cases).await?, useless.len());
        let left = db.query(Filter::new()).await?;
        let left: BTreeSet<EventId> = left.iter().map(|event| event.id).collect();
        assert_eq!(left, useful.iter().map(|event| event.id).collect());

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
