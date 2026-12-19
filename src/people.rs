use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::circles::Circles;
use crate::follows::{Followers, Follows};
use crate::index::{ACTIONS, Index, Rules};
use crate::list::List;

const NO_ENGAGERS: &str = "no one engages with reports";

#[derive(Serialize)]
struct Engager {
    npub: String,
    pubkey: PublicKey,
    /// A key of the network needs no one to follow it or to answer it.
    network: bool,
    proofs: BTreeMap<&'static str, Vec<EventId>>,
    followers: Vec<Voucher>,
    answers: Vec<Voucher>,
}

#[derive(Serialize)]
struct Followed {
    npub: String,
    pubkey: PublicKey,
    followers: Vec<Voucher>,
}

/// A key with the follow list or the answer that it signed.
#[derive(Serialize)]
struct Voucher {
    pubkey: PublicKey,
    proof: EventId,
}

fn following(
    key: &PublicKey,
    followers: &Followers,
    counts: impl Fn(&PublicKey) -> bool,
) -> Vec<Voucher> {
    let by = followers.of(key).filter(|by| counts(&by.key));
    by.map(|by| Voucher {
        pubkey: by.key,
        proof: by.proof,
    })
    .collect()
}

pub async fn engagers(
    db: &NostrLmdb,
    follows: &Follows,
    rules: &Rules,
    list: List,
    json: bool,
) -> Result<()> {
    ensure!(list != List::Reporters, NO_ENGAGERS);
    let (indexes, network) = Index::all(db, rules).await?;
    let followers = follows.followers();
    let circles = Circles::new(db, &indexes, &network, &followers, rules).await?;
    let circle = circles.of(list);

    let mut engagers = Vec::new();
    for (pubkey, acts) in &circle.engagers {
        let mut proofs: BTreeMap<&'static str, Vec<EventId>> = BTreeMap::new();
        for act in acts {
            proofs
                .entry(ACTIONS[act.action])
                .or_default()
                .push(act.proof);
        }
        let inside = network.contains(pubkey);
        let follow = following(pubkey, &followers, |by| !inside && network.hears(by));
        let answers = circles.answers.get(pubkey).into_iter().flatten();
        engagers.push(Engager {
            npub: pubkey.to_bech32()?,
            pubkey: *pubkey,
            network: inside,
            proofs,
            followers: follow,
            answers: answers
                .map(|answer| Voucher {
                    pubkey: answer.by,
                    proof: answer.proof,
                })
                .collect(),
        });
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&engagers)?);
        return Ok(());
    }

    let actions = list.actions().iter().map(|action| ACTIONS[*action]);
    let columns: Vec<&str> = actions.clone().collect();
    println!("npub\t{}\tfollowers\tanswered by", columns.join("\t"));
    for engager in &engagers {
        let done = actions.clone().map(|action| {
            let proofs = engager.proofs.get(action);
            proofs.map_or(0, Vec::len).to_string()
        });
        let answered: BTreeSet<PublicKey> = engager.answers.iter().map(|a| a.pubkey).collect();
        println!(
            "{}\t{}\t{}\t{}",
            engager.npub,
            done.collect::<Vec<_>>().join("\t"),
            engager.followers.len(),
            answered.len(),
        );
    }
    let inside = engagers.iter().filter(|engager| engager.network).count();
    eprintln!(
        "{} people engage with the {} of the people listed: {inside} of the network, and {} that {} of its keys follow or answered",
        engagers.len(),
        list.plural(),
        engagers.len() - inside,
        rules.min_engagers,
    );
    Ok(())
}

pub async fn halo(
    db: &NostrLmdb,
    follows: &Follows,
    rules: &Rules,
    list: List,
    engagers: bool,
    json: bool,
) -> Result<()> {
    let (indexes, network) = Index::all(db, rules).await?;
    let followers = follows.followers();
    let circles = Circles::new(db, &indexes, &network, &followers, rules).await?;
    let circle = circles.of(list);
    let halo = match engagers {
        true => circle.engagers_halo.as_ref().context(NO_ENGAGERS)?,
        false => &circle.halo,
    };

    if json {
        let followed = halo.keys.keys().map(|pubkey| {
            Ok(Followed {
                npub: pubkey.to_bech32()?,
                pubkey: *pubkey,
                followers: following(pubkey, &followers, |by| halo.people.contains(by)),
            })
        });
        let followed = followed.collect::<Result<Vec<_>>>()?;
        println!("{}", serde_json::to_string_pretty(&followed)?);
        return Ok(());
    }

    println!("npub\tfollowers");
    for (pubkey, by) in halo.most_followed() {
        println!("{}\t{by}", pubkey.to_bech32()?);
    }
    let whose = match engagers {
        true => format!("people who engage with {}", list.plural()),
        false => list.people().to_owned(),
    };
    eprintln!(
        "{} keys in the halo: at least {} {whose} follow each of them",
        halo.keys.len(),
        rules.min_engagers,
    );
    Ok(())
}
