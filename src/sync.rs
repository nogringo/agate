use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::Result;
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

const PAGE_SIZE: usize = 500;
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const COORDINATES_PER_REQUEST: usize = 100;
const REQUESTS_PER_RELAY: usize = 8;

fn engagement_filters() -> Vec<(&'static str, Filter)> {
    let article_kind = Kind::LongFormTextNote.as_u16().to_string();
    vec![
        ("articles", Filter::new().kind(Kind::LongFormTextNote)),
        (
            "comments",
            Filter::new()
                .kind(Kind::Comment)
                .custom_tag(SingleLetterTag::UPPERCASE_K, article_kind.clone()),
        ),
        (
            "reactions",
            Filter::new()
                .kind(Kind::Reaction)
                .custom_tag(SingleLetterTag::LOWERCASE_K, article_kind),
        ),
    ]
}

pub async fn run(db: &NostrLmdb, relays: &[String], days: Option<u64>) -> Result<()> {
    // The client keeps its default in-memory store: with LMDB plugged in it would
    // hide replaced events, and the pagination cursor needs to see every event.
    let client = &Client::default();
    for relay in relays {
        client.add_relay(relay.as_str()).await?;
    }
    client.connect().and_wait(Duration::from_secs(10)).await;

    let since = days.map(|d| Timestamp::now() - Duration::from_secs(d * 86_400));

    let mut tasks = Vec::new();
    for relay in relays {
        for (name, mut filter) in engagement_filters() {
            if let Some(since) = since {
                filter = filter.since(since);
            }
            tasks.push(async move {
                let count = download(client, db, relay, name, filter, true).await;
                eprintln!("{relay} {name}: done, {count} events");
            });
        }
    }
    join_all(tasks).await;

    // Zap receipts and kind:1 replies carry no `k` tag, so they are asked for by article.
    let articles: Vec<Coordinate> = db
        .query(Filter::new().kind(Kind::LongFormTextNote))
        .await?
        .iter()
        .filter_map(|article| {
            let identifier = article.tags.identifier()?;
            Some(Coordinate::new(Kind::LongFormTextNote, article.pubkey).identifier(identifier))
        })
        .collect();
    let batches: Vec<&[Coordinate]> = articles.chunks(COORDINATES_PER_REQUEST).collect();
    join_all(relays.iter().map(|relay| {
        let (client, batches) = (&client, &batches);
        async move {
            let name = "replies and zaps";
            let mut requests = stream::iter(batches.iter())
                .map(|batch| {
                    let mut filter = Filter::new()
                        .kinds([Kind::TextNote, Kind::ZapReceipt])
                        .coordinates(batch.iter());
                    if let Some(since) = since {
                        filter = filter.since(since);
                    }
                    download(client, db, relay, name, filter, false)
                })
                .buffer_unordered(REQUESTS_PER_RELAY);

            let (mut done, mut count) = (0, 0);
            while let Some(events) = requests.next().await {
                done += 1;
                count += events;
                if done % 50 == 0 {
                    let total = batches.len();
                    eprintln!("{relay} {name}: {done}/{total} requests, {count} events");
                }
            }
            eprintln!("{relay} {name}: done, {count} events");
        }
    }))
    .await;

    client.shutdown().await;
    Ok(())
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
