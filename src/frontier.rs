use std::collections::BTreeSet;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;

use crate::exclusions::Exclusions;
use crate::index::{ENGAGEMENT, Index, signed};
use crate::list::List;
use crate::network::Network;
use crate::store::scan;

/// What a sync may ask about. Anyone can publish a work or a report, so the crawl only
/// follows what the seeds reach: nothing here comes from the word of a key outside the network.
pub struct Frontier {
    /// The keys of the network, and the authors that their engagement names while their
    /// work is yet to be found.
    pub keys: BTreeSet<PublicKey>,
    /// The works of these keys that others can engage with by address.
    pub works: Vec<Coordinate>,
    /// The keys that the network reported, which others may have reported too.
    pub reported: BTreeSet<PublicKey>,
}

impl Frontier {
    pub async fn new(
        db: &NostrLmdb,
        indexes: &[Index],
        network: &Network,
        exclusions: &Exclusions,
    ) -> Result<Self> {
        let mut keys: BTreeSet<PublicKey> = network.keys().copied().collect();
        let named = named(db, network).await?;
        keys.extend(named.difference(&exclusions.keys));

        let (mut works, mut reported) = (Vec::new(), BTreeSet::new());
        for index in indexes {
            for (pubkey, author) in &index.authors {
                if index.list != List::Reporters {
                    if keys.contains(pubkey) {
                        works.extend(author.works.keys().cloned());
                    }
                } else if network.hears(pubkey) {
                    // The identifier of a report is the key it reports.
                    let reports = author.works.keys();
                    let keys =
                        reports.filter_map(|work| PublicKey::from_hex(&work.identifier).ok());
                    reported.extend(keys);
                }
            }
        }
        Ok(Self {
            keys,
            works,
            reported,
        })
    }
}

/// The authors of the works that the network engaged with.
async fn named(db: &NostrLmdb, network: &Network) -> Result<BTreeSet<PublicKey>> {
    let kinds = List::ALL.map(List::kind);
    let mut named = BTreeSet::new();
    for (action, kind, [address, _]) in ENGAGEMENT {
        let (author, kind_of_work) = if address == "A" {
            ("P", "K")
        } else {
            ("p", "k")
        };
        let engaged = |event: Event| {
            let Some(signed) = signed(action, &event) else {
                return;
            };
            if !network.hears(&signed.pubkey) {
                return;
            }
            let tagged = |name: &'static str| {
                let tags = signed.tags.iter().filter(move |tag| tag.kind() == name);
                tags.filter_map(|tag| tag.content())
            };
            let works = tagged(address)
                .filter_map(|work| Coordinate::from_kpi_format(work).ok())
                .filter(|work| kinds.contains(&work.kind));
            let mut authors: Vec<PublicKey> = works.map(|work| work.public_key).collect();
            // An engagement that names a work by event id alone still names its author. Only
            // the kind tells such a work from a note: zaps and reactions mostly go to notes.
            let kind_named = tagged(kind_of_work).filter_map(|kind| kind.parse().ok());
            let on_a_work = kind_named
                .map(Kind::from_u16)
                .any(|kind| kinds.contains(&kind));
            if authors.is_empty() && on_a_work {
                authors.extend(tagged(author).filter_map(|key| PublicKey::from_hex(key).ok()));
            }
            named.extend(authors);
        };
        scan(db, Filter::new().kind(kind), engaged).await?;
    }
    Ok(named)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(creator: &Keys) -> Result<Event> {
        let theme = EventBuilder::new(List::Themes.kind(), "").tag(Tag::identifier("dusk"));
        Ok(theme.finalize(creator)?)
    }

    fn like(fan: &Keys, theme: &Event) -> Result<Event> {
        let address = Coordinate::new(theme.kind, theme.pubkey).identifier("dusk");
        let reaction = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(theme.id))
            .tag(Tag::parse(["a", &address.to_string()])?);
        Ok(reaction.finalize(fan)?)
    }

    fn report(reporter: &Keys, reported: &Keys) -> Result<Event> {
        let reported = Tag::parse(["p", &reported.public_key().to_hex(), "spam"])?;
        Ok(EventBuilder::new(Kind::Reporting, "")
            .tag(reported)
            .finalize(reporter)?)
    }

    #[tokio::test]
    async fn follows_only_what_the_seeds_reach() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [
            seed,
            ann,
            bob,
            carl,
            dora,
            mallory,
            puppet,
            spammer,
            victim,
            sold,
            seller,
        ] = std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key();

        let [
            by_ann,
            by_bob,
            by_carl,
            by_dora,
            by_mallory,
            by_sold,
            by_seller,
        ] = [
            theme(&ann)?,
            theme(&bob)?,
            theme(&carl)?,
            theme(&dora)?,
            theme(&mallory)?,
            theme(&sold)?,
            theme(&seller)?,
        ];
        // The seed names Carl by the id of a theme that is yet to be found.
        let by_id = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(by_carl.id))
            .tag(Tag::public_key(key(&carl)))
            .tag(Tag::parse(["k", "36767"])?)
            .finalize(&seed)?;
        // A reaction to a note names no author to follow.
        let on_a_note = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(EventId::from_byte_array([0; 32])))
            .tag(Tag::public_key(key(&victim)))
            .tag(Tag::parse(["k", "1"])?)
            .finalize(&seed)?;
        let downvote = EventBuilder::new(Kind::Reaction, "-")
            .tag(Tag::parse(["a", &format!("36767:{}:dusk", key(&dora))])?)
            .finalize(&seed)?;
        let events = [
            like(&seed, &by_ann)?,
            // Bob's theme is yet to be found too, and Ann names it by its address.
            like(&ann, &by_bob)?,
            by_id,
            on_a_note,
            downvote,
            like(&seed, &by_seller)?,
            like(&seller, &by_sold)?,
            // No key of the network engaged with Mallory, whatever her puppet does.
            like(&puppet, &by_mallory)?,
            like(&puppet, &by_ann)?,
            report(&ann, &spammer)?,
            report(&puppet, &victim)?,
            report(&seller, &victim)?,
            by_ann.clone(),
            by_dora,
            by_mallory,
            by_sold,
            by_seller.clone(),
        ];
        for event in &events {
            db.save_event(event).await?;
        }

        let mut exclusions = Exclusions::default();
        exclusions.engagement.insert(key(&seller));
        let (indexes, network) = Index::load(&db, &[key(&seed)], &exclusions).await?;
        let frontier = Frontier::new(&db, &indexes, &network, &exclusions).await?;
        assert_eq!(
            frontier.keys,
            BTreeSet::from([key(&seed), key(&ann), key(&bob), key(&carl), key(&seller)])
        );
        let address = |theme: &Event| Coordinate::new(theme.kind, theme.pubkey).identifier("dusk");
        let mut works = [address(&by_ann), address(&by_seller)];
        works.sort();
        assert_eq!(frontier.works, works);
        assert_eq!(frontier.reported, BTreeSet::from([key(&spammer)]));

        // A key taken out by hand is not followed, even when the network names it.
        exclusions.keys.insert(key(&bob));
        let (indexes, network) = Index::load(&db, &[key(&seed)], &exclusions).await?;
        let frontier = Frontier::new(&db, &indexes, &network, &exclusions).await?;
        assert!(!frontier.keys.contains(&key(&bob)));

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
