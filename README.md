# Agate

Agate produces lists of Nostr public keys you can trust. A relay, a push server, a Blossom server or a client downloads a list and decides on its own whether to let an event, a blob or a notification through.

Agate is at an early stage: only first drafts of the article authors, spec authors, theme creators and reporters lists exist.

## Why

A web of trust built from follows measures how close someone is to you, but apps use it to judge whether a stranger is legitimate. Filter with it and you miss the strangers worth hearing from: the first comment from someone implementing your spec, a mail from a new sender. Do not filter and you get the spam.

Judging strangers needs a view of the whole network, which no client has, and indexing all of Nostr is too heavy. Agate looks only at the few actions spammers do not bother with.

## Lists

Each list gathers the keys behind one such action:

- Article authors, spec authors and theme creators.
- People who engage with articles, specs or themes: comments, reactions, zaps.
- Reporters, the way in for the many people who only read.

Spammers stay away from these actions, and their low volume shows it. Once a list is worth something they will come, so a key earns its place: people from outside its own group must engage with its work, or confirm its reports. Git developers, wiki authors and app developers come next.

Around each list, a halo gathers the keys that several of its members follow, for the people who only post notes.

## Proofs

Every membership rests on signed events: the article, the comments of others, the confirmed reports. Anyone can check them with a few requests, so no one has to take Agate's word for it.

## Using a list

A list is small, so an app can download it and look keys up on its own side. A key is either on a list or unknown, and unknown is not a no: each app decides, for example a push server stays quiet and a comment shows collapsed.

A Blossom admin who receives reports can trust the reporter instead of looking at the content.

Agate does not replace a follow-based web of trust: keep yours for the home feed, and use Agate for the strangers who come to you.

## Status

The first step is the article authors list: build it, read it by hand, and measure how many legitimate comments a web of trust hides compared with Agate.

A first draft of that list can be built today, and one of the spec authors, theme creators and reporters lists with `--list specs`, `--list themes` and `--list reporters`:

```sh
cargo run --release -- sync --days 30
cargo run --release -- authors
cargo run --release -- review > review.md
cargo run --release -- authors --list specs
cargo run --release -- review --list specs > specs.md
cargo run --release -- authors --list themes
cargo run --release -- authors --list reporters
```

`sync` downloads articles (`kind:30023`), specs (`kind:30817`), themes (`kind:36767`) and what others did with them into a local store: NIP-22 comments, `kind:1` notes that reference them, reactions and zap receipts. A zap counts for the key that signed the zap request inside the receipt. It also downloads reports (`kind:1984`).

`sync` first asks a few relays, `--relay` to choose them, for everything of these kinds. It then follows the outbox model (NIP-65): it reads the relay list (`kind:10002`) of every key it knows, asks the write relays of each key for its works and its engagement, and the read relays of each author for what others did with its works. What comes back names new keys and new works, so it goes around a few times. An author who publishes on none of the first relays is found as soon as a known key engaged with its work. The relays shared by the most keys are asked first, and a key is left alone once three of its relays answered. `--no-outbox` keeps to the first relays.

`authors` keeps the authors that at least one key from outside their own group engaged with, and `authors --json` adds the ids of the events that prove each membership. `review` prints the same list as Markdown to read by hand: each author's name and articles, then who engaged and what they wrote, and at the end the authors the group rule leaves out. Both commands take `--list specs` or `--list themes` to build the spec authors or theme creators list instead, by the same rule.

An author's own group is every key that reaches the network only through that author. Agate ties each engager to the authors it engaged with, across all lists, and calls the largest set of keys tied together the network. An engager counts for an author when it still belongs to the network once the author is taken out. So a key that engaged with no one else does not count, and keys that only engage with each other stay out together.

`--list reporters` builds the reporters list. A report is confirmed when another key reports the same person, whatever the note or the reason. Reports cost nothing and anyone can repeat one, so they tie no one into the network: the key that confirms must belong to it already, through its engagement.

Not done yet: the halo and the lists of people who engage. Two gaps remain: a second key that engages with a known author as well counts as coming from outside, and a key that repeats someone else's report is confirmed by it.

## Website

`site/` is a static page to explore the lists: who is on each one, who engaged with their work, and a link to every event that proves it. Paste a key in its search box to see which lists it is on. The `site` command writes the data the page reads into `site/data`:

```sh
cargo run --release -- site
python3 -m http.server -d site
```

Then open http://localhost:8000. To put it online, run `site` and upload the `site` folder to any static host.
