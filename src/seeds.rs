use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, bail};
use nostr_sdk::prelude::*;

/// The keys the network starts from: one npub or hex key per line, and `#` opens a comment.
pub fn load(path: &Path) -> Result<Vec<PublicKey>> {
    let how = "the network starts from keys you choose, write one npub per line";
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => bail!("{} is missing: {how}", path.display()),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let seeds = parse(&text).with_context(|| format!("in {}", path.display()))?;
    if seeds.is_empty() {
        bail!("{} names no key: {how}", path.display());
    }
    Ok(seeds)
}

/// The keys whose opinions on the reports show with their name, wherever they stand. Same format
/// as the seeds, and a missing file names no one.
pub fn moderators(path: &Path) -> Result<BTreeSet<PublicKey>> {
    let keys = match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).with_context(|| format!("in {}", path.display()))?,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    Ok(keys.into_iter().collect())
}

fn parse(text: &str) -> Result<Vec<PublicKey>> {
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
        let text = format!("# Seeds\n{}  # Ann\n\n{}\n", ann.to_bech32()?, bob.to_hex());
        assert_eq!(parse(&text)?, [ann, bob]);
        assert!(parse("npub1notakey").is_err());
        assert!(moderators(Path::new("no/such/moderators.txt"))?.is_empty());
        Ok(())
    }
}
