use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};
use nostr_sdk::prelude::*;

use crate::files;

/// The keys that a file names, one npub or hex key per line. A missing file names no one.
pub fn load(path: &Path) -> Result<BTreeSet<PublicKey>> {
    let text = files::read(path)?.unwrap_or_default();
    parse(&text).with_context(|| format!("in {}", path.display()))
}

pub fn parse(text: &str) -> Result<BTreeSet<PublicKey>> {
    entries(text).map(key).collect()
}

/// The lines of a file of keys, without the blank ones and what follows a `#`.
pub fn entries(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|entry| !entry.is_empty())
}

pub fn key(text: &str) -> Result<PublicKey> {
    PublicKey::parse(text).with_context(|| format!("{text} is not a public key"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_npub_and_hex_keys_around_comments() -> Result<()> {
        let (ann, bob) = (Keys::generate().public_key(), Keys::generate().public_key());
        let text = format!(
            "# Moderators\n{}  # Ann\n\n{}\n",
            ann.to_bech32()?,
            bob.to_hex()
        );
        assert_eq!(parse(&text)?, [ann, bob].into());
        assert!(parse("npub1notakey").is_err());
        assert!(load(Path::new("no/such/moderators.txt"))?.is_empty());
        Ok(())
    }
}
