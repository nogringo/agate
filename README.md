# Agate

Agate produces lists of Nostr public keys you can trust. A relay, a push server, a Blossom server or a client downloads a list and decides on its own whether to let an event, a blob or a notification through.

Agate is at an early stage: only first drafts of the lists exist.

## Why

A web of trust built from follows measures how close someone is to you, but apps use it to judge whether a stranger is legitimate. Filter with it and you miss the strangers worth hearing from: the first comment from someone implementing your spec, a mail from a new sender. Do not filter and you get the spam.

Judging strangers needs a view of the whole network, which no client has, and indexing all of Nostr is too heavy. Agate looks only at the few actions spammers do not bother with.

## Lists

Each list gathers the keys behind one such action:

- Article authors, spec authors, theme creators, git developers, wiki authors and app developers.
- People who engage with their work: comments, reactions, zaps, issues, patches.
- Reporters: the people on these lists, and the seeds, who report others.

Spammers stay away from these actions, and their low volume shows it. Once a list is worth something they will come, so a key earns its place: two keys that already belong to the network, from outside its own group and independent of each other, must engage with its work. The network is the seeds and the keys that got on a list by their work, and no other key counts. Reports earn nothing, since anyone can copy them: a reporter has to be part of the network already.

The people who engage have an easier way in, since they bring no one else with them: two independent keys of the network follow them, or answered what they wrote.

Around each list, a halo gathers the keys that at least two people on it follow, for the people who only post notes. The people who engage have a halo of their own. It is kept apart and named apart, because it is easier to get into: most of these people are on no list themselves. A halo brings no one in, and it has no halo itself: a few steps would take in all of Nostr. Being in one is a piece of information, and each app decides what it is worth.

## Proofs

Every membership rests on signed events: the article, the comments of others, the reports, the follow lists. The lists start from a few seed keys that are published with them, so anyone can check a membership with a few requests, back to a seed, and no one has to take Agate's word for it.

## Exclusions

No rule keeps out someone who pays for engagement. Checking every key at the door would bring back the problem Agate is there to solve: the stranger waits. So keys get on a list on their own, and a human only takes keys out.

A key that is taken out leaves every list, with every key that needed it to get in. A key that keeps bringing such keys in can stay on the lists of its works while its engagement stops counting: writing good articles and choosing well who to engage with are two different things. For the same reason, a key that reports people who did nothing wrong can leave the reporters and stay on its other lists.

The exclusions are published with the seeds, so anyone can still build the lists again and check them.

## Opinions on reports

A report can be wrong, so anyone can say whether it is justified, on the Moderation page of the website. An opinion takes no one off a list: that stays a decision made by hand, and the opinions are there to help it. They cover the reports of the network on the people that Agate knows: the network itself, the people who engage and those in a halo. There is nothing to decide about the other keys, which are on no list.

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

The opinions of the network are shown with their names. Those of the other keys are only counted, apart, since one person can hold many keys.

Agate can also have moderators: keys chosen by hand, whose opinions are shown with their names wherever they stand, apart from those of the network. A moderator can be an AI, and then its profile has to say so. It has no more power than anyone else: an opinion takes no one off a list, and a report that only a moderator answered still waits for the network.

## Using a list

A list is small, so an app can download it and look keys up on its own side. A key is either on a list or unknown, and unknown is not a no: each app decides, for example a push server stays quiet and a comment shows collapsed.

A Blossom admin who receives reports can trust the reporter instead of looking at the content.

Agate does not replace a follow-based web of trust: keep yours for the home feed, and use Agate for the strangers who come to you.

## Status

The first step is the article authors list: build it, read it by hand, and measure how many legitimate comments a web of trust hides compared with Agate.

A first draft of that list can be built today, and one of every other list with `--list`: `specs`, `themes`, `repos`, `wiki`, `apps` and `reporters`. The lists start from seeds, a few keys you choose: write them in `seeds.txt`, one npub or hex key per line, before the first `sync`. Choose people who comment, react and zap a lot: a seed is worth what it engages with, not how well known it is.

```sh
cargo run --release -- sync --minutes 30
cargo run --release -- authors
cargo run --release -- review > review.md
cargo run --release -- authors --list specs
cargo run --release -- review --list specs > specs.md
cargo run --release -- authors --list themes
cargo run --release -- authors --list repos
cargo run --release -- authors --list wiki
cargo run --release -- authors --list apps
cargo run --release -- authors --list reporters
cargo run --release -- engagers --list specs
cargo run --release -- halo --list specs
cargo run --release -- halo --list specs --engagers
```

`sync` reads about a few keys at a time, writes down what it read in a journal, and chooses the next ones. It stops when every key was read recently, or after `--minutes`, and the next one goes on from there. A `sync` that is cut short only loses the keys it was reading. It never asks a relay for everything of a kind: anyone can publish an article or a report, so what a relay holds grows with what spammers send it. Every key it reads about comes from what a key of the network signed.

It takes the keys in this order:

1. The keys of the network, every day: what they signed since the last visit, and what the rest of the network did with their works. Their relays (`kind:10002`) and who they follow (`kind:3`) are read every week, and their whole history every month.
2. The authors that the network engaged with and that are on no list yet, every day: they are the closest to one.
3. The people who engage from outside the network, every week: their profile, their relays, and who they follow, which their halo is made of.
4. Everyone else around the lists, every month, the most followed first: their profile (`kind:0`) and their relays.
5. The keys that the network follows, the most followed first: every week for those who published a work, every month for the others. Being followed gets a key read, and into a halo. It never counts for a list of works.

What a key of the network signed is its works: articles (`kind:30023`), specs (`kind:30817`), themes (`kind:36767`), git repositories (`kind:30617`), wiki articles (`kind:30818`) and apps (`kind:32267`). Its reports (`kind:1984`), its opinions on reports (`kind:1985`), and the deletions (`kind:5`) of those it took back. And what it did with the works of others: NIP-22 comments, reactions that carry a `k` tag, the issues, patches and pull requests it sent to a repository (NIP-34), and the zaps it sent. A zap receipt is signed by the wallet service, so it is asked for by the `P` tag that names the sender, and it counts for the key that signed the zap request inside. It also asks for what a key of the network answered to the people who engage: comments on their issues and patches, and reactions to these or to their comments. Of the keys outside the network, `sync` only asks for the works, and for the follow list of those who engage.

Nothing sets a `kind:1` reply or a reaction without a `k` tag apart from the rest of what a key wrote, so `sync` asks for them by work. Zap receipts that do not name their sender are asked for by work too. For the works of a key of the network, it then asks for the engagement of everyone: that is how the people who engage are found. The engagement of the network is asked for on its own first, so a flood cannot hide it.

Each key and each work brings back at most 2,000 events per request: past that, the request goes on without it. A flood only costs the key or the work that it is about.

Each `sync` starts by asking the `--relay` relays for the opinions on the reports, those of the network on their own first. The website publishes them to the two relays that `sync` asks by default: with other ones, change them in `site/opinions.js` too.

`sync` asks a few relays about every key, `--relay` to choose them, then follows the outbox model (NIP-65): it asks the write relays of a key for what it signed, and its read relays for what the network did with its works. The relays shared by the most keys are asked first, and a key is left alone once three of its relays answered. `--no-outbox` keeps to the first relays.

A relay that refuses a request, goes silent or drops the connection is named in the output, and a `--relay` relay is left alone after three failed requests. A key that none of the `--relay` relays answered about waits for the next `sync`. `sync` ends with an error when all of these relays are left alone, or when the store cannot take an event. Only one `sync` runs on a store at a time.

The store only holds what proves something: what the network signed, the works it engaged with, what the people who engage did with the works of the network, and the profile and the relay list of everyone on a list or around one. An engagement that a single key of the network answered stays too, since a second answer may come. So do the opinions on the reports, the first 100 of the keys outside the network for each. The rest is deleted after each batch of keys. The text of a work or of a patch is not stored, only its tags and its id, so ask a relay for the event to read it or to check its signature.

The journal is `journal.jsonl`, next to the store: one line per key and per thing read about it, with the time. It also says when a key joined the network or left it. The visits older than a month that a later one replaced are dropped. The follow lists of the network and of the people who engage are next to it, one file per key. To read everything again, delete the folder of the store.

`authors` keeps the authors that two independent keys of the network, from outside their own group, engaged with, and `authors --json` adds the ids of the events that prove each membership. `review` prints the same list as Markdown to read by hand: each author's name and articles, then who engaged and what they wrote, and at the end the authors left out because too few independent keys count. Both commands take `--list` to build another list by the same rule: `specs`, `themes`, `repos` for the git developers, `wiki` for the wiki authors and `apps` for the app developers.

The network is the seeds, `--seeds` to read them from another file than `seeds.txt`, and the keys on the lists of works. Engagement carries trust one way, across all lists: a key joins the network when enough independent keys that already belong to it engaged with its work, and from then on its own engagement counts. Engaging with someone's work costs nothing, so it brings no one in: a key that only comments, reacts or zaps counts for no one, however many authors it engaged with, even once it is on a list of people who engage. Neither does a key that a single key of the network engaged with.

An author's own group is every key that the seeds reach only through that author, along chains of engagement between keys of the network. An engager counts for an author when it still belongs to the network once the author is taken out. So keys that only engage with each other stay out together. No one counts for the only seed either, since all of the network is its own group.

Two keys are independent when the seeds reach each of them by its own chain of engagement, and the two chains share no key and do not go through the author. A key that brought ten others into the network can engage through all of them: they still count as one, so no key puts someone on a list on its own. `--min-engagers` sets how many independent keys an author needs, 2 unless you say otherwise. It decides who belongs to the network, and how many keys have to follow or answer the people around the lists, so give the same one to every command. Two chains start from two seeds, and a seed needs two other keys of the network to be on a list of works itself. The lists grow with what the seeds engage with: with too few of them, or with seeds that engage with no one in common, the lists stay empty.

`exclusions.txt`, `--exclusions` to read another file, holds what you decided by hand, one key per line like the seeds. A key alone is taken out: it leaves every list and every halo and counts for no one, and the keys that needed it to get in go with it. A key followed by the word `engagement` keeps its place on the lists of works and in the halos, but its engagement, its answers and its follows count for no one, and it leaves the people who engage. A key followed by the word `reports` only leaves the reporters, and its reports confirm no one else's. To do both, write the key on two lines. Without the file, nothing is excluded.

```
npub1... # spam, taken out with what it brought in
npub1... engagement # stays listed, but keeps bringing spammers in
npub1... reports # stays listed, but reports people who did nothing wrong
```

`moderators.txt`, `--moderators` to read another file, holds the keys of the moderators, one per line like the seeds. They have no say on the lists: a moderator outside the network stays outside it. Without the file, there is no moderator.

`engagers --list specs` prints the people who engage with the specs of someone on the list, and `--json` adds the ids of the events that prove it. The keys of the network are there as soon as they engaged. Any other key needs two independent keys of the network that follow it or answered it: one that follows it and another that answered it will do. An answer is a comment, a reply or a reaction other than `-` to what it did with a work. Without that, an app that shows the comments of the people on this list would show anyone who writes one. These people bring no one in, and they cannot be reporters: being worth hearing from is one thing, and choosing who else gets in is another.

`halo --list specs` prints the keys that at least two spec authors follow, and that are not spec authors themselves. With `--engagers`, it prints the halo of the people who engage with the specs: the keys that at least two of them follow, without these people themselves. The two are never mixed, and a spec author can be in the second one. `--json` adds the ids of the follow lists that prove it. The reporters have a halo too, and no one engages with a report, so it is the only one they have.

`--list reporters` builds the reporters list: the keys of the network, seeds included, that reported at least one key. Reports cost nothing and anyone can repeat one, so they bring no one into the network, and the reports of the keys outside it are not read. A report is confirmed when another reporter reported the same person, whatever the note or the reason. The confirmations are shown with each reporter to help judge it by hand, and no reporter needs one.

A git developer is someone who announced a repository that others work with: the people who only send patches are with the people who engage with repositories. An app is a software application event (`kind:32267`), not a NIP-89 handler (`kind:31990`): most of those announce a DVM or a short-lived service.

Gaps remain. The people who only read count for no one, which leaves out the authors that only they engaged with. A follow costs less than an engagement: a member who follows back everyone who follows them gives each of these keys half of what a halo asks for, and `engagement` in the exclusions is the way to stop it. The halo of the people who engage costs even less: two accounts that each comment on a work, and that two keys of the network follow back, can put any key in it. It says that people who take part in a subject know this key, and no more. Someone who engages and that no one follows or answers stays unknown, as a newcomer does until a second key of the network notices them. Nothing checks what a key of the network reports: a single report, fair or not, makes it a reporter until it is taken off by hand. Any engagement but a `-` reaction counts, a comment that calls the work spam included, and so does an answer to someone else in the comments under a work. An engagement that was deleted still counts, since `sync` only downloads the deletions of reports and of opinions, and only those that say so in a `k` tag. An opinion that someone outside the network deleted still counts too.

Reading a few keys at a time has gaps of its own. A key that the network neither engaged with nor follows is never read. And a `kind:1` reply does not say that it is about a work, so it counts from the next visit to the author, which can take a month for a followed key that had published nothing. An engagement from outside the network that names a work by its event id alone is not found, nor is the reaction of a key of the network to a `kind:1` reply, unless it names the work too.

## Website

`site/` is a static page to explore the lists: who is on each one, who engaged with their work, and a link to every event that proves it. It opens on what Agate is and the lists, each drawn as a slice of agate with a band per person. It also counts the keys of the network and those around it, each key once, and the engagements that prove the lists. Paste a key in its search box to see which lists it is on. A key that is on none, but that a key of the network engaged with, shows the same proofs and what it lacks: how many independent keys it has, and how many the list asks for. A key that only keys from outside the network engaged with stays unknown, since anyone can sign such engagement in any amount. The journal draws how the network grew since the first sync, shows what was read lately and who joined, and the page of a key of the network says when it was last read. The other keys are only counted there: next to a name, "read and not listed" would look like a verdict. The page of a list has more tabs: its halo, and for a list of works, the people who engage and their halo. The page of a key shows which halos it is in, and who follows it or answered it, with the proofs. The foot of the page names the seeds and the exclusions.

The Moderation page asks whether each report is justified. Those that fewest keys of the network answered come first, and how many reports someone got does not count. The answers of others show once you gave yours, so that no one copies the first one, but they are public events and `moderation.json` holds them. A note that a report is about only shows when you ask for it, without its pictures, and the picture of the person reported is not loaded there either. To answer, sign in with a browser extension (NIP-07) or a remote signer (NIP-46): the page never sees your key.

The `site` command writes the data the page reads into `site/data`. `sync --site site/data` does so too: the lists after each batch of keys, and the people around them once, at the end.

```sh
cargo run --release -- site
python3 -m http.server -d site
```

Then open http://localhost:8000. To put it online, run `site` and upload the `site` folder to any static host.

The people around the lists are many, so they come in files that the page reads when it needs them: one per list for those who engage, pages of 1,000 keys for a halo, and one file per first byte of a key to look a key up. `halo/articles.json` in `site/data` holds the keys of a whole halo with how many follow each, `halo/articles-engagers.json` those of the halo of the people who engage, and so on for the other lists.

## Relay

`relay` serves part of the store as a read-only Nostr relay: the profiles (`kind:0`), the relay lists (`kind:10002`) and the reports (`kind:1984`). An app adds its address and needs no list: what comes back is already sorted.

```sh
cargo run --release -- relay
```

It listens on `ws://127.0.0.1:7777`, or on the address that `--listen` gives. The profiles and the relay lists are those of the network, of the people who engage and of the halos. The reports are those of the reporters, so asking for the reports on a key (`#p`) brings back only what the network signed. The relay serves nothing else: the store does not keep the text of the works, and they would not match their signature.

Add `search` to a filter to find people by name or by NIP-05 address (NIP-50). The exact names come first, then the names that start with the search, and among equals the most followed by the people on the lists and those who engage. Most copies of a known name are missing, since hardly anyone follows them. Nothing checks the NIP-05 addresses.

A key that is not on the relay is unknown, and unknown is not a no: an app has to keep another source for the others, newcomers first. A `sync` reads the profiles and the relay lists of the network again every week, and those of the others every month, so a newer one may be elsewhere. Nothing comes after `EOSE`: ask again to see what changed. The relay sees which keys an app asks about, and a list downloaded whole tells it nothing.

`sync` can run on the same store at the same time. When it ends, it writes who the relay answers about in `directory.json`, next to the store, and the relay reads that file again within 30 seconds. Until a first `sync` ended, the relay does not start. Restart it after replacing the folder of the store.

## Server

The lists need no daemon. On a server, a timer runs a `sync` of about ten minutes every quarter of an hour, which updates the page as it goes, and a web server serves the `site` folder. `deploy/` holds a systemd service with its timer, and a Caddyfile.

```sh
cargo build --release
sudo install target/release/agate /usr/local/bin/
sudo useradd --system --home-dir /var/lib/agate --shell /usr/sbin/nologin agate
sudo install -d -o agate -g agate /var/lib/agate
sudo cp -r site seeds.txt /var/lib/agate/
sudo chown -R agate: /var/lib/agate/site
sudo cp deploy/agate.service deploy/agate.timer /etc/systemd/system/
sudo systemctl daemon-reload
```

Then turn the timer on. The network grows from the seeds over the first hours, and the keys it follows are all read within a day or so.

```sh
sudo systemctl enable --now agate.timer
```

A sync that fails shows in `systemctl status agate` and in `journalctl -u agate`, and the page keeps the lists of the last one that worked. For the web server, put your domain in `deploy/Caddyfile` and give it to Caddy.

The relay is the only part that keeps running. Once a first `sync` ended, start it: the Caddyfile serves it at the address of the website, `wss://` and your domain.

```sh
sudo cp deploy/agate-relay.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now agate-relay.service
```

Exclusions go in `/var/lib/agate/exclusions.txt` and moderators in `/var/lib/agate/moderators.txt`, and the next run of the timer applies them.
