use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::files;
use crate::index::{ACTIONS, Author, Index};
use crate::list::List;
use crate::review::excerpt;

const QUIET_WORKS_SHOWN: usize = 10;
const MAX_URL_CHARS: usize = 500;

#[derive(Serialize)]
struct Data {
    list: &'static str,
    people: &'static str,
    generated_at: u64,
    min_engagers: usize,
    candidates: usize,
    works: usize,
    events: BTreeMap<&'static str, usize>,
    /// Members and engagers. The rest of the file names a key by its position here.
    keys: Vec<Person>,
    members: Vec<Member>,
}

#[derive(Serialize)]
struct Person {
    pubkey: PublicKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nip05: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    about: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    picture: Option<String>,
}

#[derive(Serialize)]
struct Member {
    key: usize,
    works: usize,
    /// Every work someone engaged with, then the most recent of the others.
    shown: Vec<Work>,
    engagement: Vec<Act>,
    /// Keys that engaged without counting: the member's own group, or for a reporter keys
    /// that are not part of the network.
    own_group: usize,
}

#[derive(Serialize)]
struct Work {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    url: String,
    at: u64,
}

#[derive(Serialize)]
struct Act {
    action: usize,
    by: usize,
    work: usize,
    proof: EventId,
    #[serde(skip_serializing_if = "String::is_empty")]
    text: String,
    at: u64,
}

pub async fn run(db: &NostrLmdb, min_engagers: usize, out: &Path) -> Result<()> {
    std::fs::create_dir_all(out)?;
    for (list, index) in List::ALL.into_iter().zip(Index::all(db).await?) {
        let members = index.members(min_engagers);

        let people: BTreeSet<PublicKey> = members
            .iter()
            .flat_map(|(pubkey, author)| author.engagers().into_iter().chain([**pubkey]))
            .collect();
        let positions: HashMap<PublicKey, usize> = people
            .iter()
            .enumerate()
            .map(|(i, key)| (*key, i))
            .collect();

        let data = Data {
            list: list.plural(),
            people: list.people(),
            generated_at: Timestamp::now().as_secs(),
            min_engagers,
            candidates: index.authors.len(),
            works: index.work_count(),
            events: list
                .actions()
                .iter()
                .map(|action| (ACTIONS[*action], index.events[*action]))
                .collect(),
            members: members
                .iter()
                .map(|(pubkey, author)| member(list, positions[*pubkey], author, &positions))
                .collect::<Result<_>>()?,
            keys: profiles(db, people).await?,
        };

        let path = out.join(format!("{}.json", list.plural()));
        files::replace(&path, &serde_json::to_vec(&data)?)?;
        eprintln!(
            "{}: {} {}",
            path.display(),
            data.members.len(),
            list.people()
        );
    }
    Ok(())
}

fn member(
    list: List,
    key: usize,
    author: &Author,
    positions: &HashMap<PublicKey, usize>,
) -> Result<Member> {
    let mut engaged: BTreeMap<&Coordinate, usize> = BTreeMap::new();
    for e in &author.engagement {
        *engaged.entry(&e.work).or_default() += 1;
    }
    let mut works: Vec<_> = author.works.iter().collect();
    works.sort_by_key(|(coordinate, work)| {
        std::cmp::Reverse((
            engaged.get(coordinate).copied().unwrap_or(0),
            work.created_at,
        ))
    });
    works.truncate(engaged.len() + QUIET_WORKS_SHOWN);

    let shown = works
        .iter()
        .map(|(coordinate, work)| {
            Ok(Work {
                title: work.title.as_deref().map(excerpt).filter(|t| !t.is_empty()),
                url: list.url(coordinate)?,
                at: work.created_at.as_secs(),
            })
        })
        .collect::<Result<_>>()?;
    let rows: HashMap<&Coordinate, usize> = works
        .iter()
        .enumerate()
        .map(|(row, (coordinate, _))| (*coordinate, row))
        .collect();

    let mut engagement: Vec<Act> = author
        .engagement
        .iter()
        .map(|e| Act {
            action: e.action,
            by: positions[&e.engager],
            work: rows[&e.work],
            proof: e.proof,
            text: excerpt(&e.text),
            at: e.created_at.as_secs(),
        })
        .collect();
    engagement.sort_by_key(|act| act.at);

    Ok(Member {
        key,
        works: author.works.len(),
        shown,
        engagement,
        own_group: author.own_group().len(),
    })
}

async fn profiles(db: &NostrLmdb, people: BTreeSet<PublicKey>) -> Result<Vec<Person>> {
    let stored = db
        .query(
            Filter::new()
                .kind(Kind::Metadata)
                .authors(people.iter().copied()),
        )
        .await?;
    let mut metadata: HashMap<PublicKey, Metadata> = stored
        .iter()
        .filter_map(|profile| Some((profile.pubkey, Metadata::from_json(&profile.content).ok()?)))
        .collect();

    Ok(people
        .into_iter()
        .map(|pubkey| {
            let profile = metadata.remove(&pubkey).unwrap_or_default();
            let line = |text: Option<String>| text.map(|t| excerpt(&t)).filter(|t| !t.is_empty());
            Person {
                pubkey,
                name: line(profile.display_name).or(line(profile.name)),
                nip05: line(profile.nip05),
                about: line(profile.about),
                // The page only loads pictures over https.
                picture: profile
                    .picture
                    .filter(|url| url.starts_with("https://") && url.len() <= MAX_URL_CHARS),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn names_keys_by_position_and_drops_pictures_not_served_over_https() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [creator, fan, puppet, other] = std::array::from_fn(|_| Keys::generate());

        let theme = EventBuilder::new(List::Themes.kind(), "")
            .tag(Tag::identifier("dusk"))
            .tag(Tag::parse(["title", "Dusk"])?)
            .finalize(&creator)?;
        let reaction = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(theme.id))
            .finalize(&fan)?;
        let profile = r#"{"name":"Fan","picture":"http://plain.example/fan.png"}"#;
        let profile = EventBuilder::new(Kind::Metadata, profile).finalize(&fan)?;
        // The fan engaged with someone else too, the puppet did not.
        let spec = EventBuilder::new(List::Specs.kind(), "")
            .tag(Tag::identifier("relay-hints"))
            .finalize(&other)?;
        let elsewhere = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(spec.id))
            .finalize(&fan)?;
        let from_own_group = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(theme.id))
            .finalize(&puppet)?;
        for event in [
            &theme,
            &reaction,
            &profile,
            &spec,
            &elsewhere,
            &from_own_group,
        ] {
            db.save_event(event).await?;
        }

        let out = path.join("site");
        run(&db, 1, &out).await?;
        let themes: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("themes.json"))?)?;
        let key =
            |position: &serde_json::Value| &themes["keys"][position.as_u64().unwrap() as usize];
        let member = &themes["members"][0];
        let act = &member["engagement"][0];

        assert_eq!(key(&member["key"])["pubkey"], creator.public_key().to_hex());
        assert_eq!(key(&act["by"])["name"], "Fan");
        assert!(key(&act["by"]).get("picture").is_none());
        assert_eq!(act["proof"], reaction.id.to_hex());
        assert_eq!(member["engagement"].as_array().unwrap().len(), 1);
        assert_eq!(member["own_group"], 1);
        assert_eq!(
            member["shown"][act["work"].as_u64().unwrap() as usize]["title"],
            "Dusk"
        );

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
