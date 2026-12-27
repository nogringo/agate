use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};
use nostr_sdk::prelude::*;

use crate::directory::{Directory, Standing};
use crate::files;
use crate::lists::Place;

/// NIP-85, about a user.
const ASSERTION: Kind = Kind::Custom(30382);

const NAME: &str = "Agate";
const ABOUT: &str = "Says where a key stands for people who take part in Nostr in good faith and were read one by one. Rank 100: on their list. Rank 50: not read, but enough of them follow it. Rank 0: the same, but two of them or more reported it. Followers and reports only count the people on the list. A key without an assertion is unknown, which is not a no.";

/// Signs what the lists say about a key when someone asks (NIP-85), and stores nothing.
pub struct Provider {
    keys: Keys,
    website: Option<Url>,
    /// The profile only changes with the program or its options, so with a new start.
    started: Timestamp,
}

impl Provider {
    /// The file holds a secret key, nsec or hex. Without it, there is no provider.
    pub fn load(path: &Path, website: Option<Url>) -> Result<Option<Self>> {
        let Some(secret) = files::read(path)? else {
            return Ok(None);
        };
        let keys = Keys::parse(secret.trim())
            .with_context(|| format!("{} should hold a secret key", path.display()))?;
        Ok(Some(Self::new(keys, website)))
    }

    pub fn new(keys: Keys, website: Option<Url>) -> Self {
        Self {
            keys,
            website,
            started: Timestamp::now(),
        }
    }

    pub fn key(&self) -> PublicKey {
        self.keys.public_key()
    }

    /// Only signs about the keys that `filter` names in `#d`, and the profile of the provider
    /// when `filter` names its key: a filter that names no one would have everything signed.
    pub fn answer(&self, directory: &Directory, filter: &Filter) -> Result<Vec<Event>> {
        let named = filter.authors.as_ref().map(|by| by.contains(&self.key()));
        // `match_event` takes an empty set of ids for no condition at all.
        let no_id = filter.ids.as_ref().is_some_and(BTreeSet::is_empty);
        if filter.search.is_some() || named == Some(false) || no_id {
            return Ok(Vec::new());
        }
        let asked = |kind| {
            let kinds = filter.kinds.as_ref();
            kinds.is_none_or(|kinds| kinds.contains(&kind))
        };

        let mut drafts = Vec::new();
        if asked(ASSERTION) {
            let subjects = filter.generic_tags.get(&SingleLetterTag::LOWERCASE_D);
            let subjects = subjects.into_iter().flatten();
            let subjects: BTreeSet<PublicKey> = subjects
                .filter_map(|key| PublicKey::from_hex(key).ok())
                .collect();
            drafts.extend(subjects.into_iter().filter_map(|key| {
                let (standing, since) = directory.standing(&key)?;
                Some(assertion(key, standing).custom_created_at(since))
            }));
        }
        if named == Some(true) && asked(Kind::Metadata) {
            drafts.push(self.profile());
        }

        let mut events = Vec::new();
        for draft in drafts {
            let event = draft.finalize(&self.keys)?;
            if filter.match_event(&event, MatchEventOptions::new()) {
                events.push(event);
            }
        }
        Ok(events)
    }

    fn profile(&self) -> EventBuilder {
        let mut profile = Metadata::new().name(NAME).about(ABOUT);
        if let Some(website) = &self.website {
            profile = profile.website(website.clone());
        }
        EventBuilder::new(Kind::Metadata, profile.as_json()).custom_created_at(self.started)
    }
}

fn assertion(key: PublicKey, standing: Standing) -> EventBuilder {
    // The same for all of the halo: nothing shows that more followers make a cleaner key.
    let rank = match standing.place {
        Place::List => 100,
        Place::Halo => 50,
        Place::TakenOut => 0,
    };
    let results = [
        ("rank", rank),
        ("followers", standing.followers),
        ("reports_cnt_recd", standing.reporters),
    ];
    let results = results.map(|(name, value)| Tag::custom(name, [value.to_string()]));
    EventBuilder::new(ASSERTION, "")
        .tag(Tag::identifier(key.to_hex()))
        .tags(results)
}

#[cfg(test)]
mod tests {
    use nostr_lmdb::NostrLmdb;

    use super::*;
    use crate::follows::Followers;
    use crate::lists::Lists;
    use crate::lists::tests::{following, listing, reporting, rules};
    use crate::reporters::Reporters;

    #[tokio::test]
    async fn signs_about_the_keys_that_are_named_and_no_other() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [ann, bob, poster, spammer, left, stranger] = std::array::from_fn(|_| Keys::generate());
        let mut listed = listing(&[&ann, &bob]);
        let asked_to_leave = crate::allowlist::Note {
            label: "opt-out".to_owned(),
            text: "asks not to be indexed".to_owned(),
            address: None,
        };
        listed.removed.insert(left.public_key(), asked_to_leave);
        let follows = [
            following(&ann, &[&bob, &poster, &spammer, &left])?,
            following(&bob, &[&poster, &spammer, &left])?,
        ];
        let reports = [
            reporting(&ann, &poster)?,
            reporting(&ann, &spammer)?,
            reporting(&bob, &spammer)?,
        ];
        let (followers, reporters) = (
            Followers::from_lists(&follows),
            Reporters::from_reports(&reports),
        );
        let rules = rules(2);
        let lists = Lists::new(&listed, followers, reporters, &rules);
        let directory = Directory::new(&db, &lists, &Directory::default()).await?;

        let website = Url::parse("https://agate.example.com")?;
        let provider = Provider::new(Keys::generate(), Some(website));
        let answer = |filter: Filter| provider.answer(&directory, &filter);
        let about = |keys: &Keys| {
            let filter = Filter::new().kind(ASSERTION).author(provider.key());
            answer(filter.identifier(keys.public_key().to_hex()))
        };
        let says = |keys: &Keys, rank: &str, followers: &str, reports: &str| -> Result<()> {
            let assertion = about(keys)?.pop().context("no assertion")?;
            assertion.verify()?;
            let expected = [
                ["d", &keys.public_key().to_hex()],
                ["rank", rank],
                ["followers", followers],
                ["reports_cnt_recd", reports],
            ];
            let tags: Vec<&[String]> = assertion.tags.iter().map(Tag::as_slice).collect();
            assert_eq!(tags, expected);
            Ok(())
        };
        says(&bob, "100", "1", "0")?;
        says(&poster, "50", "2", "1")?;
        says(&spammer, "0", "2", "2")?;
        // Who asked to leave the list is not someone to warn about.
        assert!(about(&left)?.is_empty() && about(&stranger)?.is_empty());

        let named = Filter::new().identifier(bob.public_key().to_hex());
        assert_eq!(answer(named.clone())?.len(), 1);
        assert!(answer(named.clone().author(ann.public_key()))?.is_empty());
        assert!(answer(named.clone().kind(Kind::Metadata))?.is_empty());
        assert!(answer(named.clone().ids([]))?.is_empty());
        let later = Timestamp::now() + 60;
        assert!(answer(named.since(later))?.is_empty());
        assert!(answer(Filter::new().kind(ASSERTION))?.is_empty());
        assert!(answer(Filter::new().kind(Kind::Metadata))?.is_empty());

        let profile = answer(Filter::new().author(provider.key()))?;
        let profile = Metadata::from_json(&profile[0].content)?;
        assert_eq!(
            profile.website.as_deref(),
            Some("https://agate.example.com/")
        );

        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn needs_a_key_to_sign() -> Result<()> {
        let keys = Keys::generate();
        let path = std::env::temp_dir().join(format!("agate-test-{}.key", keys.public_key()));
        assert!(Provider::load(&path, None)?.is_none());
        std::fs::write(&path, format!("{}\n", keys.secret_key().to_secret_hex()))?;
        let provider = Provider::load(&path, None)?.context("no provider")?;
        assert_eq!(provider.key(), keys.public_key());
        std::fs::write(&path, "not a key")?;
        assert!(Provider::load(&path, None).is_err());
        std::fs::remove_file(path)?;
        Ok(())
    }
}
