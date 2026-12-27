use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use nostr_lmdb::NostrLmdb;
use nostr_sdk::prelude::*;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::directory::Directory;
use crate::provider::Provider;
use crate::store;

const KINDS: [Kind; 3] = [Kind::Metadata, Kind::RelayList, Kind::Reporting];
const MAX_LIMIT: usize = 1_000;
const MAX_FILTERS: usize = 20;
/// Bytes. A filter that names a thousand keys takes 67 KB.
const MAX_MESSAGE: usize = 256 * 1024;
const MAX_CONNECTIONS: usize = 1_000;
/// LMDB has 126 places for readers, shared with the sync that runs on the same store.
const READS_AT_ONCE: usize = 8;
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const RELOAD_EVERY: Duration = Duration::from_secs(30);

const NAME: &str = "Agate";
const DESCRIPTION: &str = "Profiles and relay lists (kinds 0 and 10002) of the people on the Agate list and in its halo, with search, and the reports (kind 1984) that the people on the list signed. Read-only, and nothing comes after EOSE. A key that is not here is unknown, which is not a no: keep another source for the others.";

struct Relay {
    db: NostrLmdb,
    store: PathBuf,
    directory: RwLock<Arc<Directory>>,
    provider: Option<Provider>,
    reads: Semaphore,
    connections: Arc<Semaphore>,
}

/// Serves the store that `agate sync` fills, which may run at the same time.
pub async fn run(
    db: NostrLmdb,
    store: &Path,
    listen: SocketAddr,
    provider: Option<Provider>,
) -> Result<()> {
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    match &provider {
        Some(provider) => eprintln!("signing assertions as {}", provider.key()),
        None => eprintln!("no key to sign assertions with"),
    }
    let relay = Relay::open(db, store, provider)?;
    eprintln!("listening on ws://{}", listener.local_addr()?);
    relay.serve(listener).await
}

impl Relay {
    fn open(db: NostrLmdb, store: &Path, provider: Option<Provider>) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            db,
            store: store.to_owned(),
            directory: RwLock::new(Arc::new(Directory::load(store)?)),
            provider,
            reads: Semaphore::new(READS_AT_ONCE),
            connections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        }))
    }

    async fn serve(self: Arc<Self>, listener: TcpListener) -> Result<()> {
        tokio::spawn(self.clone().follow_syncs());
        let router = Router::new().route("/", get(welcome)).with_state(self);
        Ok(axum::serve(listener, router).await?)
    }

    async fn follow_syncs(self: Arc<Self>) {
        let mut known = None;
        loop {
            let version = Directory::version(&self.store);
            if version != known {
                match Directory::load(&self.store) {
                    Ok(directory) => {
                        *self.directory.write().expect("no holder panics") = Arc::new(directory);
                    }
                    Err(e) => eprintln!("kept the directory as it was: {e:#}"),
                }
                known = version;
            }
            tokio::time::sleep(RELOAD_EVERY).await;
        }
    }

    /// Answers one message at a time: a client that asks a lot waits for itself.
    async fn talk(&self, mut socket: WebSocket) {
        while let Some(Ok(message)) = socket.recv().await {
            let Message::Text(message) = message else {
                continue;
            };
            for answer in self.answer(&message).await {
                let send = socket.send(Message::text(answer.as_json()));
                if !matches!(tokio::time::timeout(SEND_TIMEOUT, send).await, Ok(Ok(()))) {
                    return;
                }
            }
        }
    }

    async fn answer(&self, message: &str) -> Vec<RelayMessage<'static>> {
        let message = match ClientMessage::from_json(message) {
            Ok(message) => message,
            Err(e) => return vec![refusal(message, &format!("invalid: {e}"))],
        };
        match message {
            ClientMessage::Req {
                subscription_id,
                filters,
            } => {
                let id = subscription_id.into_owned();
                if filters.len() > MAX_FILTERS {
                    let reason = format!("invalid: more than {MAX_FILTERS} filters");
                    return vec![RelayMessage::closed(id, reason)];
                }
                let filters = filters.into_iter().map(|filter| filter.into_owned());
                match self.find(filters).await {
                    Ok(events) => {
                        let events = events.into_iter();
                        let events = events.map(|event| RelayMessage::event(id.clone(), event));
                        events.chain([RelayMessage::eose(id.clone())]).collect()
                    }
                    Err(e) => {
                        eprintln!("could not answer: {e:#}");
                        let reason = "error: could not answer";
                        vec![RelayMessage::closed(id, reason)]
                    }
                }
            }
            ClientMessage::Event(event) => {
                let reason = "blocked: this relay is read-only";
                vec![RelayMessage::ok(event.id, false, reason)]
            }
            ClientMessage::Count {
                subscription_id, ..
            } => {
                let reason = "unsupported: this relay does not count";
                vec![RelayMessage::closed(subscription_id.into_owned(), reason)]
            }
            ClientMessage::NegOpen { .. } | ClientMessage::NegMsg { .. } => {
                vec![RelayMessage::notice("unsupported: no negentropy here")]
            }
            // Nothing is sent after EOSE, so there is no subscription to close.
            ClientMessage::Close(_) | ClientMessage::NegClose { .. } | ClientMessage::Auth(_) => {
                Vec::new()
            }
        }
    }

    fn description(&self) -> String {
        let Some(provider) = &self.provider else {
            return DESCRIPTION.to_owned();
        };
        let key = provider.key();
        format!(
            "{DESCRIPTION} Name keys in #d to get trusted assertions about them (NIP-85, kind 30382), signed on request by {key}."
        )
    }

    /// NIP-11.
    fn information(&self) -> Value {
        let mut nips = vec![1, 11, 50];
        nips.extend(self.provider.is_some().then_some(85));
        json!({
            "name": NAME,
            "description": self.description(),
            "supported_nips": nips,
            "version": env!("CARGO_PKG_VERSION"),
            "limitation": {
                "max_message_length": MAX_MESSAGE,
                "max_limit": MAX_LIMIT,
                "default_limit": MAX_LIMIT,
                "restricted_writes": true,
            },
        })
    }

    async fn find(&self, filters: impl Iterator<Item = Filter>) -> Result<Vec<Event>> {
        let directory = self.directory.read().expect("no holder panics").clone();
        let _turn = self.reads.acquire().await?;
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for filter in filters {
            let signed = match &self.provider {
                Some(provider) => provider.answer(&directory, &filter)?,
                None => Vec::new(),
            };
            let limit = filter.limit.unwrap_or(MAX_LIMIT).min(MAX_LIMIT);
            let mut events = matching(&self.db, &directory, filter, limit).await?;
            if !signed.is_empty() {
                events.extend(signed);
                events.sort_unstable();
                events.truncate(limit);
            }
            found.extend(events.into_iter().filter(|event| seen.insert(event.id)));
        }
        Ok(found)
    }
}

async fn matching(
    db: &NostrLmdb,
    directory: &Directory,
    mut filter: Filter,
    limit: usize,
) -> Result<Vec<Event>> {
    filter.limit = None;
    let mut kinds = BTreeSet::from(KINDS);
    if let Some(asked) = &filter.kinds {
        kinds.retain(|kind| asked.contains(kind));
    }
    let search = filter.search.take();
    if search.is_some() {
        kinds.retain(|kind| *kind == Kind::Metadata);
    }
    // The store takes an empty set for no condition at all.
    let empty = kinds.is_empty()
        || filter.ids.as_ref().is_some_and(BTreeSet::is_empty)
        || filter.authors.as_ref().is_some_and(BTreeSet::is_empty);
    if limit == 0 || empty {
        return Ok(Vec::new());
    }
    filter.kinds = Some(kinds);

    let keep = |event: &Event| directory.vouches(event) && !event.is_expired();
    let Some(search) = search else {
        return store::newest(db, filter, limit, keep).await;
    };

    let mut people = directory.search(&search);
    if let Some(authors) = filter.authors.take() {
        people.retain(|key| authors.contains(key));
    }
    let mut events = Vec::new();
    for keys in people.chunks(limit.max(store::SMALLEST_PAGE)) {
        let profiles = db.query(filter.clone().authors(keys.iter().copied()));
        let profiles = profiles.await?.into_iter().filter(keep);
        let mut profiles: HashMap<PublicKey, Event> =
            profiles.map(|profile| (profile.pubkey, profile)).collect();
        events.extend(keys.iter().filter_map(|key| profiles.remove(key)));
        if events.len() >= limit {
            break;
        }
    }
    events.truncate(limit);
    Ok(events)
}

/// A client waits for an answer to its request, even to one that makes no sense.
fn refusal(message: &str, reason: &str) -> RelayMessage<'static> {
    let request: Option<(String, String)> = serde_json::from_str::<Vec<Value>>(message)
        .ok()
        .and_then(|parts| {
            let mut parts = parts.iter().map(Value::as_str);
            Some((parts.next()??.to_owned(), parts.next()??.to_owned()))
        });
    match request {
        Some((verb, id)) if verb == "REQ" => RelayMessage::closed(SubscriptionId::new(id), reason),
        _ => RelayMessage::notice(reason),
    }
}

async fn welcome(
    State(relay): State<Arc<Relay>>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Ok(upgrade) = upgrade {
        let Ok(place) = relay.connections.clone().try_acquire_owned() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let upgrade = upgrade
            .max_message_size(MAX_MESSAGE)
            .max_frame_size(MAX_MESSAGE);
        return upgrade.on_upgrade(async move |socket| {
            relay.talk(socket).await;
            drop(place);
        });
    }
    let accept = headers.get(header::ACCEPT).and_then(|a| a.to_str().ok());
    if accept.is_some_and(|accept| accept.contains("application/nostr+json")) {
        let headers = [
            (header::CONTENT_TYPE, "application/nostr+json"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ];
        return (headers, relay.information().to_string()).into_response();
    }
    let description = relay.description();
    format!("{description}\n\nThis is a Nostr relay: open it with a Nostr client.\n")
        .into_response()
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::follows::Followers;
    use crate::lists::Lists;
    use crate::lists::tests::{following, listing, rules};
    use crate::reporters::Reporters;

    fn ids(answers: &[RelayMessage]) -> Vec<EventId> {
        let events = answers.iter().filter_map(|answer| match answer {
            RelayMessage::Event { event, .. } => Some(event.id),
            _ => None,
        });
        events.collect()
    }

    #[tokio::test]
    async fn serves_who_the_lists_know_and_the_reports_of_the_list() -> Result<()> {
        let path =
            std::env::temp_dir().join(format!("agate-test-{}", Keys::generate().public_key()));
        let db = NostrLmdb::open(&path).await?;
        let [seed, creator, avenger, poster, stranger] = std::array::from_fn(|_| Keys::generate());

        let named = |keys: &Keys, name: &str| {
            let profile = Metadata::new().name(name).as_json();
            EventBuilder::new(Kind::Metadata, profile).finalize(keys)
        };
        let report = |by: &Keys, reason: &str| {
            EventBuilder::new(Kind::Reporting, reason)
                .tag(Tag::public_key(stranger.public_key()))
                .finalize(by)
        };
        let note = EventBuilder::new(Kind::TextNote, "hi").finalize(&creator)?;
        let (kept, taken_back) = (report(&seed, "spam")?, report(&seed, "mistake")?);
        let deletion = EventBuilder::new(Kind::EventDeletion, "")
            .tags([Tag::event(taken_back.id), Tag::parse(["k", "1984"])?])
            .finalize(&seed)?;
        let (creators, posters) = (named(&creator, "Dusk")?, named(&poster, "dusky")?);
        let relays = EventBuilder::new(Kind::RelayList, "").finalize(&creator)?;
        for event in [
            &note,
            &creators,
            &posters,
            &relays,
            &named(&stranger, "Dusk")?,
            &kept,
            &taken_back,
            &deletion,
            &report(&avenger, "revenge")?,
            &report(&stranger, "noise")?,
        ] {
            db.save_event(event).await?;
        }
        let mut rules = rules(1);
        rules.exclusions.reports.insert(avenger.public_key());
        let listed = listing(&[&seed, &creator, &avenger]);
        let followers = Followers::from_lists(&[following(&creator, &[&poster])?]);
        let lists = Lists::new(&listed, followers, Reporters::default(), &rules);
        let directory = Directory::new(&db, &lists, &Directory::default()).await?;
        directory.save(&path)?;
        assert_eq!(Directory::load(&path)?, directory);

        let service = Keys::generate();
        let provider = Provider::new(service.clone(), None);
        let relay = Relay::open(db, &path, Some(provider))?;
        let ask = async |filter: Value| {
            let answers = relay.answer(&json!(["REQ", "a", filter]).to_string()).await;
            let eose = RelayMessage::eose(SubscriptionId::new("a"));
            assert_eq!(answers.last(), Some(&eose));
            ids(&answers)
        };
        let authors = [&creator, &poster, &stranger].map(|keys| keys.public_key().to_hex());

        let profiles = ask(json!({ "kinds": [0], "authors": authors })).await;
        assert_eq!(profiles.len(), 2);
        assert!(profiles.contains(&creators.id) && profiles.contains(&posters.id));
        let found = ask(json!({ "kinds": [10002] })).await;
        assert_eq!(found, [relays.id]);
        let about = json!({ "kinds": [1984], "#p": [stranger.public_key().to_hex()] });
        assert_eq!(ask(about).await, [kept.id]);

        assert_eq!(ask(json!({ "ids": [note.id.to_hex()] })).await, []);
        assert_eq!(ask(json!({ "kinds": [1, 7] })).await, []);
        assert_eq!(ask(json!({ "kinds": [0], "authors": [] })).await, []);
        assert_eq!(ask(json!({})).await.len(), 4);
        assert_eq!(ask(json!({ "limit": 2 })).await.len(), 2);
        assert_eq!(ask(json!({ "limit": 0 })).await, []);

        let search = ask(json!({ "kinds": [0, 1], "search": "dusk" })).await;
        assert_eq!(search, [creators.id, posters.id]);
        let search = ask(json!({ "search": "DUSK", "authors": authors[1..] })).await;
        assert_eq!(search, [posters.id]);
        let search = ask(json!({ "search": "dusk", "limit": 1 })).await;
        assert_eq!(search, [creators.id]);
        assert_eq!(ask(json!({ "kinds": [1984], "search": "spam" })).await, []);

        let named = [&creator, &poster, &stranger].map(|keys| keys.public_key().to_hex());
        let about = |limit: usize| json!({ "kinds": [30382], "#d": named, "limit": limit });
        let assertions = ask(about(10)).await;
        assert_eq!(assertions.len(), 2);
        assert_eq!(ask(about(10)).await, assertions);
        assert_eq!(ask(about(1)).await, assertions[..1]);
        assert_eq!(ask(json!({ "kinds": [30382] })).await, []);
        let service = json!({ "authors": [service.public_key().to_hex()] });
        assert_eq!(ask(service).await.len(), 1);

        let refused = relay.answer(&json!(["EVENT", kept]).to_string()).await;
        assert!(matches!(
            refused[..],
            [RelayMessage::Ok { status: false, .. }]
        ));
        let nonsense = relay.answer(r#"["REQ", "b", {"kinds": "all"}]"#).await;
        assert!(matches!(nonsense[..], [RelayMessage::Closed { .. }]));
        assert!(matches!(
            relay.answer("hello").await[..],
            [RelayMessage::Notice(_)]
        ));

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(relay.clone().serve(listener));

        let client = Client::default();
        let url = RelayUrl::parse(&format!("ws://{address}"))?;
        client.add_relay(&url).await?;
        client.connect().and_wait(Duration::from_secs(5)).await;
        let request = HashMap::from([(&url, Filter::new().kind(Kind::Reporting))]);
        let mut stream = client.stream_events(request).await?;
        let (_, received) = stream.next().await.context("no event")?;
        assert_eq!(received?, kept);
        client.shutdown().await;

        let mut stream = TcpStream::connect(address).await?;
        let request = "GET / HTTP/1.1\r\nHost: agate\r\nAccept: application/nostr+json\r\nConnection: close\r\n\r\n";
        stream.write_all(request.as_bytes()).await?;
        let mut response = String::new();
        stream.read_to_string(&mut response).await?;
        assert!(response.contains("access-control-allow-origin: *"));
        assert!(response.contains(r#""supported_nips":[1,11,50,85]"#));

        server.abort();
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
