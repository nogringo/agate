# Agate

Agate produces lists of Nostr public keys you can trust. A relay, a push server, a Blossom server or a client downloads a list and decides on its own whether to let an event, a blob or a notification through.

Agate is at an early stage: only first drafts of the lists exist, for the people who publish and for the reporters.

## Why

A web of trust built from follows measures how close someone is to you, but apps use it to judge whether a stranger is legitimate. Filter with it and you miss the strangers worth hearing from: the first comment from someone implementing your spec, a mail from a new sender. Do not filter and you get the spam.

Judging strangers needs a view of the whole network, which no client has, and indexing all of Nostr is too heavy. Agate looks only at the few actions spammers do not bother with.

## Lists

Each list gathers the keys behind one such action:

- Article authors, spec authors, theme creators, git developers, wiki authors and app developers.
- People who engage with their work: comments, reactions, zaps, issues, patches.
- Reporters: the people on these lists, and the seeds, who report others.

Spammers stay away from these actions, and their low volume shows it. Once a list is worth something they will come, so a key earns its place: two keys that already belong to the network, from outside its own group and independent of each other, must engage with its work. The network is the seeds and the keys on the lists, and no other key counts. Reports earn nothing, since anyone can copy them: a reporter has to be part of the network already.

Around each list, a halo gathers the keys that several of its members follow, for the people who only post notes.

## Proofs

Every membership rests on signed events: the article, the comments of others, the reports. The lists start from a few seed keys that are published with them, so anyone can check a membership with a few requests, back to a seed, and no one has to take Agate's word for it.

## Exclusions

No rule keeps out someone who pays for engagement. Checking every key at the door would bring back the problem Agate is there to solve: the stranger waits. So keys get on a list on their own, and a human only takes keys out.

A key that is taken out leaves every list, with every key that needed it to get in. A key that keeps bringing such keys in can stay on its list while its engagement stops counting: writing good articles and choosing well who to engage with are two different things. For the same reason, a key that reports people who did nothing wrong can leave the reporters and stay on its other lists.

The exclusions are published with the seeds, so anyone can still build the lists again and check them.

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
```

`sync` reads about a few keys at a time, writes down what it read in a journal, and chooses the next ones. It stops when every key was read recently, or after `--minutes`, and the next one goes on from there. A `sync` that is cut short only loses the keys it was reading. It never asks a relay for everything of a kind: anyone can publish an article or a report, so what a relay holds grows with what spammers send it. Every key it reads about comes from what a key of the network signed.

It takes the keys in this order:

1. The keys of the network, every day: what they signed since the last visit, and what the rest of the network did with their works. Their relays (`kind:10002`) and who they follow (`kind:3`) are read every week, and their whole history every month.
2. The authors that the network engaged with and that are on no list yet, every day: they are the closest to one.
3. The keys that the network follows, the most followed first: every week for those who published a work, every month for the others. Being followed only gets a key read. It never counts for a list.

What a key of the network signed is its works: articles (`kind:30023`), specs (`kind:30817`), themes (`kind:36767`), git repositories (`kind:30617`), wiki articles (`kind:30818`) and apps (`kind:32267`). Its reports (`kind:1984`). And what it did with the works of others: NIP-22 comments, reactions that carry a `k` tag, the issues, patches and pull requests it sent to a repository (NIP-34), and the zaps it sent. A zap receipt is signed by the wallet service, so it is asked for by the `P` tag that names the sender, and it counts for the key that signed the zap request inside. Of the keys outside the network, `sync` only asks for the works.

Nothing sets a `kind:1` reply or a reaction without a `k` tag apart from the rest of what a key wrote, so `sync` asks for them by work, and only for those that a key of the network signed. Zap receipts that do not name their sender are asked for by work too.

Each key and each work brings back at most 2,000 events per request: past that, the request goes on without it. A flood only costs the key or the work that it is about.

`sync` asks a few relays about every key, `--relay` to choose them, then follows the outbox model (NIP-65): it asks the write relays of a key for what it signed, and its read relays for what the network did with its works. The relays shared by the most keys are asked first, and a key is left alone once three of its relays answered. `--no-outbox` keeps to the first relays.

A relay that refuses a request, goes silent or drops the connection is named in the output, and a `--relay` relay is left alone after three failed requests. A key that none of the `--relay` relays answered about waits for the next `sync`. `sync` ends with an error when all of these relays are left alone, or when the store cannot take an event. Only one `sync` runs on a store at a time.

The store only holds what proves something: what the network signed, the works it engaged with, and the profiles and the relay lists of these people. The rest is deleted after each batch of keys. The text of a work or of a patch is not stored, only its tags and its id, so ask a relay for the event to read it or to check its signature.

The journal is `journal.jsonl`, next to the store: one line per key and per thing read about it, with the time. It also says when a key joined the network or left it. The visits older than a month that a later one replaced are dropped. The follow lists are next to it, one file per key. To read everything again, delete the folder of the store.

`authors` keeps the authors that two independent keys of the network, from outside their own group, engaged with, and `authors --json` adds the ids of the events that prove each membership. `review` prints the same list as Markdown to read by hand: each author's name and articles, then who engaged and what they wrote, and at the end the authors left out because too few independent keys count. Both commands take `--list` to build another list by the same rule: `specs`, `themes`, `repos` for the git developers, `wiki` for the wiki authors and `apps` for the app developers.

The network is the seeds, `--seeds` to read them from another file than `seeds.txt`, and the keys on the lists of works. Engagement carries trust one way, across all lists: a key joins the network when enough independent keys that already belong to it engaged with its work, and from then on its own engagement counts. Engaging with someone's work costs nothing, so it brings no one in: a key that only comments, reacts or zaps counts for no one, however many authors it engaged with. Neither does a key that a single key of the network engaged with.

An author's own group is every key that the seeds reach only through that author, along chains of engagement between keys of the network. An engager counts for an author when it still belongs to the network once the author is taken out. So keys that only engage with each other stay out together. No one counts for the only seed either, since all of the network is its own group.

Two keys are independent when the seeds reach each of them by its own chain of engagement, and the two chains share no key and do not go through the author. A key that brought ten others into the network can engage through all of them: they still count as one, so no key puts someone on a list on its own. `--min-engagers` sets how many independent keys an author needs, 2 unless you say otherwise. It decides who belongs to the network, so give the same one to every command. Two chains start from two seeds, and a seed needs two other keys of the network to be on a list of works itself. The lists grow with what the seeds engage with: with too few of them, or with seeds that engage with no one in common, the lists stay empty.

`exclusions.txt`, `--exclusions` to read another file, holds what you decided by hand, one key per line like the seeds. A key alone is taken out: it leaves every list and counts for no one, and the keys that needed it to get in go with it. A key followed by the word `engagement` keeps its place, but its engagement counts for no one. A key followed by the word `reports` only leaves the reporters, and its reports confirm no one else's. To do both, write the key on two lines. Without the file, nothing is excluded.

```
npub1... # spam, taken out with what it brought in
npub1... engagement # stays listed, but keeps bringing spammers in
npub1... reports # stays listed, but reports people who did nothing wrong
```

`--list reporters` builds the reporters list: the keys of the network, seeds included, that reported at least one key. Reports cost nothing and anyone can repeat one, so they bring no one into the network, and the reports of the keys outside it are not read. A report is confirmed when another reporter reported the same person, whatever the note or the reason. The confirmations are shown with each reporter to help judge it by hand, and no reporter needs one.

A git developer is someone who announced a repository that others work with: the people who only send patches belong to the lists of people who engage. An app is a software application event (`kind:32267`), not a NIP-89 handler (`kind:31990`): most of those announce a DVM or a short-lived service.

Not done yet: the halo and the lists of people who engage. Until they are there, the people who only read count for no one, which leaves out the authors that only they engaged with, and they cannot be reporters. Gaps remain. Nothing checks what a key of the network reports: a single report, fair or not, makes it a reporter until it is taken off by hand. Any engagement but a `-` reaction counts, a comment that calls the work spam included, and so does an answer to someone else in the comments under a work. An engagement that was deleted still counts, since `sync` does not download deletions.

Reading a few keys at a time has gaps of its own. A key that the network neither engaged with nor follows is never read. And a `kind:1` reply does not say that it is about a work, so it counts from the next visit to the author, which can take a month for a followed key that had published nothing.

## Website

`site/` is a static page to explore the lists: who is on each one, who engaged with their work, and a link to every event that proves it. Paste a key in its search box to see which lists it is on. A key that is on none, but that a key of the network engaged with, shows the same proofs and what it lacks: how many independent keys it has, and how many the list asks for. A key that only keys from outside the network engaged with stays unknown, since anyone can sign such engagement in any amount. The journal shows what was read lately and who joined, and the page of a key of the network says when it was last read. The other keys are only counted there: next to a name, "read and not listed" would look like a verdict. The foot of the page names the seeds and the exclusions. The `site` command writes the data the page reads into `site/data`, and `sync --site site/data` does so after each batch of keys:

```sh
cargo run --release -- site
python3 -m http.server -d site
```

Then open http://localhost:8000. To put it online, run `site` and upload the `site` folder to any static host.

## Server

Agate is not a daemon. On a server, a timer runs a `sync` of about ten minutes every quarter of an hour, which updates the page as it goes, and a web server serves the `site` folder. `deploy/` holds a systemd service with its timer, and a Caddyfile.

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

Exclusions go in `/var/lib/agate/exclusions.txt`, and the next run of the timer applies them.
