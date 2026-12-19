use std::collections::HashMap;
use std::ops::ControlFlow;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

const PAGE: usize = 2_000;
pub const SMALLEST_PAGE: usize = 50;
pub const PROFILES_AT_ONCE: usize = 1_000;

/// What `keys` say about themselves. Give it `PROFILES_AT_ONCE` keys at most: the profiles
/// of everyone do not fit in the memory of a small server.
pub async fn profiles(db: &NostrLmdb, keys: &[PublicKey]) -> Result<HashMap<PublicKey, Metadata>> {
    let filter = Filter::new().kind(Kind::Metadata).authors(keys.to_vec());
    let stored = db.query(filter).await?.into_iter();
    let profiles = stored.filter_map(|profile| {
        let metadata = Metadata::from_json(&profile.content).ok()?;
        Some((profile.pubkey, metadata))
    });
    Ok(profiles.collect())
}

/// The newest events that match `filter` among those that `keep` accepts.
pub async fn newest(
    db: &NostrLmdb,
    filter: Filter,
    limit: usize,
    keep: impl Fn(&Event) -> bool,
) -> Result<Vec<Event>> {
    let mut events = Vec::new();
    let take = |event: Event| {
        if keep(&event) {
            events.push(event);
        }
        match events.len() < limit {
            true => ControlFlow::Continue(()),
            false => ControlFlow::Break(()),
        }
    };
    // One more than asked: a full page leaves its oldest second to the next one.
    scan_pages(db, filter, SMALLEST_PAGE.max(limit + 1), take).await?;
    Ok(events)
}

/// Hands every stored event that matches `filter` to `visit`, newest first. The store is
/// read a page at a time: all of it does not fit in the memory of a small server.
pub async fn scan(db: &NostrLmdb, filter: Filter, mut visit: impl FnMut(Event)) -> Result<()> {
    let visit = |event| {
        visit(event);
        ControlFlow::Continue(())
    };
    scan_pages(db, filter, PAGE, visit).await
}

async fn scan_pages(
    db: &NostrLmdb,
    filter: Filter,
    page: usize,
    mut visit: impl FnMut(Event) -> ControlFlow<()>,
) -> Result<()> {
    let (mut until, mut limit) = (None, page);
    loop {
        let mut query = filter.clone().limit(limit);
        if let Some(until) = until {
            query = query.until(until);
        }
        let events = db.query(query).await?;
        let (Some(newest), Some(oldest)) = (events.first(), events.last()) else {
            return Ok(());
        };
        let (newest, oldest) = (newest.created_at, oldest.created_at);
        if events.len() < limit {
            let _ = events.into_iter().try_for_each(&mut visit);
            return Ok(());
        }
        if newest == oldest {
            // More events in that second than a page holds.
            limit *= 2;
            continue;
        }
        // `until` is inclusive: the oldest second of a full page may be cut short, so it
        // is left to the next page.
        let mut whole_seconds = events.into_iter().filter(|event| event.created_at > oldest);
        if whole_seconds.try_for_each(&mut visit).is_break() {
            return Ok(());
        }
        (until, limit) = (Some(oldest), page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn visits_every_event_once_when_a_second_holds_more_than_a_page() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let keys = Keys::generate();

        let seconds = [50, 40, 40, 40, 40, 40, 30, 30, 20, 10, 10, 10];
        let mut stored = Vec::new();
        for (n, second) in seconds.into_iter().enumerate() {
            let note = EventBuilder::new(Kind::TextNote, n.to_string())
                .custom_created_at(Timestamp::from_secs(second))
                .finalize(&keys)?;
            db.save_event(&note).await?;
            stored.push(note);
        }
        let other_kind = EventBuilder::new(Kind::Reaction, "+").finalize(&keys)?;
        db.save_event(&other_kind).await?;
        stored.sort();

        for page in 1..=seconds.len() + 1 {
            let mut visited = Vec::new();
            let notes = Filter::new().kind(Kind::TextNote);
            let visit = |event| {
                visited.push(event);
                ControlFlow::Continue(())
            };
            scan_pages(&db, notes, page, visit).await?;
            assert_eq!(visited, stored, "with pages of {page}");
        }

        let notes = Filter::new().kind(Kind::TextNote);
        let odd = |event: &Event| event.content.parse::<usize>().is_ok_and(|n| n % 2 == 1);
        let expected: Vec<Event> = stored.iter().filter(|event| odd(event)).cloned().collect();
        for limit in 1..=expected.len() + 1 {
            let newest = newest(&db, notes.clone(), limit, odd).await?;
            assert_eq!(newest, expected[..limit.min(expected.len())]);
        }

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
