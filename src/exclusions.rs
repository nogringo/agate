use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, bail};
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::seeds;

/// What someone decided by hand, published with the seeds: keys get on the lists on their
/// own, and these are the ones that were taken back out.
#[derive(Default, Serialize)]
pub struct Exclusions {
    /// Off every list and out of the network, with all that the seeds reach only through them.
    pub keys: BTreeSet<PublicKey>,
    /// Keep their place on the lists, but their engagement counts for no one.
    pub engagement: BTreeSet<PublicKey>,
    /// Off the list of reporters, and off it only. Their reports confirm no one else's.
    pub reports: BTreeSet<PublicKey>,
}

impl Exclusions {
    /// One key per line, as for the seeds. The word `engagement` after a key leaves it its
    /// place and only stops its engagement from counting, and the word `reports` only takes
    /// it off the reporters. A missing file excludes nothing.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).with_context(|| format!("in {}", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    fn parse(text: &str) -> Result<Self> {
        let mut exclusions = Self::default();
        for entry in seeds::entries(text) {
            let mut words = entry.split_whitespace();
            let key = seeds::key(words.next().unwrap_or_default())?;
            match (words.next(), words.next()) {
                (None, _) => exclusions.keys.insert(key),
                (Some("engagement"), None) => exclusions.engagement.insert(key),
                (Some("reports"), None) => exclusions.reports.insert(key),
                _ => bail!("`{entry}` should be a key, or a key then `engagement` or `reports`"),
            };
        }
        Ok(exclusions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_a_key_taken_out_from_one_that_only_loses_its_engagement_or_its_reports() -> Result<()>
    {
        let [spammer, seller, avenger] = std::array::from_fn(|_| Keys::generate().public_key());
        let text = format!(
            "{}  # spam\n{} engagement\n{} reports\n",
            spammer.to_bech32()?,
            seller.to_hex(),
            avenger.to_hex()
        );
        let exclusions = Exclusions::parse(&text)?;
        assert_eq!(exclusions.keys, BTreeSet::from([spammer]));
        assert_eq!(exclusions.engagement, BTreeSet::from([seller]));
        assert_eq!(exclusions.reports, BTreeSet::from([avenger]));
        assert!(Exclusions::parse(&format!("{} works", seller.to_hex())).is_err());
        assert!(
            Exclusions::load(Path::new("no/such/exclusions.txt"))?
                .keys
                .is_empty()
        );
        Ok(())
    }
}
