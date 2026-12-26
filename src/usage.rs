use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use anyhow::Result;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde::Serialize;

use crate::outbox::reachable;
use crate::store;

/// A name that fewer people use is counted and not shown, since it could point at one of them.
pub const MIN_PEOPLE: usize = 5;

/// The lists that name relays for one thing. The one of NIP-65 names them for two.
const RELAY_LISTS: [(Kind, RelayUse); 4] = [
    (Kind::InboxRelays, RelayUse::Messages),
    (Kind::SearchRelays, RelayUse::Search),
    (Kind::Custom(10012), RelayUse::Favorites),
    (Kind::MlsKeyPackageRelays, RelayUse::Groups),
];
const SERVER_LISTS: [(Kind, ServerUse); 2] = [
    (Kind::BlossomServerList, ServerUse::Files),
    // https://openspecs.uid.ovh/spec/npub1kg4sdvz3l4fr99n2jdz2vdxe2mpacva87hkdetv76ywacsfq5leqquw5te/bud-inbox-servers
    (Kind::Custom(11708), ServerUse::Inbox),
];

/// The kinds of the lists where people name relays and servers.
pub fn lists() -> Vec<Kind> {
    let relays = RELAY_LISTS.map(|(kind, _)| kind);
    let servers = SERVER_LISTS.map(|(kind, _)| kind);
    [&[Kind::RelayList], &relays[..], &servers[..]].concat()
}

/// What someone names a relay for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayUse {
    /// To publish (NIP-65).
    Write,
    /// To read what names them (NIP-65).
    Read,
    /// To receive private messages (NIP-17).
    Messages,
    Search,
    /// To browse (NIP-51).
    Favorites,
    /// To be added to encrypted groups: where their key packages are.
    Groups,
}

/// What someone names a Blossom server for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerUse {
    /// To keep their own files (BUD-03).
    Files,
    /// To receive the files that others send them.
    Inbox,
}

/// What each person names, once each.
pub type Named<T> = BTreeMap<PublicKey, BTreeSet<T>>;

/// What the people on the list say they use, from their latest events. No one has to use what
/// they name, and apps fill some of it for them.
#[derive(Default)]
pub struct Usage {
    pub relays: BTreeMap<RelayUse, Named<RelayUrl>>,
    /// Blossom servers, by host.
    pub servers: BTreeMap<ServerUse, Named<String>>,
    pub lightning: BTreeMap<PublicKey, LightningAddress>,
    pub nip05: BTreeMap<PublicKey, Nip05Address>,
}

/// https://github.com/lnurl/luds/blob/luds/16.md
#[derive(Clone, Debug, PartialEq)]
pub struct LightningAddress {
    name: String,
    domain: String,
}

impl fmt::Display for LightningAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.domain)
    }
}

impl LightningAddress {
    pub fn parse(address: &str) -> Option<Self> {
        let address = address.trim().to_lowercase();
        let (name, domain) = address.split_once('@')?;
        let allowed = |c: char| c.is_ascii_alphanumeric() || "-_.+".contains(c);
        let valid = !name.is_empty() && name.chars().all(allowed);
        valid.then_some(Self {
            name: name.to_owned(),
            domain: nip05_at("_", domain)?.domain().to_owned(),
        })
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// Where a wallet asks how to pay it.
    pub fn url(&self) -> Url {
        let url = format!("https://{}/.well-known/lnurlp/{}", self.domain, self.name);
        Url::parse(&url).expect("the name and the domain are checked")
    }
}

impl Usage {
    pub async fn load(db: &NostrLmdb, people: &BTreeSet<PublicKey>) -> Result<Self> {
        let mut usage = Self::default();
        let people: Vec<PublicKey> = people.iter().copied().collect();
        for keys in people.chunks(store::PROFILES_AT_ONCE) {
            for (key, profile) in store::profiles(db, keys).await? {
                usage.introduce(key, &profile);
            }
            let lists = Filter::new().kinds(lists()).authors(keys.to_vec());
            store::scan(db, lists, |list| usage.add(&list)).await?;
        }
        Ok(usage)
    }

    fn introduce(&mut self, key: PublicKey, profile: &Metadata) {
        let lightning = profile.lud16.as_deref().and_then(LightningAddress::parse);
        self.lightning
            .extend(lightning.map(|address| (key, address)));
        let nip05 = profile.nip05.as_deref().and_then(|address| {
            let (name, domain) = address.trim().split_once('@').unwrap_or(("_", address));
            nip05_at(name, domain)
        });
        self.nip05.extend(nip05.map(|address| (key, address)));
    }

    fn add(&mut self, list: &Event) {
        if list.kind == Kind::RelayList {
            let sides = [
                (RelayUse::Write, RelayMetadata::Read),
                (RelayUse::Read, RelayMetadata::Write),
            ];
            for (side, other) in sides {
                let relays = nip65::extract_relay_list(list);
                let relays = relays.filter(|(_, marker)| *marker != Some(other));
                self.add_relays(side, list.pubkey, relays.map(|(relay, _)| relay));
            }
        }
        for (_, what_for) in RELAY_LISTS.iter().filter(|(kind, _)| *kind == list.kind) {
            let relays = values(list, "relay").filter_map(|url| RelayUrl::parse(url).ok());
            self.add_relays(*what_for, list.pubkey, relays);
        }
        for (_, what_for) in SERVER_LISTS.iter().filter(|(kind, _)| *kind == list.kind) {
            self.add_servers(*what_for, list);
        }
    }

    fn add_relays(
        &mut self,
        what_for: RelayUse,
        by: PublicKey,
        relays: impl Iterator<Item = RelayUrl>,
    ) {
        let relays: BTreeSet<RelayUrl> = relays.filter(reachable).collect();
        if !relays.is_empty() {
            self.relays.entry(what_for).or_default().insert(by, relays);
        }
    }

    fn add_servers(&mut self, what_for: ServerUse, list: &Event) {
        let servers = values(list, "server").filter_map(|url| {
            let url = Url::parse(url).ok()?;
            let host = url.domain().filter(|host| host.contains('.'))?;
            (url.scheme() == "https").then(|| host.to_owned())
        });
        let servers: BTreeSet<String> = servers.collect();
        if !servers.is_empty() {
            let named = self.servers.entry(what_for).or_default();
            named.insert(list.pubkey, servers);
        }
    }

    /// The relays that enough people name to be shown, and so to be tested.
    pub fn shared_relays(&self) -> BTreeSet<&RelayUrl> {
        self.relays.values().flat_map(shared).collect()
    }

    /// The same for the Blossom servers.
    pub fn shared_servers(&self) -> BTreeSet<&String> {
        self.servers.values().flat_map(shared).collect()
    }
}

fn values<'a>(list: &'a Event, name: &'static str) -> impl Iterator<Item = &'a str> {
    let tags = list.tags.iter().filter(move |tag| tag.kind() == name);
    tags.filter_map(|tag| Some(tag.content()?.trim()))
}

fn shared<T: Ord>(named: &Named<T>) -> impl Iterator<Item = &T> {
    let mut people: BTreeMap<&T, usize> = BTreeMap::new();
    for name in named.values().flatten() {
        *people.entry(name).or_default() += 1;
    }
    let shared = people.into_iter().filter(|(_, n)| *n >= MIN_PEOPLE);
    shared.map(|(name, _)| name)
}

fn nip05_at(name: &str, domain: &str) -> Option<Nip05Address> {
    let domain = domain.trim().to_lowercase();
    let address = Nip05Address::parse(&format!("{name}@{domain}")).ok()?;
    domain.contains('.').then_some(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_addresses_that_people_give() -> Result<()> {
        let key = Keys::generate().public_key();
        let read = |profile: &str| -> Result<Usage> {
            let mut usage = Usage::default();
            usage.introduce(key, &Metadata::from_json(profile)?);
            Ok(usage)
        };
        let usage = read(r#"{"lud16":" Ann@Wallet.example","nip05":"Ann.B@Names.Example"}"#)?;
        assert_eq!(
            usage.lightning[&key].url().as_str(),
            "https://wallet.example/.well-known/lnurlp/ann"
        );
        assert_eq!(usage.nip05[&key].to_string(), "Ann.B@names.example");
        let usage = read(r#"{"lud16":"ann","nip05":"names.example"}"#)?;
        assert!(usage.lightning.is_empty());
        assert_eq!(usage.nip05[&key].to_string(), "_@names.example");
        for nowhere in [
            "ann@localhost",
            "ann@127.0.0.1",
            "ann@a.example:80",
            "../x@a.example",
            "@ann",
            "",
        ] {
            let usage = read(&format!(r#"{{"lud16":"{nowhere}","nip05":"{nowhere}"}}"#))?;
            assert!(usage.lightning.is_empty(), "{nowhere}");
            assert!(usage.nip05.is_empty(), "{nowhere}");
        }
        Ok(())
    }

    #[test]
    fn tells_apart_what_relays_and_servers_are_named_for() -> Result<()> {
        let ann = Keys::generate();
        let key = ann.public_key();
        let mut usage = Usage::default();
        let mut add = |kind, tags: &[&[&str]]| -> Result<()> {
            let tags = tags.iter().map(|tag| Tag::parse(tag.iter().copied()));
            let tags = tags.collect::<Result<Vec<_>, _>>()?;
            usage.add(&EventBuilder::new(kind, "").tags(tags).finalize(&ann)?);
            Ok(())
        };
        add(
            Kind::RelayList,
            &[
                &["r", "wss://both.example"],
                &["r", "wss://out.example", "write"],
                &["r", "wss://in.example", "read"],
            ],
        )?;
        add(
            Kind::InboxRelays,
            &[
                &["relay", "wss://dm.example/"],
                &["relay", "ws://plain.example"],
                &["relay", "dm"],
            ],
        )?;
        add(Kind::SearchRelays, &[&["relay", "wss://192.168.1.10"]])?;
        add(
            Kind::BlossomServerList,
            &[
                &["server", "https://Files.example/"],
                &["server", "https://files.example/ann"],
                &["server", "http://plain.example"],
                &["server", "https://192.168.1.10"],
                &["server", "files"],
            ],
        )?;
        add(Kind::Custom(11708), &[&["server", "https://inbox.example"]])?;

        let relays = |what_for| -> Vec<&str> {
            let relays = usage.relays[&what_for][&key].iter();
            relays
                .map(RelayUrl::as_str_without_trailing_slash)
                .collect()
        };
        assert_eq!(
            relays(RelayUse::Write),
            ["wss://both.example", "wss://out.example"]
        );
        assert_eq!(
            relays(RelayUse::Read),
            ["wss://both.example", "wss://in.example"]
        );
        assert_eq!(relays(RelayUse::Messages), ["wss://dm.example"]);
        // No one else can reach the only relay of that list.
        assert!(!usage.relays.contains_key(&RelayUse::Search));
        let servers = |what_for| usage.servers[&what_for][&key].iter().collect::<Vec<_>>();
        assert_eq!(servers(ServerUse::Files), ["files.example"]);
        assert_eq!(servers(ServerUse::Inbox), ["inbox.example"]);
        assert!(usage.shared_relays().is_empty());
        Ok(())
    }
}
