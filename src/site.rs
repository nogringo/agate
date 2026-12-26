use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::Path;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::allowlist::Note;
use crate::cases::{Cases, Opinion, Report, Stance, excerpt, names};
use crate::exclusions::Exclusions;
use crate::files;
use crate::lists::Lists;
use crate::stats::Stats;
use crate::store;

/// The halo holds thousands of keys, and few readers go past the first ones.
const HALO_PAGE: usize = 1_000;
const MAX_URL_CHARS: usize = 500;
/// Enough of a key, in hex, to tell it from any other.
const KEY_START: usize = 16;

#[derive(Clone, Serialize)]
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

/// The list, and what the page needs to tell who is in the halo and why.
#[derive(Serialize)]
struct Data<'a> {
    generated_at: u64,
    min_followers: usize,
    listed: Vec<Listed<'a>>,
    /// How many keys of the halo have each number of followers.
    halo: BTreeMap<usize, usize>,
    halo_page: usize,
    removed: Vec<Removed<'a>>,
    exclusions: &'a Exclusions,
}

#[derive(Serialize)]
struct Listed<'a> {
    #[serde(flatten)]
    person: Person,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<Reason<'a>>,
    /// How many people on the list follow them.
    followers: usize,
    /// Their own follow list, when a relay had one.
    #[serde(skip_serializing_if = "Option::is_none")]
    follows: Option<Proof>,
}

#[derive(Serialize)]
struct Removed<'a> {
    pubkey: PublicKey,
    #[serde(flatten)]
    reason: Reason<'a>,
}

#[derive(Serialize)]
struct Reason<'a> {
    label: &'a str,
    text: &'a str,
    /// Where to read the event that shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Clone, Copy, Serialize)]
struct Proof {
    id: EventId,
    at: u64,
}

#[derive(Serialize)]
struct Followed {
    #[serde(flatten)]
    person: Person,
    followers: usize,
}

/// What the page of a key shows when someone on the list follows it.
#[derive(Default, Serialize)]
struct Neighbour {
    /// Only for the halo and those taken out of it: nothing is read about the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    person: Option<Person>,
    /// The first characters of the keys on the list that follow it. A position in the list
    /// would be shorter, but this file and the list can be of two syncs.
    by: Vec<String>,
    /// The same for those who reported it, when that took it out of the halo.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    taken_out_by: Vec<String>,
}

/// The reports that anyone can give an opinion on.
#[derive(Serialize)]
struct Moderation<'a> {
    /// Their opinions are with those of the list, wherever they stand.
    moderators: &'a BTreeSet<PublicKey>,
    /// The people reported, those who reported them and those who gave an opinion. The rest
    /// of the file names a key by its position here.
    keys: Vec<Person>,
    cases: Vec<Case<'a>>,
}

#[derive(Serialize)]
struct Case<'a> {
    key: usize,
    /// Whether the person reported is on the list.
    listed: bool,
    /// Whether the reports took them out of the halo.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    taken_out: bool,
    reports: Vec<Filed<'a>>,
}

#[derive(Serialize)]
struct Filed<'a> {
    by: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    events: Vec<Signed<'a>>,
    /// What the list and the moderators think of it, the oldest opinion first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    opinions: Vec<Voice<'a>>,
    /// How many of the other keys hold each opinion. What they wrote is left out:
    /// anyone could put any text on the website.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    outside: BTreeMap<Stance, usize>,
}

#[derive(Serialize)]
struct Signed<'a> {
    id: EventId,
    #[serde(skip_serializing_if = "str::is_empty")]
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<EventId>,
    at: u64,
}

#[derive(Serialize)]
struct Voice<'a> {
    by: usize,
    stance: Stance,
    #[serde(skip_serializing_if = "str::is_empty")]
    text: &'a str,
    proof: EventId,
    at: u64,
}

/// Writes all that the website shows.
pub async fn write(
    db: &NostrLmdb,
    lists: &Lists<'_>,
    cases: &Cases,
    stats: &Stats,
    out: &Path,
) -> Result<()> {
    std::fs::create_dir_all(out)?;
    let listed = profiles(db, lists.listed.keys.iter().copied()).await?;
    let around = lists.halo.keys().chain(lists.taken_out.keys());
    let around = profiles(db, around.copied()).await?;

    let data = data(lists, listed)?;
    files::replace(&out.join("list.json"), &serde_json::to_vec(&data)?)?;
    let moderation = moderation(db, lists, cases).await?;
    put(&out.join("moderation.json"), &moderation)?;
    put(&out.join("stats.json"), stats)?;
    write_halo(lists, &around, out)?;
    neighbours(lists, around, &out.join("keys"))?;

    eprintln!(
        "{}: {} people on the list, {} in its halo, {} taken out of it, {} reports on {} people",
        out.display(),
        lists.listed.keys.len(),
        lists.halo.len(),
        lists.taken_out.len(),
        cases.events().len(),
        cases.people.len(),
    );
    Ok(())
}

fn data<'a>(lists: &'a Lists<'_>, listed: BTreeMap<PublicKey, Person>) -> Result<Data<'a>> {
    let mut follows: HashMap<PublicKey, Proof> = HashMap::new();
    for by in lists.followed().flat_map(|key| lists.followers(key)) {
        follows.entry(by.key).or_insert(Proof {
            id: by.proof,
            at: by.created_at.as_secs(),
        });
    }
    let reason = |note: &'a Note| -> Result<Reason<'a>> {
        Ok(Reason {
            label: &note.label,
            text: &note.text,
            url: note.url()?,
        })
    };
    let listed = listed.into_iter().map(|(key, person)| {
        let review = lists.listed.reviews.get(&key);
        Ok(Listed {
            person,
            review: review.map(reason).transpose()?,
            followers: lists.followers(&key).len(),
            follows: follows.get(&key).copied(),
        })
    });
    let removed = lists.listed.removed.iter().map(|(key, note)| {
        Ok(Removed {
            pubkey: *key,
            reason: reason(note)?,
        })
    });
    let mut halo = BTreeMap::new();
    for followers in lists.halo.values() {
        *halo.entry(*followers).or_default() += 1;
    }
    Ok(Data {
        generated_at: Timestamp::now().as_secs(),
        min_followers: lists.rules.min_followers,
        listed: listed.collect::<Result<_>>()?,
        halo,
        halo_page: HALO_PAGE,
        removed: removed.collect::<Result<_>>()?,
        exclusions: &lists.rules.exclusions,
    })
}

/// Writes the keys of the halo in one file to download, who they are in pages, and their
/// names for the search.
fn write_halo(lists: &Lists, people: &BTreeMap<PublicKey, Person>, out: &Path) -> Result<()> {
    let pages = out.join("halo");
    std::fs::create_dir_all(&pages)?;
    put(&out.join("halo.json"), &lists.halo)?;

    // Only the page of a key shows what they say about themselves.
    let followed = lists.most_followed().into_iter().map(|(key, followers)| {
        let person = Person {
            about: None,
            ..people[key].clone()
        };
        Followed { person, followers }
    });
    let followed: Vec<Followed> = followed.collect();
    for (page, followed) in followed.chunks(HALO_PAGE).enumerate() {
        put(&pages.join(format!("{page}.json")), &followed)?;
    }
    // A halo that shrank leaves pages behind.
    for page in followed.len().div_ceil(HALO_PAGE).. {
        match std::fs::remove_file(pages.join(format!("{page}.json"))) {
            Err(e) if e.kind() == ErrorKind::NotFound => break,
            removed => removed?,
        }
    }

    let names: Vec<_> = followed
        .iter()
        .filter(|f| f.person.name.is_some() || f.person.nip05.is_some())
        .map(|f| {
            let Person {
                pubkey,
                name,
                nip05,
                ..
            } = &f.person;
            (pubkey, name, nip05, f.followers)
        })
        .collect();
    put(&out.join("names.json"), &names)
}

/// Writes who follows each key, and whose reports took it out of the halo, in one file per
/// first byte of a key.
fn neighbours(lists: &Lists, mut people: BTreeMap<PublicKey, Person>, folder: &Path) -> Result<()> {
    std::fs::create_dir_all(folder)?;
    let mut shards: Vec<BTreeMap<PublicKey, Neighbour>> = Vec::new();
    shards.resize_with(256, BTreeMap::new);
    let start = |key: &PublicKey| key.to_hex()[..KEY_START].to_owned();
    for key in lists.followed() {
        let taken_out = lists.taken_out.contains_key(key);
        let reporters = taken_out.then(|| lists.reporters(key));
        let neighbour = Neighbour {
            person: people.remove(key),
            by: lists.followers(key).map(|by| start(&by.key)).collect(),
            taken_out_by: reporters.into_iter().flatten().map(start).collect(),
        };
        shards[usize::from(key.as_bytes()[0])].insert(*key, neighbour);
    }
    for (first, shard) in shards.iter().enumerate() {
        put(&folder.join(format!("{first:02x}.json")), shard)?;
    }
    Ok(())
}

async fn moderation<'a>(
    db: &NostrLmdb,
    lists: &Lists<'_>,
    cases: &'a Cases,
) -> Result<Moderation<'a>> {
    let mut people: BTreeSet<PublicKey> = cases.people.keys().copied().collect();
    for report in cases.people.values().flatten() {
        people.insert(report.by);
        people.extend(report.opinions.keys().filter(|key| names(lists, key)));
    }
    let mut keys: Vec<Person> = profiles(db, people).await?.into_values().collect();
    // Only a person reported has a page here, with what they say about themselves.
    for person in &mut keys {
        person
            .about
            .take_if(|_| !cases.people.contains_key(&person.pubkey));
    }
    let positions: HashMap<PublicKey, usize> = keys
        .iter()
        .enumerate()
        .map(|(i, person)| (person.pubkey, i))
        .collect();

    let filed = |report: &'a Report| {
        let opinions = report.opinions.iter();
        let (named, others): (Vec<_>, Vec<_>) = opinions.partition(|(key, _)| names(lists, key));
        let voice = |(key, opinion): (&PublicKey, &'a Opinion)| Voice {
            by: positions[key],
            stance: opinion.stance,
            text: &opinion.text,
            proof: opinion.id,
            at: opinion.at.as_secs(),
        };
        let mut opinions: Vec<Voice> = named.into_iter().map(voice).collect();
        opinions.sort_by_key(|voice| voice.at);
        let mut outside = BTreeMap::new();
        for (_, opinion) in others {
            *outside.entry(opinion.stance).or_default() += 1;
        }
        let events = report.events.iter().map(|event| Signed {
            id: event.id,
            text: &event.text,
            note: event.note,
            at: event.at.as_secs(),
        });
        Filed {
            by: positions[&report.by],
            reason: report.reason.as_deref(),
            events: events.collect(),
            opinions,
            outside,
        }
    };
    let moderators = &cases.moderators;
    let cases = cases.people.iter().map(|(key, reports)| Case {
        key: positions[key],
        listed: lists.listed.keys.contains(key),
        taken_out: lists.taken_out.contains_key(key),
        reports: reports.iter().map(filed).collect(),
    });
    let cases = cases.collect();
    Ok(Moderation {
        moderators,
        keys,
        cases,
    })
}

/// Writes a file unless it says the same already: browsers keep what did not change.
fn put(path: &Path, data: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec(data)?;
    if std::fs::read(path).is_ok_and(|known| known == data) {
        return Ok(());
    }
    files::replace(path, &data)
}

async fn profiles(
    db: &NostrLmdb,
    people: impl IntoIterator<Item = PublicKey>,
) -> Result<BTreeMap<PublicKey, Person>> {
    let line = |text: Option<String>| text.map(|t| excerpt(&t)).filter(|t| !t.is_empty());
    let people: Vec<PublicKey> = people.into_iter().collect();
    let mut persons = BTreeMap::new();
    for keys in people.chunks(store::PROFILES_AT_ONCE) {
        let mut metadata = store::profiles(db, keys).await?;
        persons.extend(keys.iter().map(|pubkey| {
            let profile = metadata.remove(pubkey).unwrap_or_default();
            let person = Person {
                pubkey: *pubkey,
                name: line(profile.display_name).or(line(profile.name)),
                nip05: line(profile.nip05),
                about: line(profile.about),
                // The page only loads pictures over https.
                picture: profile
                    .picture
                    .filter(|url| url.starts_with("https://") && url.len() <= MAX_URL_CHARS),
            };
            (*pubkey, person)
        }));
    }
    Ok(persons)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::cases::NAMESPACE;
    use crate::checks::Checks;
    use crate::follows::Followers;
    use crate::lists::tests::{following, listing, reporting, rules};
    use crate::reporters::Reporters;

    #[tokio::test]
    async fn shows_why_a_key_is_on_the_list_and_who_follows_the_others() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path.join("events")).await?;
        let [
            ann,
            bob,
            poster,
            spammer,
            newcomer,
            reported,
            moderator,
            stranger,
        ] = std::array::from_fn(|_| Keys::generate());
        let key = |keys: &Keys| keys.public_key();

        let profile = json!({
            "name": "Poster", "about": "I  post", "picture": "http://plain.example/me.png",
        });
        let profile = EventBuilder::new(Kind::Metadata, profile.to_string()).finalize(&poster)?;
        let report = EventBuilder::new(Kind::Reporting, "ads")
            .tag(Tag::parse(["p", &key(&poster).to_hex(), "spam"])?)
            .finalize(&ann)?;
        let opinion = |by: &Keys, says: &str| {
            EventBuilder::new(Kind::Label, "Because")
                .tag(Tag::parse(["l", says, NAMESPACE]).expect("a valid tag"))
                .tag(Tag::event(report.id))
                .finalize(by)
        };
        let known_as = EventBuilder::new(Kind::Metadata, r#"{"name":"Reported"}"#);
        for event in [
            &profile,
            &known_as.finalize(&reported)?,
            &report,
            &reporting(&ann, &reported)?,
            &reporting(&bob, &reported)?,
            &opinion(&bob, "unjustified")?,
            &opinion(&moderator, "justified")?,
            &opinion(&stranger, "justified")?,
        ] {
            db.save_event(event).await?;
        }

        let followed = [
            following(&ann, &[&poster, &spammer, &newcomer, &reported])?,
            following(&bob, &[&poster, &spammer, &ann, &reported])?,
        ];
        let mut rules = rules(2);
        rules.moderators.insert(key(&moderator));
        let mut listed = listing(&[&ann, &bob]);
        let note = |label: &str| Note {
            label: label.to_owned(),
            text: "why".to_owned(),
            address: None,
        };
        listed.reviews.insert(key(&ann), note("reviewed"));
        listed.removed.insert(key(&spammer), note("spam"));
        let followers = Followers::from_lists(&followed);
        let lists = Lists::new(&listed, followers, Reporters::load(&db).await?, &rules);
        let cases = Cases::new(&db, &lists).await?;

        let out = path.join("site");
        std::fs::create_dir_all(out.join("halo"))?;
        std::fs::write(out.join("halo/1.json"), "[]")?;
        let stats = Stats::new(&db, &listed.keys, &Checks::default()).await?;
        write(&db, &lists, &cases, &stats, &out).await?;
        assert!(!out.join("halo/1.json").exists());
        let read = |name: &str| -> Result<Value> {
            let file = std::fs::read(out.join(format!("{name}.json")))?;
            Ok(serde_json::from_slice(&file)?)
        };

        let list = read("list")?;
        let of = |keys: &Keys| {
            let listed = list["listed"].as_array().unwrap();
            let hex = key(keys).to_hex();
            listed.iter().find(|row| row["pubkey"] == *hex).unwrap()
        };
        let review = json!({ "label": "reviewed", "text": "why" });
        assert_eq!(of(&ann)["review"], review);
        assert_eq!(of(&ann)["followers"], 1);
        assert_eq!(of(&ann)["follows"]["id"], followed[0].id.to_hex());
        assert!(of(&bob).get("review").is_none());
        assert_eq!(list["removed"][0]["label"], "spam");
        assert_eq!(list["halo"], json!({ "2": 1 }));

        assert_eq!(read("halo")?, json!({ key(&poster).to_hex(): 2 }));
        let page = read("halo/0")?;
        assert_eq!(
            (&page[0]["name"], &page[0]["followers"]),
            (&json!("Poster"), &json!(2))
        );
        assert!(page[0].get("about").is_none());
        assert!(page[0].get("picture").is_none());

        let near = |keys: &Keys| -> Result<Value> {
            let hex = key(keys).to_hex();
            Ok(read(&format!("keys/{}", &hex[..2]))?[&hex].clone())
        };
        assert_eq!(near(&poster)?["person"]["about"], "I post");
        let starts = [&ann, &bob].map(|keys| key(keys).to_hex()[..KEY_START].to_owned());
        assert_eq!(near(&newcomer)?, json!({ "by": starts[..1] }));
        assert_eq!(near(&spammer)?["by"].as_array().unwrap().len(), 2);
        assert!(near(&stranger)?.is_null());
        assert!(near(&poster)?.get("taken_out_by").is_none());
        let taken_out = near(&reported)?;
        assert_eq!(taken_out["person"]["name"], "Reported");
        assert_eq!(taken_out["taken_out_by"].as_array().unwrap().len(), 2);

        let moderation = read("moderation")?;
        let case = |of: &Keys| {
            let person = |case: &Value| &moderation["keys"][case["key"].as_u64().unwrap() as usize];
            let mut cases = moderation["cases"].as_array().unwrap().iter();
            let hex = key(of).to_hex();
            cases.find(|case| person(case)["pubkey"] == *hex).unwrap()
        };
        assert_eq!(case(&reported)["taken_out"], true);
        let case = case(&poster);
        assert_eq!(case["listed"], false);
        assert!(case.get("taken_out").is_none());
        let filed = &case["reports"][0];
        assert_eq!(filed["reason"], "spam");
        assert_eq!(filed["opinions"].as_array().unwrap().len(), 2);
        assert_eq!(filed["outside"], json!({ "justified": 1 }));

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
