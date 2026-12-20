use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use nostr_sdk::prelude::*;
use ureq::Agent;

use crate::{files, keys};

/// https://github.com/nogringo/nostr-allowlist
pub const SOURCE: &str = "https://raw.githubusercontent.com/nogringo/nostr-allowlist/main";
const FILES: [&str; 3] = ["pubkeys.txt", "reviews.txt", "removed.txt"];
const PATIENCE: Duration = Duration::from_secs(30);

const VIEWER: &str = "https://njump.me";
const SPEC_VIEWER: &str = "https://openspecs.uid.ovh/spec";
const SPEC: Kind = Kind::Custom(30817);

/// The people who were read one by one, and those who were taken off the list since.
#[derive(Debug, Default, PartialEq)]
pub struct Allowlist {
    pub keys: BTreeSet<PublicKey>,
    /// Why each key is there.
    pub reviews: BTreeMap<PublicKey, Note>,
    pub removed: BTreeMap<PublicKey, Note>,
}

/// What a line says of a key, as in `<hex key> reviewed: <why> <naddr or nevent>`.
#[derive(Debug, PartialEq)]
pub struct Note {
    pub label: String,
    pub text: String,
    /// The event that shows it. Illegal content comes without one.
    pub address: Option<Nip19>,
}

impl Note {
    fn of(line: &str) -> Result<(PublicKey, Self)> {
        let parts = line.split_once(' ').and_then(|(key, note)| {
            let (label, text) = note.split_once(':')?;
            Some((key, label, text.trim()))
        });
        let Some((key, label, text)) = parts else {
            bail!("`{line}` should be a key, a word, `:` and a reason");
        };
        let (before, last) = text.rsplit_once(' ').unwrap_or(("", text));
        let address = Nip19::from_bech32(last).ok();
        let text = if address.is_some() { before } else { text };
        let note = Self {
            label: label.to_owned(),
            text: text.trim().to_owned(),
            address,
        };
        Ok((keys::key(key)?, note))
    }

    /// Where a human can read the event.
    pub fn url(&self) -> Result<Option<String>> {
        let Some(address) = &self.address else {
            return Ok(None);
        };
        let slug = |c: char| c.is_ascii_alphanumeric() || "-._~".contains(c);
        if let Nip19::Coordinate(work) = address
            && work.kind == SPEC
            && work.identifier.chars().all(slug)
        {
            let npub = work.public_key.to_bech32()?;
            return Ok(Some(format!("{SPEC_VIEWER}/{npub}/{}", work.identifier)));
        }
        Ok(Some(format!("{VIEWER}/{}", address.to_bech32()?)))
    }
}

impl Allowlist {
    /// Reads the list where it is kept, an address or a folder, and leaves a copy in `copy`.
    /// Goes on with the last copy when it cannot.
    pub fn update(source: &str, copy: &Path) -> Result<Self> {
        let fresh = fetch(source).and_then(|texts| Ok((Self::parse(&texts)?, texts)));
        let (list, texts) = match fresh {
            Ok(fresh) => fresh,
            Err(e) => {
                let list = Self::load(copy).with_context(|| format!("{e:#}"))?;
                eprintln!("could not read the list, went on with the last copy: {e:#}");
                return Ok(list);
            }
        };
        std::fs::create_dir_all(copy)?;
        for (name, text) in FILES.iter().zip(&texts) {
            files::replace(&copy.join(name), text.as_bytes())?;
        }
        Ok(list)
    }

    /// Reads the copy that the last sync left.
    pub fn load(copy: &Path) -> Result<Self> {
        let texts = read(copy).context("there is no copy of the list, run `agate sync` first")?;
        Self::parse(&texts)
    }

    fn parse([listed, reviews, removed]: &[String; 3]) -> Result<Self> {
        let notes = |text: &str, name| -> Result<BTreeMap<PublicKey, Note>> {
            let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
            let notes = lines.map(Note::of).collect::<Result<_>>();
            notes.with_context(|| format!("in {name}"))
        };
        let mut list = Self {
            keys: keys::parse(listed).context("in pubkeys.txt")?,
            reviews: notes(reviews, "reviews.txt")?,
            removed: notes(removed, "removed.txt")?,
        };
        // The files are downloaded one by one, so they can be of two versions.
        list.keys.retain(|key| !list.removed.contains_key(key));
        list.reviews.retain(|key, _| list.keys.contains(key));
        if list.keys.is_empty() {
            bail!("the list names no key");
        }
        Ok(list)
    }
}

fn fetch(source: &str) -> Result<[String; 3]> {
    if !source.starts_with("https://") && !source.starts_with("http://") {
        return read(Path::new(source));
    }
    let agent: Agent = Agent::config_builder()
        .timeout_global(Some(PATIENCE))
        .build()
        .into();
    all(|name| {
        let url = format!("{}/{name}", source.trim_end_matches('/'));
        let mut answer = agent.get(&url).call().with_context(|| url.clone())?;
        answer.body_mut().read_to_string().context(url)
    })
}

fn read(folder: &Path) -> Result<[String; 3]> {
    all(|name| {
        let path = folder.join(name);
        files::read(&path)?.with_context(|| format!("{} is missing", path.display()))
    })
}

fn all(read: impl Fn(&str) -> Result<String>) -> Result<[String; 3]> {
    let [keys, reviews, removed] = FILES;
    Ok([read(keys)?, read(reviews)?, read(removed)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_why_a_key_is_there_and_drops_the_removed_ones() -> Result<()> {
        let [ann, bob, carl] = std::array::from_fn(|_| Keys::generate().public_key());
        let spec = Coordinate::new(SPEC, ann).identifier("nip-67");
        let spec = Nip19Coordinate::new(spec, []).to_bech32()?;
        let event = Nip19Event::new(EventId::from_byte_array([7; 32])).author(bob);
        let event = event.to_bech32()?;
        let texts = [
            format!("{ann}\n{bob}\n{carl}\n"),
            format!(
                "{ann} spec: EOSE: a hint {spec}\n{bob} reviewed: answers questions {event}\n{carl} app: Nail {event}\n"
            ),
            format!("{carl} illegal: posts the address of a neighbour\n"),
        ];
        let list = Allowlist::parse(&texts)?;
        assert_eq!(list.keys, [ann, bob].into());
        assert_eq!(list.reviews.len(), 2);

        let why = |key| {
            let note: &Note = &list.reviews[&key];
            (note.label.as_str(), note.text.as_str())
        };
        assert_eq!(why(ann), ("spec", "EOSE: a hint"));
        assert_eq!(why(bob), ("reviewed", "answers questions"));
        let npub = ann.to_bech32()?;
        let url = list.reviews[&ann].url()?;
        assert_eq!(url, Some(format!("{SPEC_VIEWER}/{npub}/nip-67")));
        let url = list.reviews[&bob].url()?;
        assert_eq!(url, Some(format!("{VIEWER}/{event}")));
        assert_eq!(list.removed[&carl].text, "posts the address of a neighbour");
        assert_eq!(list.removed[&carl].url()?, None);

        // An error page must not pass for a list.
        let page = "<html>".to_owned();
        assert!(Allowlist::parse(&[page, String::new(), String::new()]).is_err());
        assert!(Allowlist::parse(&std::array::from_fn(|_| String::new())).is_err());
        Ok(())
    }

    #[test]
    fn goes_on_with_the_last_copy_when_the_list_cannot_be_read() -> Result<()> {
        let ann = Keys::generate().public_key();
        let folder = std::env::temp_dir().join(format!("agate-test-{ann}"));
        let (source, copy) = (folder.join("source"), folder.join("copy"));
        let update = || Allowlist::update(&source.to_string_lossy(), &copy);
        assert!(update().is_err());

        std::fs::create_dir_all(&source)?;
        std::fs::write(source.join(FILES[0]), ann.to_hex())?;
        // Without the removed keys, some of them could come back.
        assert!(update().is_err());
        std::fs::write(source.join(FILES[1]), "")?;
        std::fs::write(source.join(FILES[2]), "")?;
        let list = update()?;
        assert_eq!(list.keys, [ann].into());

        std::fs::write(source.join(FILES[0]), "half a k")?;
        assert_eq!(update()?, list);
        assert_eq!(Allowlist::load(&copy)?, list);

        std::fs::remove_dir_all(folder)?;
        Ok(())
    }
}
