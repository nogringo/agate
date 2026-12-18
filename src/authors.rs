use std::collections::BTreeMap;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::index::{ACTIONS, ACTORS, Index};
use crate::list::List;

#[derive(Serialize)]
struct Member {
    npub: String,
    pubkey: PublicKey,
    engagers: usize,
    #[serde(flatten)]
    works: BTreeMap<&'static str, Vec<EventId>>,
    proofs: BTreeMap<&'static str, Vec<EventId>>,
}

pub async fn run(
    db: &NostrLmdb,
    list: List,
    seeds: &[PublicKey],
    min_engagers: usize,
    json: bool,
) -> Result<()> {
    let index = Index::build(db, list, seeds).await?;
    let members = index.members(min_engagers);

    if json {
        let members = members
            .into_iter()
            .map(|(pubkey, author)| {
                Ok(Member {
                    npub: pubkey.to_bech32()?,
                    pubkey: *pubkey,
                    engagers: author.engagers().len(),
                    works: BTreeMap::from([(
                        list.id(),
                        author.works.values().map(|work| work.id).collect(),
                    )]),
                    proofs: list
                        .actions()
                        .iter()
                        .map(|action| {
                            let proofs = author.of(*action).map(|e| e.proof).collect();
                            (ACTIONS[*action], proofs)
                        })
                        .collect(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        println!("{}", serde_json::to_string_pretty(&members)?);
        return Ok(());
    }

    let columns = list.actions().iter().map(|action| ACTORS[*action]);
    println!(
        "npub\t{}\tengagers\t{}",
        list.plural(),
        columns.collect::<Vec<_>>().join("\t")
    );
    for (pubkey, author) in &members {
        let by_action = list
            .actions()
            .iter()
            .map(|action| author.engagers_by(*action).len().to_string());
        println!(
            "{}\t{}\t{}\t{}",
            pubkey.to_bech32()?,
            author.works.len(),
            author.engagers().len(),
            by_action.collect::<Vec<_>>().join("\t"),
        );
    }
    let events = list
        .actions()
        .iter()
        .map(|action| format!("{} {}", index.events[*action], ACTIONS[*action]));
    eprintln!(
        "{} of {} {} kept, {} left out with too few keys that count ({} {}, {})",
        members.len(),
        index.authors.len(),
        list.people(),
        index.left_out(min_engagers).len(),
        index.work_count(),
        list.plural(),
        events.collect::<Vec<_>>().join(", "),
    );
    Ok(())
}
