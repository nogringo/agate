use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::{files, keys};

/// What someone decided by hand about the halo and the reports, published with them. Who is
/// on the list is decided with the list.
#[derive(Default, Serialize)]
pub struct Exclusions {
    /// Kept out of the halo.
    pub keys: BTreeSet<PublicKey>,
    /// On the list, but their follows count for no one.
    pub follows: BTreeSet<PublicKey>,
    /// On the list, but their reports are ignored.
    pub reports: BTreeSet<PublicKey>,
    /// The reports do not take them out of the halo.
    pub keep: BTreeSet<PublicKey>,
}

impl Exclusions {
    /// One key per line, alone or before the word `follows`, `reports` or `keep`. A missing
    /// file excludes nothing.
    pub fn load(path: &Path) -> Result<Self> {
        let text = files::read(path)?.unwrap_or_default();
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    fn parse(text: &str) -> Result<Self> {
        let mut exclusions = Self::default();
        for entry in keys::entries(text) {
            let mut words = entry.split_whitespace();
            let key = keys::key(words.next().unwrap_or_default())?;
            match (words.next(), words.next()) {
                (None, _) => exclusions.keys.insert(key),
                (Some("follows"), None) => exclusions.follows.insert(key),
                (Some("reports"), None) => exclusions.reports.insert(key),
                (Some("keep"), None) => exclusions.keep.insert(key),
                _ => {
                    bail!("`{entry}` should be a key, or a key then `follows`, `reports` or `keep`")
                }
            };
        }
        Ok(exclusions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_apart_what_was_decided_about_each_key() -> Result<()> {
        let [spammer, friend, avenger, bot] =
            std::array::from_fn(|_| Keys::generate().public_key());
        let text = format!(
            "{}  # spam\n{} follows\n{} reports\n{} keep\n",
            spammer.to_bech32()?,
            friend.to_hex(),
            avenger.to_hex(),
            bot.to_hex()
        );
        let exclusions = Exclusions::parse(&text)?;
        assert_eq!(exclusions.keys, [spammer].into());
        assert_eq!(exclusions.follows, [friend].into());
        assert_eq!(exclusions.reports, [avenger].into());
        assert_eq!(exclusions.keep, [bot].into());
        assert!(Exclusions::parse(&format!("{} engagement", friend.to_hex())).is_err());
        assert!(
            Exclusions::load(Path::new("no/such/exclusions.txt"))?
                .keys
                .is_empty()
        );
        Ok(())
    }
}
