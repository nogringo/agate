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
- Reporters, the way in for the many people who only read.

Spammers stay away from these actions, and their low volume shows it. Once a list is worth something they will come, so a key earns its place: two keys that already belong to the network, from outside its own group and independent of each other, must engage with its work, or confirm its reports.

Around each list, a halo gathers the keys that several of its members follow, for the people who only post notes.

## Proofs

Every membership rests on signed events: the article, the comments of others, the confirmed reports. The lists start from a few seed keys that are published with them, so anyone can check a membership with a few requests, back to a seed, and no one has to take Agate's word for it.

## Exclusions

No rule keeps out someone who pays for engagement. Checking every key at the door would bring back the problem Agate is there to solve: the stranger waits. So keys get on a list on their own, and a human only takes keys out.

A key that is taken out leaves every list, with every key that the seeds reached only through it. A key that keeps bringing such keys in can stay on its list while its engagement stops counting: writing good articles and choosing well who to engage with are two different things.

The exclusions are published with the seeds, so anyone can still build the lists again and check them.

## Using a list

A list is small, so an app can download it and look keys up on its own side. A key is either on a list or unknown, and unknown is not a no: each app decides, for example a push server stays quiet and a comment shows collapsed.

A Blossom admin who receives reports can trust the reporter instead of looking at the content.

Agate does not replace a follow-based web of trust: keep yours for the home feed, and use Agate for the strangers who come to you.

## Status

The first step is the article authors list: build it, read it by hand, and measure how many legitimate comments a web of trust hides compared with Agate.

A first draft of that list can be built today, and one of every other list with `--list`: `specs`, `themes`, `repos`, `wiki`, `apps` and `reporters`. The lists start from seeds, a few keys you choose: write them in `seeds.txt`, one npub or hex key per line, before the first `sync`.

```sh
cargo run --release -- sync --days 30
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

`sync` crawls from the seeds into a local store, the way a search engine goes from page to page. It never asks a relay for everything of a kind: anyone can publish an article or a report, so what a relay holds grows with what spammers send it. Every request names keys that the seeds reach, or their works.

For each key of the network, `sync` asks what the key signed. Its works: articles (`kind:30023`), specs (`kind:30817`), themes (`kind:36767`), git repositories (`kind:30617`), wiki articles (`kind:30818`) and apps (`kind:32267`). Its reports (`kind:1984`). And what it did with the works of others: NIP-22 comments, reactions that carry a `k` tag, the issues, patches and pull requests it sent to a repository (NIP-34), and the zaps it sent. A zap receipt is signed by the wallet service, so it is asked for by the `P` tag that names the sender, and it counts for the key that signed the zap request inside. Most zaps go to notes: such a receipt is not stored. The authors that this engagement names are followed in turn, one step further from the seeds each round. A sync stops after ten rounds, and the next one takes over.

The rest cannot be asked of the key that did it, so `sync` asks for it by work, for the works of the keys it follows: `kind:1` notes that reference a work, reactions without a `k` tag, and zap receipts that do not name their sender. In the same way, `sync` asks for every report on the keys that the network reported, since most reporters are not part of the network.

Each key, each work and each reported key brings back at most 2,000 events per request: past that, the request goes on without it. A flood only costs the key or the work that it is about.

`sync` asks a few relays about every key it follows, `--relay` to choose them, then follows the outbox model (NIP-65): it reads the relay list (`kind:10002`) of each of these keys, asks the write relays of the key for what it signed, and the read relays of each author for the replies and the zaps. Only the keys it follows send it to a relay. An author who publishes on none of the first relays is found as soon as a key of the network engaged with its work. The relays shared by the most keys are asked first, and a key is left alone once three of its relays answered. `--no-outbox` keeps to the first relays.

The store holds what the seeds reach, and nothing of a key that was taken out by hand comes in after that. With new seeds, the next `sync` follows them through their whole history.

The first `sync` goes back through the whole history, or through the last `--days` days. It writes down what it covered in `sync.json`, next to the store, and the next ones only ask for what came since, with a day of margin: only the keys and the works met for the first time get their history asked for. A relay that failed is asked again from the last sync it answered. `--full` asks for everything again, and so does a `--days` that reaches further back than the last sync.

A relay that refuses a request, goes silent or drops the connection is named in the output, and a `--relay` relay is left alone after three failed requests. `sync` ends with an error when all of them are, when the store cannot take an event, or after `--timeout` minutes. What it stored stays, and the next one starts again from the last sync that finished. Only one `sync` runs on a store at a time.

`prune --days 400` deletes the works and the engagement older than that, which keeps the store from growing forever. The lists then rest on the last 400 days only, as they do after a first `sync --days 400`.

`authors` keeps the authors that two independent keys of the network, from outside their own group, engaged with, and `authors --json` adds the ids of the events that prove each membership. `review` prints the same list as Markdown to read by hand: each author's name and articles, then who engaged and what they wrote, and at the end the authors left out because too few keys count, or too few independent ones. Both commands take `--list` to build another list by the same rule: `specs`, `themes`, `repos` for the git developers, `wiki` for the wiki authors and `apps` for the app developers.

The network starts from the seeds, `--seeds` to read them from another file than `seeds.txt`. Engagement carries trust one way, across all lists: a key belongs to the network when a key that already belongs to it engaged with its work. Engaging with someone's work costs nothing, so it brings no one in: a key that only comments, reacts or zaps counts for no one, however many authors it engaged with.

An author's own group is every key that the seeds reach only through that author. An engager counts for an author when it still belongs to the network once the author is taken out. So keys that only engage with each other stay out together. No one counts for the only seed either, since all of the network is its own group.

Two keys are independent when the seeds reach each of them by its own chain of engagement, and the two chains share no key and do not go through the author. A key that brought ten others into the network can engage through all of them: they still count as one, so no key puts someone on a list on its own. `--min-engagers` sets how many independent keys an author needs, 2 unless you say otherwise, and `--min-engagers 1` only asks for one key that counts. Two chains start from two seeds, and a seed needs two other seeds to be on a list itself: choose at least three.

`exclusions.txt`, `--exclusions` to read another file, holds what you decided by hand, one key per line like the seeds. A key alone is taken out: it leaves every list and counts for no one, and the keys that the seeds reached only through it go with it. A key followed by the word `engagement` keeps its place, but its engagement counts for no one. Without the file, nothing is excluded.

```
npub1... # spam, taken out with what it brought in
npub1... engagement # stays listed, but keeps bringing spammers in
```

`--list reporters` builds the reporters list. A report is confirmed when another key reports the same person, whatever the note or the reason, and a reporter needs two independent keys to confirm its reports. Reports cost nothing and anyone can repeat one, so they bring no one into the network: the key that confirms must belong to it already, as a seed or through the engagement its own work got. The reports of the other keys are only counted, once per report they repeat: a key that repeats two reports of the same reporter counts twice.

A git developer is someone who announced a repository that others work with: the people who only send patches belong to the lists of people who engage. An app is a software application event (`kind:32267`), not a NIP-89 handler (`kind:31990`): most of those announce a DVM or a short-lived service.

Not done yet: the halo and the lists of people who engage. Until the halo is there, the people who only read count for no one, which leaves out the authors that only they engaged with. Gaps remain. Two keys that each got a single engagement, from two parts of the network, bring in together every key they both engage with, which takes an exclusion to undo. A key that repeats the reports of two others is confirmed by them. Any engagement but a `-` reaction counts, a comment that calls the work spam included, and so does an answer to someone else in the comments under a work. An engagement that was deleted still counts, since `sync` does not download deletions.

The crawl has gaps of its own. An author is found when a key of the network comments on its work, reacts to it with a `k` tag, zaps it with a receipt that names the sender, or sends it an issue, a patch or a pull request: a `kind:1` reply counts once the author is known, but does not find it. The authors that no key of the network engaged with are not downloaded, so `review` no longer shows them. A key of the network brings in every author it engages with, each with its own budget, until someone takes it out. And a flood of replies on a work, or of reports on a key, pushes the older ones out of the 2,000 that are read.

## Website

`site/` is a static page to explore the lists: who is on each one, who engaged with their work, and a link to every event that proves it. Paste a key in its search box to see which lists it is on. A key that is on none, but that a key of the network engaged with, shows the same proofs and what it lacks: how many independent keys it has, and how many the list asks for. A key that only keys from outside the network engaged with stays unknown, since anyone can sign such engagement in any amount. The foot of the page names the seeds and the exclusions. The `site` command writes the data the page reads into `site/data`:

```sh
cargo run --release -- site
python3 -m http.server -d site
```

Then open http://localhost:8000. To put it online, run `site` and upload the `site` folder to any static host.

## Server

Agate is not a daemon. On a server, a timer runs `sync` then `site` once a day, and a web server serves the `site` folder. `deploy/` holds a systemd service with its timer, and a Caddyfile.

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

The service gives up on a sync after six hours, and the first sync is the long one: run it by hand, then turn the timer on.

```sh
sudo -u agate sh -c 'cd /var/lib/agate && agate sync && agate site'
sudo systemctl enable --now agate.timer
```

A sync that fails shows in `systemctl status agate` and in `journalctl -u agate`, and the page keeps the lists of the last one that worked. For the web server, put your domain in `deploy/Caddyfile` and give it to Caddy.

Exclusions go in `/var/lib/agate/exclusions.txt`, and the next run of the timer applies them.
