use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

const PAGE: usize = 2_000;

/// Hands every stored event that matches `filter` to `visit`, newest first. The store is
/// read a page at a time: all of it does not fit in the memory of a small server.
pub async fn scan(db: &NostrLmdb, filter: Filter, visit: impl FnMut(Event)) -> Result<()> {
    scan_pages(db, filter, PAGE, visit).await
}

async fn scan_pages(
    db: &NostrLmdb,
    filter: Filter,
    page: usize,
    mut visit: impl FnMut(Event),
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
            events.into_iter().for_each(&mut visit);
            return Ok(());
        }
        if newest == oldest {
            // More events in that second than a page holds.
            limit *= 2;
            continue;
        }
        // `until` is inclusive: the oldest second of a full page may be cut short, so it
        // is left to the next page.
        let whole_seconds = events.into_iter().filter(|event| event.created_at > oldest);
        whole_seconds.for_each(&mut visit);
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
            scan_pages(&db, notes, page, |event| visited.push(event)).await?;
            assert_eq!(visited, stored, "with pages of {page}");
        }

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
