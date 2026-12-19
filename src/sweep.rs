use std::collections::HashSet;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::cases::Cases;
use crate::circles::{Circles, may_answer};
use crate::index::{ENGAGEMENT, Index, signed};
use crate::list::List;
use crate::network::Network;
use crate::queue::Queue;
use crate::store::scan;

const IDS_PER_REQUEST: usize = 500;

/// Deletes what proves nothing. What stays is what the network signed, the works it engaged
/// with, what the people around the lists did with these works, who all of them are, and the
/// opinions on the reports.
pub async fn sweep(
    db: &NostrLmdb,
    indexes: &[Index],
    network: &Network,
    circles: &Circles<'_>,
    queue: &Queue,
    cases: &Cases,
) -> Result<usize> {
    let engaged_with: HashSet<&Coordinate> = indexes
        .iter()
        .filter(|index| index.list != List::Reporters)
        .flat_map(|index| index.authors.values())
        .flat_map(|author| author.engagement.iter().chain(&author.set_aside))
        .filter(|engagement| network.contains(&engagement.engager))
        .map(|engagement| &engagement.work)
        .collect();

    let mut useless = Vec::new();
    let people = Filter::new().kinds([Kind::Metadata, Kind::RelayList]);
    let mut sort = |event: &Event, useful: bool| {
        if !useful {
            useless.push(event.id);
        }
    };
    let judge = |event: Event| {
        let moderates = cases.moderators.contains(&event.pubkey);
        sort(&event, queue.keeps(&event.pubkey) || moderates);
    };
    scan(db, people, judge).await?;
    for list in List::ALL {
        let judge = |event: Event| {
            let work = event.coordinate();
            let engaged = work.is_some_and(|work| engaged_with.contains(&work));
            sort(&event, network.contains(&event.pubkey) || engaged);
        };
        scan(db, Filter::new().kind(list.kind()), judge).await?;
    }
    let proofs = circles.proofs();
    for (action, kind, [address, _]) in ENGAGEMENT {
        let judge = |event: Event| {
            let of_the_network = signed(action, &event).is_some_and(|event| {
                let works = event.tags.iter().filter(|tag| tag.kind() == address);
                let works =
                    works.filter_map(|tag| Coordinate::from_kpi_format(tag.content()?).ok());
                let authors: Vec<PublicKey> = works.map(|work| work.public_key).collect();
                // No one counts for their own work: maintainers send themselves many patches.
                let others = authors.is_empty() || authors.iter().any(|key| *key != event.pubkey);
                network.contains(&event.pubkey) && (others || may_answer(&event, network))
            });
            sort(&event, of_the_network || proofs.contains(&event.id));
        };
        scan(db, Filter::new().kind(kind), judge).await?;
    }
    let opinions = cases.proofs();
    let judge = |event: Event| sort(&event, opinions.contains(&event.id));
    scan(db, Filter::new().kind(Kind::Label), judge).await?;

    for ids in useless.chunks(IDS_PER_REQUEST) {
        db.delete(Filter::new().ids(ids.iter().copied())).await?;
    }
    Ok(useless.len())
}
