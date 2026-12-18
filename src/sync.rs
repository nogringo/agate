use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use anyhow::Result;
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::index::Index;
use crate::list::List;

const PAGE_SIZE: usize = 500;
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const COORDINATES_PER_REQUEST: usize = 100;
const AUTHORS_PER_REQUEST: usize = 200;
const REQUESTS_PER_RELAY: usize = 8;

fn engagement_filters() -> Vec<(&'static str, Filter)> {
    let kinds = List::ALL.map(List::kind);
    let k = kinds.map(|kind| kind.as_u16().to_string());
    vec![
        ("works", Filter::new().kinds(kinds)),
        (
            "comments",
            Filter::new()
                .kind(Kind::Comment)
                .custom_tags(SingleLetterTag::UPPERCASE_K, k.clone()),
        ),
        (
            "reactions",
            Filter::new()
                .kind(Kind::Reaction)
                .custom_tags(SingleLetterTag::LOWERCASE_K, k),
        ),
    ]
}

pub async fn run(
    db: &NostrLmdb,
    relays: &[String],
    days: Option<u64>,
    profiles_only: bool,
) -> Result<()> {
    // The client keeps its default in-memory store: with LMDB plugged in it would
    // hide replaced events, and the pagination cursor needs to see every event.
    let client = &Client::default();
    for relay in relays {
        client.add_relay(relay.as_str()).await?;
    }
    client.connect().and_wait(Duration::from_secs(10)).await;

    if !profiles_only {
        let since = days.map(|d| Timestamp::now() - Duration::from_secs(d * 86_400));
        let bounded = |filter: Filter| match since {
            Some(since) => filter.since(since),
            None => filter,
        };

        let mut tasks = Vec::new();
        for relay in relays {
            for (name, filter) in engagement_filters() {
                let filter = bounded(filter);
                tasks.push(async move {
                    let count = download(client, db, relay, name, filter, true).await;
                    eprintln!("{relay} {name}: done, {count} events");
                });
            }
        }
        join_all(tasks).await;

        // Zap receipts and kind:1 replies carry no `k` tag, so they are asked for by work.
        let indexes = Index::all(db).await?;
        let works: Vec<&Coordinate> = indexes
            .iter()
            .filter(|index| index.list != List::Reporters)
            .flat_map(|index| index.authors.values())
            .flat_map(|author| author.works.keys())
            .collect();
        let filters = works
            .chunks(COORDINATES_PER_REQUEST)
            .map(|batch| {
                bounded(
                    Filter::new()
                        .kinds([Kind::TextNote, Kind::ZapReceipt])
                        .coordinates(batch.iter().copied()),
                )
            })
            .collect();
        download_all(client, db, relays, "replies and zaps", filters).await;
    }

    let indexes = Index::all(db).await?;
    let people: Vec<PublicKey> = indexes
        .iter()
        .flat_map(|index| &index.authors)
        .flat_map(|(pubkey, author)| {
            let mut engagers = author.engagers();
            engagers.append(&mut author.own_group());
            let author = (!engagers.is_empty()).then_some(*pubkey);
            engagers.into_iter().chain(author)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let filters = people
        .chunks(AUTHORS_PER_REQUEST)
        .map(|batch| {
            Filter::new()
                .kind(Kind::Metadata)
                .authors(batch.iter().copied())
        })
        .collect();
    download_all(client, db, relays, "profiles", filters).await;

    client.shutdown().await;
    Ok(())
}

/// Runs every filter against every relay, a few requests at a time per relay.
async fn download_all(
    client: &Client,
    db: &NostrLmdb,
    relays: &[String],
    name: &str,
    filters: Vec<Filter>,
) {
    let filters = &filters;
    join_all(relays.iter().map(|relay| async move {
        let mut requests = stream::iter(filters)
            .map(|filter| download(client, db, relay, name, filter.clone(), false))
            .buffer_unordered(REQUESTS_PER_RELAY);

        let (mut done, mut count) = (0, 0);
        while let Some(events) = requests.next().await {
            done += 1;
            count += events;
            if done % 50 == 0 {
                let total = filters.len();
                eprintln!("{relay} {name}: {done}/{total} requests, {count} events");
            }
        }
        eprintln!("{relay} {name}: done, {count} events");
    }))
    .await;
}

async fn download(
    client: &Client,
    db: &NostrLmdb,
    relay: &str,
    name: &str,
    filter: Filter,
    progress: bool,
) -> usize {
    let mut until: Option<Timestamp> = None;
    let mut seen: HashSet<EventId> = HashSet::new();

    loop {
        let mut page = filter.clone().limit(PAGE_SIZE);
        if let Some(until) = until {
            page = page.until(until);
        }

        let events = match client
            .fetch_events(HashMap::from([(relay, page)]))
            .timeout(PAGE_TIMEOUT)
            .await
        {
            Ok(events) => events,
            Err(e) => {
                eprintln!("{relay} {name}: request failed: {e}");
                break;
            }
        };

        let mut fresh = 0;
        for event in events {
            until = Some(until.map_or(event.created_at, |u| u.min(event.created_at)));
            if !seen.insert(event.id) {
                continue;
            }
            fresh += 1;
            if let Err(e) = db.save_event(&event).await {
                eprintln!("{relay} {name}: could not store {}: {e}", event.id);
            }
        }

        // `until` is inclusive, so the last page always repeats its oldest events.
        if fresh == 0 {
            break;
        }
        if progress {
            eprintln!("{relay} {name}: {} events", seen.len());
        }
    }

    seen.len()
}
