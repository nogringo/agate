use anyhow::Result;
use clap::ValueEnum;
use nostr_sdk::prelude::*;

use crate::index::{COMMENT, CONFIRMATION, ISSUE, PATCH, PULL_REQUEST, REACTION, REPLY, ZAP};

const VIEWER: &str = "https://njump.me";
const SPEC_VIEWER: &str = "https://openspecs.uid.ovh/spec";

/// A list of keys, named after the kind of work that earns a place on it.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum List {
    Articles,
    Specs,
    Themes,
    Repos,
    Wiki,
    Apps,
    Reporters,
}

impl List {
    pub const ALL: [List; 7] = [
        List::Articles,
        List::Specs,
        List::Themes,
        List::Repos,
        List::Wiki,
        List::Apps,
        List::Reporters,
    ];

    pub fn kind(self) -> Kind {
        match self {
            List::Articles => Kind::LongFormTextNote,
            List::Specs => Kind::from_u16(30817),
            List::Themes => Kind::from_u16(36767),
            List::Repos => Kind::GitRepoAnnouncement,
            // NIP-54.
            List::Wiki => Kind::from_u16(30818),
            // Software applications. NIP-89 handlers are mostly DVM announcements.
            List::Apps => Kind::from_u16(32267),
            List::Reporters => Kind::Reporting,
        }
    }

    /// Names the list in file names and JSON keys.
    pub fn id(self) -> &'static str {
        match self {
            List::Repos => "repos",
            List::Wiki => "wiki",
            _ => self.plural(),
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            List::Articles => "articles",
            List::Specs => "specs",
            List::Themes => "themes",
            List::Repos => "repositories",
            List::Wiki => "wiki articles",
            List::Apps => "apps",
            List::Reporters => "reports",
        }
    }

    pub fn people(self) -> &'static str {
        match self {
            List::Articles => "article authors",
            List::Specs => "spec authors",
            List::Themes => "theme creators",
            List::Repos => "git developers",
            List::Wiki => "wiki authors",
            List::Apps => "app developers",
            List::Reporters => "reporters",
        }
    }

    /// What other keys do that earns a place on the list.
    pub fn actions(self) -> &'static [usize] {
        match self {
            List::Reporters => &[CONFIRMATION],
            List::Repos => &[ISSUE, PATCH, PULL_REQUEST, COMMENT, REPLY, REACTION, ZAP],
            _ => &[COMMENT, REPLY, REACTION, ZAP],
        }
    }

    /// The keys that count, as in "at least 2 independent keys of the network confirming
    /// their reports".
    pub fn counted(self, min_engagers: usize) -> String {
        let keys = match min_engagers {
            1 => "1 key".to_owned(),
            n => format!("{n} independent keys"),
        };
        match self {
            List::Reporters => format!("{keys} of the network confirming their reports"),
            _ => format!(
                "{keys} of the network, from outside their own group, engaging with their {}",
                self.plural()
            ),
        }
    }

    /// The keys that do not count. A report that a key outside the network confirms only
    /// keeps a count of it.
    pub fn set_aside(self) -> &'static str {
        match self {
            List::Reporters => "Own group",
            _ => "Not in the network, or own group",
        }
    }

    /// Where a human can read the work. For a report it is the profile of the key reported.
    pub fn url(self, work: &Coordinate) -> Result<String> {
        if self == List::Reporters {
            let reported = PublicKey::from_hex(&work.identifier)?;
            return Ok(format!("{VIEWER}/{}", reported.to_bech32()?));
        }
        let slug = |c: char| c.is_ascii_alphanumeric() || "-._~".contains(c);
        if self == List::Specs && work.identifier.chars().all(slug) {
            let npub = work.public_key.to_bech32()?;
            return Ok(format!("{SPEC_VIEWER}/{npub}/{}", work.identifier));
        }
        let naddr = Nip19Coordinate::new(work.clone(), []).to_bech32()?;
        Ok(format!("{VIEWER}/{naddr}"))
    }
}
