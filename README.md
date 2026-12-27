# Agate

Agate publishes two lists of Nostr public keys: people who take part in good faith, read one by one, and the people they follow. A relay, a push server, a Blossom server or a client downloads them and decides on its own whether to let an event, a blob or a notification through.

## Why

A web of trust built from follows measures how close someone is to you, but apps use it to judge whether a stranger is legitimate. Filter with it and you miss the strangers worth hearing from: the first comment from someone implementing your spec, a mail from a new sender. Do not filter and you get the spam.

Follows cannot see someone who just arrived and behaves well. Reading what they signed can. So Agate starts from people whose public activity was read, whether or not anyone follows them, and lets their follows reach the others.

## Lists

**The list** holds the keys of [nostr-allowlist](https://github.com/nogringo/nostr-allowlist). They were read one by one, and each is there with a reason and the address of an event that shows it. What gets a key on the list or off it is decided and written down in that repository, not here.

**The halo** holds the keys that at least two people on the list follow, and that are not on it themselves. A key that two people on the list reported is taken out. No one read them. Being in the halo is a piece of information, and each app decides what it is worth: every key comes with the number of people on the list who follow it, for the apps that want to ask for more.

The halo brings no one in and has no halo itself: a few steps would take in all of Nostr.

A key that is in neither is unknown, and unknown is not a no.

### Why two followers

On 2026-12-24, the list had 18,949 keys and its halo about 64,700. Asking for ten followers instead of two would leave 18,300 keys, and nothing shows that they are cleaner: the reports had taken out 3.0% of the keys with ten followers or more, against 1.6% of those with two or more. A higher bar mostly loses the people who are less known.

That day, 217 keys of the list were followed by no one else on it. They are the people that a list made from follows alone would miss.

## Using them

- The list: [`pubkeys.txt`](https://raw.githubusercontent.com/nogringo/nostr-allowlist/main/pubkeys.txt), one hex key per line.
- The halo: `data/halo.json` on the website, an object that gives each hex key its number of followers on the list.
- Both at once, without downloading anything: the [relay](#relay), which also signs [assertions](#assertions) for the apps that support NIP-85.

An app can download both and look keys up on its own side. On 2026-12-24, the list was 1.2 MB and the halo 4.5 MB, or 0.7 MB and 2.4 MB compressed. Each app decides what to do with a key that is in neither: for example a push server stays quiet, and a comment shows collapsed.

Agate does not replace a follow-based web of trust: keep yours for the home feed, and use Agate for the strangers who come to you.

## Proofs

No one has to take Agate's word for it. A key on the list comes with its reason and the event that shows it. A key in the halo comes with the follow lists (`kind:3`) that name it, signed by people on the list, and a key taken out of it with the reports (`kind:1984`). With the list, the exclusions and a few requests to relays, anyone can build the halo again and compare.

## Exclusions

A key that was taken off the list, named in [`removed.txt`](https://github.com/nogringo/nostr-allowlist/blob/main/removed.txt), never comes back through the halo, however many people follow it.

The other exclusions are in `exclusions.txt`, published with the halo, and each one is decided by hand:

```
npub1... # spam, kept out of the halo
npub1... follows # on the list, but follows back everyone who follows them
npub1... reports # on the list, but reports people who did nothing wrong
npub1... keep # stays in the halo, the reports on it are wrong
```

A key alone stays out of the halo. A key followed by the word `follows` keeps its place on the list, but its follows count for no one. A key followed by the word `reports` keeps its place too, and its reports are ignored. To do both, write the key on two lines. A key followed by the word `keep` stays in the halo whatever the reports, as long as two people on the list follow it. Without the file, only the removed keys are excluded.

To take a key off the list itself, open an issue on nostr-allowlist.

## Reports

Anyone can send a hundred reports, so Agate only reads those (`kind:1984`) signed by people on the list. Two people on the list who follow a key put it in the halo, and two who report it take it out, whatever their reasons and however many people follow it. Several reports by the same person count as one, and a report that its author deleted no longer counts.

Reports take no one off the list: people there were read, and a report is a reason to read them again. So someone taken out of the halo by mistake has two ways back: being read and put on the list, or a `keep` in the exclusions.

The Moderation page of the website shows the reports about people on the list, in the halo, or taken out of it.

A report can be wrong, so anyone can say there whether it is justified. An opinion puts no one in or out by itself: that stays a decision made by hand, and the opinions are there to help it.

An opinion is a label (NIP-32, `kind:1985`), so any client can sign one:

```json
{
  "kind": 1985,
  "tags": [
    ["L", "ovh.uid.agate.report"],
    ["l", "unjustified", "ovh.uid.agate.report"],
    ["e", "<id of the report>", "wss://agate.uid.ovh"]
  ],
  "content": "They only disagree."
}
```

The label is `justified`, `unjustified` or `unsure`, and the content says why, or nothing. It can name several reports. The last opinion of a key on a report replaces the ones before, and no one judges a report that they signed or that is about them. What a key reported several times for the same reason is one report, and an opinion on one of its events is about all of it.

The opinions of the people on the list are shown with their names. Those of the other keys are only counted, apart, since one person can hold many keys.

Agate can also have moderators: keys chosen by hand, whose opinions are shown with their names wherever they stand, apart from those of the list. A moderator can be an AI, and then its profile has to say so. It has no more power than anyone else: a report that only a moderator answered still waits for the people on the list.

## Gaps

- **A stranger waits.** Someone who is not on the list and whom fewer than two people on it follow stays unknown until somebody reads them.
- **Following is not vouching.** People follow to keep an eye on someone, or to follow back. Two people on the list who follow back everyone are enough to put any key in the halo, and `follows` in the exclusions is the way to stop it.
- **Reporting can be wrong.** Two people on the list are enough to take any key out of the halo, a well-known one too. `keep` and `reports` in the exclusions are the ways to correct it.
- **Some people on the list publish no follow list.** They bring no one into the halo. On 2026-12-24, no follow was found for 5,805 of the 18,949 keys.
- **Follow lists get old.** A key that went bad stays in the halo until it is unfollowed, reported or excluded.

## Running it

```sh
cargo run --release -- sync
cargo run --release -- halo > halo.json
cargo run --release -- site
```

`sync` downloads the list, then reads from relays what it needs to build the halo. It takes the keys in this order:

1. The people on the list, every day: their follow list (`kind:3`), their profile (`kind:0`), their relays (`kind:10002`), their other lists of relays and servers (see [Stats](#stats)), their reports (`kind:1984`), and the deletions (`kind:5`) of the reports they took back.
2. The people in the halo and those that the reports took out of it, every month, the most followed first: their profile and their relays.

It also asks for the opinions on the reports, those of the people on the list and of the moderators on their own, so a flood cannot hide them.

`sync` stops when every key was read recently, or after `--minutes`, and the next one goes on from there. With a list of 19,000 keys, the first one can take hours. A `sync` that is cut short only loses the keys it was reading. Only one `sync` runs on a store at a time.

The list is read from nostr-allowlist. `sync --allowlist` reads it from another address or from a folder, with the same files: `pubkeys.txt`, `reviews.txt` and `removed.txt`. So anyone can run Agate around a list of their own. `sync` leaves a copy next to the store, which the other commands read, and goes on with the last copy when the list cannot be downloaded.

`sync` asks a few relays about every key, `--relay` to choose them. For the people on the list it then follows the outbox model (NIP-65): it asks their write relays too, until three of them answered. `--no-outbox` keeps to the first relays. A relay that refuses a request, goes silent or drops the connection is named in the output, and a `--relay` relay is left alone after three failed requests. A key that none of them answered about waits for the next `sync`.

The store only holds what the lists and the stats need: who the people on the list, in the halo and taken out of it are, the relays and the servers that the list names, the reports, and the opinions on them, the first 100 of the keys outside the list for each report. The rest is deleted at the end of each `sync`. The follow lists and `journal.jsonl`, which says when each key was last read, are next to it. To read everything again, delete the folder of the store.

`halo` prints the halo as JSON, each key with its number of followers on the list. `halo --proofs` prints who these followers are instead, with the id of each follow list. `--min-followers` sets how many people on the list have to follow a key, 2 unless you say otherwise. Give the same number to every command.

`exclusions.txt` and `moderators.txt` hold one npub or hex key per line, and `#` opens a comment. `--exclusions` and `--moderators` read them from elsewhere.

Then it tests what the [stats](#stats) tell about: once a day the relays and the Blossom servers that 5 people on the list or more name, or after 6 hours when they were silent, and once a week the Lightning and NIP-05 addresses, or the next day when their domain did not answer. With `--minutes`, the tests that did not fit wait for the next `sync`.

## Stats

The Stats page of the website, linked from its home page, counts what the people on the list name. Every person counted was read, so there are no bots and no throwaway keys in it. The halo is left out, since no one read it.

People name relays and servers in several lists, and each one is counted apart:

| What for | List |
| --- | --- |
| Relays to publish, and relays for replies and mentions | `kind:10002` (NIP-65) |
| Relays for private messages | `kind:10050` (NIP-17) |
| Relays for search | `kind:10007` (NIP-51) |
| Favorite relays | `kind:10012` (NIP-51) |
| Relays that hold the keys to be added to encrypted groups | `kind:10051` |
| Blossom servers for their own files | `kind:10063` (BUD-03) |
| Blossom servers for the files that others send them | `kind:11708` ([Inbox servers](https://openspecs.uid.ovh/spec/npub1kg4sdvz3l4fr99n2jdz2vdxe2mpacva87hkdetv76ywacsfq5leqquw5te/bud-inbox-servers)) |

It also counts the domains of their Lightning and NIP-05 addresses, from their profile.

- What people name is not always what they use. Apps fill much of it for them, and a list can be years old.
- Everything is tested from the machine that runs `sync`, and what misses two calls in a row is silent. Some relays cannot be reached from some networks, so run `sync` on a server to trust these tests. A relay has to open a connection. A Blossom server, asked for a file that no one has, has to say so, and a website that took its place does not. Only `wss://` relays that anyone can reach are counted.
- A NIP-05 address is valid when its domain gives the name to the key, without a redirect. A Lightning address is valid when its domain takes payments for it, which does not say whose it is. An address whose domain refuses to say is left out of the share.
- A name that fewer than 5 people use is counted in the totals and not shown, since it could point at one of them.

`data/stats.json` on the website holds the 100 most used names of each list. `sync` also adds these stats once a week to `stats.jsonl`, next to the folder of the store, once it has read all there is to read: relays do not keep what an event replaced, so the past cannot be counted later. Keep this file when you delete the store.

## Website

`site/` is a static page. It opens on what Agate is and on its two lists, drawn as a slice of agate: the list in the middle, and the halo around it, the most followed closest. Paste a key in its search box to see where it stands:

- on the list: the reason, and a link to the event that shows it
- in the halo: who follows it
- taken out of the halo: who reported it, who follows it, and how to ask for a review
- in neither: unknown, with the number of people on the list who follow it, and how to ask for a review

The Moderation page asks whether each report is justified. Those that fewest people on the list answered come first, and how many reports someone got does not count. The answers of others show once you gave yours, so that no one copies the first one, but they are public events and `moderation.json` holds them. A note that a report is about only shows when you ask for it, without its pictures, and the picture of the person reported is not loaded there either. To answer, sign in with a browser extension (NIP-07) or a remote signer (NIP-46): the page never sees your key.

The `site` command writes the data the page reads into `site/data`, and `sync --site site/data` does so too when it ends.

```sh
cargo run --release -- site
python3 -m http.server -d site
```

Then open http://localhost:8000. To put it online, run `site` and upload the `site` folder to any static host.

## Relay

`relay` serves part of the store as a read-only Nostr relay: the profiles (`kind:0`) and the relay lists (`kind:10002`) of the people on the list and in the halo, and the reports (`kind:1984`) signed by the people on the list. An app adds its address and needs no list: what comes back is already sorted.

```sh
cargo run --release -- relay
```

It listens on `ws://127.0.0.1:7777`, or on the address that `--listen` gives.

Asking for the reports on a key (`#p`) brings back only what people on the list signed. Add `search` to a filter to find people by name or by NIP-05 address (NIP-50): the exact names come first, then the names that start with the search, and among equals the most followed by the list. Nothing checks the NIP-05 addresses.

A key that is not on the relay is unknown, so an app has to keep another source for the others, newcomers first. The profiles of the halo are read again every month, so a newer one may be elsewhere. Nothing comes after `EOSE`: ask again to see what changed. The relay sees which keys an app asks about, and a list downloaded whole tells it nothing.

`sync` can run on the same store at the same time, and the relay picks up what changed within 30 seconds of its end. Until a first `sync` ended, the relay does not start. Restart it after replacing the folder of the store.

## Assertions

The relay is also a provider of trusted assertions (NIP-85). An app names a key in `#d`, and the relay signs what the lists say about it (`kind:30382`). On `wss://agate.uid.ovh`, it signs with the key `cbaeebb44d67340fc17e20d275fe02ec8bc8cab0e9b880188c0f6425a25258d0`:

```json
["REQ", "a", { "kinds": [30382], "authors": ["cbaeebb44d67340fc17e20d275fe02ec8bc8cab0e9b880188c0f6425a25258d0"], "#d": ["<hex key>"] }]
```

| Tag | What it says |
| --- | --- |
| `rank` | `100` on the list, `50` in the halo, `0` taken out of the halo by the reports |
| `followers` | How many people on the list follow the key |
| `reports_cnt_recd` | How many people on the list reported it |

The whole halo has the same rank, since [nothing shows](#why-two-followers) that more followers make a cleaner key. An app that wants to ask for more has `followers`.

Any other key gets no assertion: it is unknown, and unknown is not a no. That includes the keys kept out of the halo by hand and those taken off the list, since many of these only asked not to have their work passed around.

Assertions are made on request and never stored, so a filter without `#d` brings back none. An assertion has the date when what it says last changed: asking twice gives the same event id, and an app that has it already can skip it. When a key becomes unknown, nothing replaces its last assertion, so an app should not keep one forever.

To choose Agate, a user names this key and this relay in their `kind:10040`:

```json
{
  "kind": 10040,
  "tags": [
    ["30382:rank", "cbaeebb44d67340fc17e20d275fe02ec8bc8cab0e9b880188c0f6425a25258d0", "wss://agate.uid.ovh"],
    ["30382:followers", "cbaeebb44d67340fc17e20d275fe02ec8bc8cab0e9b880188c0f6425a25258d0", "wss://agate.uid.ovh"],
    ["30382:reports_cnt_recd", "cbaeebb44d67340fc17e20d275fe02ec8bc8cab0e9b880188c0f6425a25258d0", "wss://agate.uid.ovh"]
  ],
  "content": ""
}
```

If you run Agate yourself, your relay has a key of its own, which it gives in its description (NIP-11) and in its log. It signs with the secret key, nsec or hex, that `provider.key` holds, or the file that `--key` gives, and without that file it signs nothing. `--website` puts the address of the website in the profile of the key, which the relay signs on request too.

```sh
(umask 077; openssl rand -hex 32 > provider.key)
```

Keep a copy of this file: with another key, everyone who chose this provider has to choose again.

## Server

The lists need no daemon. On a server, a timer runs `sync`, which updates the page, and a web server serves the `site` folder. `deploy/` holds a systemd service with its timer, and a Caddyfile.

```sh
cargo build --release
sudo install target/release/agate /usr/local/bin/
sudo useradd --system --home-dir /var/lib/agate --shell /usr/sbin/nologin agate
sudo install -d -o agate -g agate /var/lib/agate
sudo cp -r site /var/lib/agate/
sudo chown -R agate: /var/lib/agate/site
sudo cp deploy/agate.service deploy/agate.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now agate.timer
```

A sync that fails shows in `systemctl status agate` and in `journalctl -u agate`, and the page keeps the lists of the last one that worked. For the web server, put your domain in `deploy/Caddyfile` and give it to Caddy. Put it in the `og:url` and `og:image` tags of `site/index.html` too: link previews need full addresses.

The relay is the only part that keeps running. Once a first `sync` ended, start it: the Caddyfile serves it at the address of the website, `wss://` and your domain. Put your domain in `deploy/agate-relay.service` too. The first line makes the key that signs the [assertions](#assertions): leave it out to sign none.

```sh
sudo -u agate sh -c 'umask 077; openssl rand -hex 32 > /var/lib/agate/provider.key'
sudo cp deploy/agate-relay.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now agate-relay.service
```

Exclusions go in `/var/lib/agate/exclusions.txt` and moderators in `/var/lib/agate/moderators.txt`, and the next run of the timer applies them.
