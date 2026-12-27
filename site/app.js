import { decode, encode } from "./bech32.js";
import { STANCES, eventById, opinionOn, opinionsOf, publish } from "./opinions.js";
import { invite, sign, signOut, signedIn, useBunker, useExtension } from "./signer.js";
import { pebble, slice, svg } from "./slice.js";

const HOME_TITLE = document.title;
const VIEWER = "https://njump.me";
const SOURCE = "https://github.com/nogringo/nostr-allowlist";
const CODE = "https://github.com/nogringo/agate";
const PAGE = 200;
const ACTS_SHOWN = 3;
const RESULTS_SHOWN = 100;
const VOUCHERS_SHOWN = 10;
const RANKS_SHOWN = 10;
// How much of a key src/site.rs writes to name a follower.
const KEY_START = 16;
// The bands of the stone on the home page: the halo by number of followers, up to the next one.
const HALO_BANDS = [0, 3, 5, 10, 20, 50];
// What a key was listed for when one work was enough. `reviewed` is for those read since.
const WORKS = { spec: "Spec", theme: "Theme", article: "Article", repo: "Repository", app: "App", wiki: "Wiki article", site: "Website", music: "Music", book: "Book" };
// The lists that src/usage.rs reads, in the order of the page.
const RELAY_USES = {
  write: { name: "Publishing", says: "say where they publish", list: "NIP-65, kind 10002" },
  read: { name: "Mentions", says: "say where they read replies and mentions", list: "NIP-65, kind 10002" },
  messages: { name: "Private messages", says: "say where they receive private messages", list: "NIP-17, kind 10050" },
  search: { name: "Search", says: "say where they search", list: "NIP-51, kind 10007" },
  favorites: { name: "Favorites", says: "say which relays they like to browse", list: "NIP-51, kind 10012" },
  groups: { name: "Encrypted groups", says: "say where to find the keys that let others add them to an encrypted group", list: "kind 10051" },
};
const SERVER_USES = {
  files: { name: "Their files", says: "say which servers keep their files", list: "BUD-03, kind 10063" },
  inbox: { name: "Inbox", says: "say which servers receive the files that others send them", list: "kind 11708" },
};
const REMOVED_FOR = { spam: "spam", scam: "a scam", nsfw: "unmarked NSFW content", harassment: "harassment", compromised: "a compromised key", illegal: "illegal content" };
// EXCERPT_CHARS in src/cases.rs.
const OPINION_CHARS = 280;
// Same as in src/cases.rs.
const OUTSIDERS_KEPT = 100;
const NOTE_CHARS = 1_500;
// In the order of STANCES.
const SAYS = ["Yes", "No", "I can't tell"];
// The report types of NIP-56.
const REASONS = {
  spam: ["Spam", "Reported for spam"],
  nudity: ["Nudity", "Reported for nudity"],
  malware: ["Malware", "Reported for malware"],
  profanity: ["Profanity or hate", "Reported for profanity or hate"],
  illegal: ["Illegal content", "Reported for illegal content"],
  impersonation: ["Impersonation", "Reported for impersonation"],
  other: ["Another reason", "Reported for another reason"],
  none: ["No reason given", "Reported without a reason"],
};

const view = document.getElementById("view");
const nav = document.getElementById("lists");
const foot = document.getElementById("foot");
const input = document.getElementById("q");

const people = new Map();
// What src/site.rs writes about the list, once it is read.
let data = null;
let haloSize = 0;
// The people on the list, by the start of their key.
const listed = new Map();
const removed = new Map();
// What was decided by hand about the halo and the reports.
const keptOut = new Set();
const followsIgnored = new Set();
const reportsIgnored = new Set();
const keptIn = new Set();
const numbers = new Intl.NumberFormat("en");
const dates = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short", year: "numeric" });
const times = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });

function h(tag, attrs = {}, ...children) {
  const el = document.createElement(tag);
  for (const [name, value] of Object.entries(attrs)) {
    if (value != null && value !== false) el.setAttribute(name, value === true ? "" : value);
  }
  el.append(...children.flat().filter((child) => child != null && child !== false));
  return el;
}

const fmt = (n) => numbers.format(n);
const count = (n, one, many) => `${fmt(n)} ${n === 1 ? one : many}`;
const short = (npub) => `${npub.slice(0, 10)}...${npub.slice(-4)}`;
const label = (person) => person.name || short(person.npub);

function day(at, format = dates) {
  const date = new Date(at * 1000);
  return h("time", { datetime: date.toISOString() }, format.format(date));
}

function sentence(parts) {
  if (parts.length < 2) return parts.join("");
  return `${parts.slice(0, -1).join(", ")} and ${parts.at(-1)}`;
}

const capital = (text) => text.charAt(0).toUpperCase() + text.slice(1);

function stranger(pubkey) {
  let npub;
  return {
    pubkey,
    // Names bring thousands of keys in, and few of them are shown.
    get npub() {
      return (npub ??= encode("npub", pubkey));
    },
  };
}
const known = (pubkey) => people.get(pubkey) ?? stranger(pubkey);
const onList = (pubkey) => listed.has(pubkey.slice(0, KEY_START));

function person(key) {
  const who = known(key.pubkey);
  people.set(key.pubkey, who);
  if (key.name) who.name = key.name;
  if (key.nip05) who.nip05 = key.nip05.replace(/^_@/, "");
  if (key.about) who.about = key.about;
  if (key.picture?.startsWith("https://")) who.picture = key.picture;
  return who;
}

async function read(name) {
  try {
    const response = await fetch(`data/${name}.json`);
    return response.ok ? await response.json() : null;
  } catch {
    return null;
  }
}

// The files about the halo weigh megabytes together, so each one is read when a page needs it.
const files = new Map();
const awaited = new Map();

// Gives what `shape` made of a file, `null` when it is missing, or `undefined` while it is on
// its way: `ready` is called once it is there, unless the reader left the page.
function need(name, shape, ready) {
  if (!files.has(name)) {
    files.set(name, undefined);
    read(name).then((data) => {
      files.set(name, data && shape(data));
      const then = awaited.get(name) ?? [];
      awaited.delete(name);
      then.forEach((ready) => ready());
    });
  }
  if (files.get(name) === undefined) awaited.set(name, new Set(awaited.get(name)).add(ready));
  return files.get(name);
}

const again = () => render({ still: true });

async function load() {
  data = await read("list");
  if (!data) return false;
  for (const row of data.listed) {
    const who = Object.assign(person(row), { review: row.review, followers: row.followers, follows: row.follows });
    listed.set(row.pubkey.slice(0, KEY_START), who);
  }
  for (const reason of data.removed) removed.set(reason.pubkey, reason);
  for (const key of data.exclusions.keys) keptOut.add(key);
  for (const key of data.exclusions.follows) followsIgnored.add(key);
  for (const key of data.exclusions.reports) reportsIgnored.add(key);
  for (const key of data.exclusions.keep) keptIn.add(key);
  haloSize = Object.values(data.halo).reduce((a, b) => a + b, 0);
  return true;
}

// Where a key stands, who on the list follows it, and whose reports took it out of the halo.
function neighbour(pubkey, ready = again) {
  const shard = need(`keys/${pubkey.slice(0, 2)}`, (shard) => shard, ready);
  const raw = shard?.[pubkey];
  if (raw?.person) person(raw.person);
  return {
    state: shard ? "ready" : shard === null ? "missing" : "loading",
    inHalo: Boolean(raw?.person) && !raw.taken_out_by,
    followers: (raw?.by ?? []).map((start) => listed.get(start)).filter(Boolean),
    reporters: (raw?.taken_out_by ?? []).map((start) => listed.get(start)).filter(Boolean),
  };
}

function avatar(who, size = "") {
  const box = h("span", { class: `avatar ${size}` }, pebble(who.pubkey));
  if (who.picture) {
    const img = h("img", { src: who.picture, alt: "", loading: "lazy", decoding: "async", referrerpolicy: "no-referrer" });
    img.addEventListener("error", () => img.remove());
    img.addEventListener("load", () => box.firstChild.remove());
    box.append(img);
  }
  return box;
}

function identity(who) {
  return h(
    "span",
    { class: "who" },
    h("span", { class: "name" }, label(who)),
    // Names are free to copy, so a named key with no NIP-05 still shows which key it is.
    (who.nip05 || who.name) && h("span", { class: "handle" }, who.nip05 || short(who.npub)),
  );
}

function strip(counts, size, most, title, hue = "a") {
  const bar = h("span", { class: "strip", role: "img", "aria-label": title, title });
  if (size) bar.style.width = `${Math.max(6, Math.sqrt(size / most) * 100)}%`;
  counts.forEach((n, i) => {
    if (!n) return;
    const part = h("span", { class: `${hue}${i}` });
    part.style.flexGrow = n;
    bar.append(part);
  });
  return h("span", { class: "strip-track" }, bar);
}

// Draws the items that `shown` picks, a page at a time.
function paged(state, all, shown, row) {
  const rows = h("ol", { class: "rows" });
  const status = h("p", { class: "status", "aria-live": "polite" });
  const more = h("button", { class: "more", type: "button" });
  const draw = () => {
    const picked = shown();
    status.textContent = !picked.length
      ? "No one matches. Loosen a filter to see more."
      : picked.length < all.length
        ? `${fmt(picked.length)} of ${fmt(all.length)} match.`
        : "";
    rows.replaceChildren(...picked.slice(0, state.limit).map((item, i) => h("li", {}, row(item, i))));
    more.hidden = picked.length <= state.limit;
    more.textContent = `Show ${fmt(Math.min(PAGE, picked.length - state.limit))} more`;
  };
  more.addEventListener("click", () => {
    state.limit += PAGE;
    draw();
  });
  return { rows, status, more, draw };
}

function picker(state, field, options, draw) {
  const control = h(
    "select",
    {},
    options.map(([value, text]) => h("option", { value, selected: String(state[field]) === String(value) }, text)),
  );
  control.addEventListener("change", () => {
    state[field] = typeof state[field] === "number" ? Number(control.value) : control.value;
    state.limit = PAGE;
    draw();
  });
  return control;
}

const missing = (what) => [`${what} could not be read. Reload the page, or run `, h("code", {}, "agate site"), " to write them again."];

const byName = (a, b) => !a.name - !b.name || label(a).localeCompare(label(b));
const SORTS = {
  most: { name: "Most followed", by: (a, b) => b.followers - a.followers || byName(a, b) },
  least: { name: "Least followed", by: (a, b) => a.followers - b.followers || byName(a, b) },
  name: { name: "Name", by: byName },
};
const picks = { sort: "most", limit: PAGE };
const haloPicks = { limit: PAGE };
const statsPicks = {};

function why({ review }) {
  if (!review) return "No reason was found";
  return review.label === "reviewed" ? capital(review.text) : `${WORKS[review.label] ?? capital(review.label)}: ${review.text}`;
}

// The halo from the outside in, the least followed first.
function haloBands() {
  return HALO_BANDS.map((from, i) => {
    const to = HALO_BANDS[i + 1] ?? Infinity;
    const counts = Object.entries(data.halo).filter(([followers]) => followers >= from && followers < to);
    const floor = Math.max(from, data.min_followers);
    const name = to === Infinity ? `${floor} followers or more` : to - 1 > floor ? `${floor} to ${to - 1} followers` : count(floor, "follower", "followers");
    return { cls: `h${i}`, name, keys: counts.reduce((sum, [, n]) => sum + n, 0) };
  }).filter(({ keys }) => keys);
}

function homeView() {
  document.title = HOME_TITLE;
  const bands = haloBands();
  const go = (hash) => () => (location.hash = hash);
  const stone = slice(
    data.listed[0].pubkey,
    [
      ...bands.map(({ cls, name, keys }) => ({ weight: Math.sqrt(keys), cls, title: `${count(keys, "key", "keys")} with ${name}`, onclick: go("#/halo") })),
      { weight: Math.sqrt(listed.size) * 2, cls: "core", title: `${count(listed.size, "person", "people")} on the list`, onclick: go("#/list") },
    ],
    { label: `${count(listed.size, "person", "people")} on the list, and ${count(haloSize, "key", "keys")} in the halo around them` },
  );
  const part = (hash, title, n, ...text) =>
    h("a", { class: "part", href: hash }, h("h2", {}, title, " ", h("span", { class: "n" }, n)), h("p", {}, ...text));
  return [
    h(
      "header",
      { class: "intro" },
      h("h1", {}, "People who take part in Nostr in good faith"),
      h("p", { class: "lede" }, "Follows cannot see someone who just arrived and behaves well. Reading what they signed can. Agate starts from people who were read one by one, and lets their follows reach the others."),
    ),
    h(
      "div",
      { class: "evidence home" },
      stone,
      h(
        "div",
        { class: "reading" },
        part("#/list", "The list", fmt(listed.size), "Read one by one. Each person comes with the reason, and an event that shows it."),
        part("#/halo", "The halo", fmt(haloSize), `Followed by at least ${fmt(data.min_followers)} people on the list. No one read them.`),
        h(
          "ul",
          { class: "legend" },
          h("li", { class: "core" }, h("span", { class: "swatch" }), "The list"),
          [...bands].reverse().map(({ cls, name }) => h("li", { class: cls }, h("span", { class: "swatch" }), name)),
        ),
      ),
    ),
    h("p", { class: "lede" }, "Relays and apps can download both to let in the strangers worth hearing from. A key that is in neither is unknown, and unknown is not a no."),
    h("p", { class: "lede" }, "The list also tells ", h("a", { href: "#/stats" }, "which relays, servers and domains people use"), ", without the bots."),
  ];
}

const percent = (part, whole) => {
  const share = (100 * part) / whole;
  if (share > 0 && share < 1) return "<1%";
  return share > 99 && share < 100 ? ">99%" : `${Math.round(share)}%`;
};

// What came of the last test of a name. A server answers or not, a domain can also be wrong
// about some of the people who name it.
function lastTest({ tested, working = 0, silent = 0 }, isServer) {
  if (!tested) return { says: "Not known" };
  if (silent === tested) return { says: "Silent", silent: true };
  return { says: isServer ? "Answers" : `${percent(working, tested)} valid` };
}

function rankingTable(column, { people: users, top }, isServer) {
  const line = ({ name, people: n, ...tested }) => {
    const { says, silent } = lastTest(tested, isServer);
    const bar = h("span", { class: "bar" });
    bar.style.width = `${(100 * n) / users}%`;
    return h(
      "tr",
      { class: silent && "silent" },
      h("th", { scope: "row" }, name),
      h("td", { class: "track", "aria-hidden": "true" }, bar),
      h("td", { class: "keys" }, percent(n, users)),
      h("td", { class: "count" }, fmt(n)),
      h("td", { class: "state" }, says),
    );
  };
  const rows = h("tbody", {}, top.slice(0, RANKS_SHOWN).map(line));
  const rest = top.length > RANKS_SHOWN && h("button", { class: "more", type: "button" }, `Show ${fmt(top.length - RANKS_SHOWN)} more`);
  if (rest) {
    rest.addEventListener("click", () => {
      rows.append(...top.slice(RANKS_SHOWN).map(line));
      rest.remove();
    });
  }
  const head = (name, attrs) => h("th", { scope: "col", ...attrs }, name);
  return [
    h(
      "table",
      { class: "ranking" },
      h("thead", {}, h("tr", {}, head(column), h("td", { class: "track" }), head("Share", { class: "keys" }), head("People", { class: "count" }), head("Last test", { class: "state" }))),
      rows,
    ),
    rest,
  ].filter(Boolean);
}

// People name relays and servers in several lists, one for each use. One is shown at a time.
function byUse(uses, rankings, picked, draw) {
  const there = Object.keys(uses).filter((use) => rankings[use]);
  if (!there.length) return h("p", { class: "lede" }, "No one on the list names any.");
  if (!there.includes(statsPicks[picked])) statsPicks[picked] = there[0];
  const shown = h("div", {});
  const show = (use) => shown.replaceChildren(...draw(rankings[use], uses[use]));
  const choices = there.map((use) => {
    const radio = h("input", { type: "radio", id: `${picked}-${use}`, name: picked, value: use, checked: statsPicks[picked] === use });
    radio.addEventListener("change", () => {
      statsPicks[picked] = use;
      show(use);
    });
    return h("label", { class: "chip" }, radio, uses[use].name, h("span", { class: "n" }, fmt(rankings[use].people)));
  });
  show(statsPicks[picked]);
  return [h("fieldset", { class: "uses" }, h("legend", { class: "hidden" }, "What for"), h("div", { class: "chips" }, choices)), shown];
}

function statsView() {
  document.title = "What the list uses, Agate";
  const intro = h("header", { class: "intro" }, h("h1", {}, "What the list uses"));
  const stats = need("stats", (stats) => stats, again);
  if (!stats) return [intro, h("p", { class: "notice" }, stats === undefined ? "Loading the stats..." : missing("The stats"))];

  const { people: all, min_people: min, relays, blossom, lightning, nip05 } = stats;
  intro.append(
    h("p", { class: "lede" }, `The relays, the servers and the addresses that the ${fmt(all)} people on the list name. Each of them was read, so no bot or throwaway key is counted here.`),
    h("p", { class: "lede" }, "This is what they name, which is not always what they use: apps fill much of it for them, and some of it is years old."),
  );
  const have = ({ people: n }, what) => `${count(n, "person", "people")} on the list, ${percent(n, all)} of it, ${what}.`;
  const servers = (kind) => (ranking, { says, list }) => {
    const { tested, silent = 0, top } = ranking;
    return [
      h("p", { class: "lede" }, have(ranking, `${says} (${list})`), tested > 0 && ` ${percent(silent, tested)} of the times they name a ${kind}, it no longer answers.`),
      ...(top.length ? rankingTable(capital(kind), ranking, true) : [h("p", { class: "caption" }, `No ${kind} is named by ${fmt(min)} people yet, so none is shown.`)]),
    ];
  };
  const domains = (ranking, works) => {
    const { tested, working = 0, alone, top } = ranking;
    return [
      h(
        "p",
        { class: "lede" },
        have(ranking, "have one"),
        tested > 0 && ` ${works} ${percent(working, tested)} of them.`,
        alone > 0 && ` ${count(alone, "person has", "people have")} a domain that no one else on the list uses.`,
      ),
      top.length > 0 && rankingTable("Domain", ranking, false),
    ];
  };
  const section = (title, ...content) => h("section", { class: "given" }, [h("h2", {}, title), content].flat(Infinity));
  return [
    intro,
    section("Relays", byUse(RELAY_USES, relays, "relays", servers("relay"))),
    section("Blossom servers", byUse(SERVER_USES, blossom, "blossom", servers("server"))),
    section("Lightning addresses", domains(lightning, "The domain takes payments for")),
    section("NIP-05 addresses", domains(nip05, "The domain confirms it for")),
    h(
      "p",
      { class: "source" },
      `A share is out of the people who name at least one, and someone can name several relays or servers. A name that fewer than ${fmt(min)} people use is not shown, since it could point at one of them. Relays and servers are called every day from the server of Agate, and are silent when they miss two calls in a row, until they answer again. Addresses are looked up every week: one is valid when its domain takes payments for it, or gives the name to the key. `,
      h("a", { href: "data/stats.json", download: true }, "Download the stats as JSON"),
      ".",
    ),
  ];
}

const followedBy = (n) => h("span", { class: "keys" }, fmt(n), h("span", { class: "hidden" }, ` ${n === 1 ? "follower" : "followers"} on the list`));

function listView() {
  document.title = "The list, Agate";
  const all = [...listed.values()];
  const shown = () => [...all].sort(SORTS[picks.sort].by);
  const { rows, status, more, draw } = paged(picks, all, shown, (who) =>
    h("a", { class: "row reason", href: `#/key/${who.npub}` }, avatar(who), identity(who), h("span", { class: "note" }, why(who)), followedBy(who.followers)),
  );
  draw();
  return [
    h(
      "header",
      { class: "intro" },
      h("h1", {}, "The list"),
      h("p", { class: "lede" }, `${count(listed.size, "person was", "people were")} read one by one, and take part in good faith. Being followed is no condition: no one else on the list follows ${fmt(all.filter((who) => !who.followers).length)} of them.`),
      h("p", { class: "lede" }, "Who gets on it is decided in ", h("a", { href: SOURCE, rel: "noopener" }, "nostr-allowlist"), ", with the rules and the history."),
    ),
    h("div", { class: "tools" }, h("div", { class: "picks" }, h("label", {}, "Sort by ", picker(picks, "sort", Object.entries(SORTS).map(([id, sort]) => [id, sort.name]), draw)))),
    status,
    h("div", { class: "cols reason", "aria-hidden": "true" }, h("span", { class: "col-who" }, "Person"), h("span", {}, "Why they are here"), h("span", { class: "keys" }, "Followers")),
    rows,
    more,
    h("p", { class: "source" }, "A follower here is someone on the list. ", h("a", { href: `${SOURCE}/raw/main/pubkeys.txt`, rel: "noopener" }, "Download the keys"), "."),
  ];
}

function haloView() {
  document.title = "The halo, Agate";
  const intro = h(
    "header",
    { class: "intro" },
    h("h1", {}, "The halo"),
    h("p", { class: "lede" }, `${count(haloSize, "key", "keys")} that at least ${fmt(data.min_followers)} people on the list follow. No one read them: an app that wants to be sure of more can ask for more followers.`),
    h("p", { class: "lede" }, "A key that two people on the list reported is taken out. The halo brings no one in, and has no halo itself."),
  );
  if (!haloSize) return [intro, h("p", { class: "notice" }, "No one is in the halo yet.")];

  const shape = (rows) => rows.map((row) => ({ person: person(row), followers: row.followers }));
  const row = ({ person: who, followers }, i, most) =>
    h(
      "a",
      { class: "row", href: `#/key/${who.npub}` },
      h("span", { class: "rank" }, fmt(i + 1)),
      avatar(who),
      identity(who),
      strip([followers], followers, most, count(followers, "follower", "followers"), "n"),
      followedBy(followers),
    );
  const rows = h("ol", { class: "rows" });
  const status = h("p", { class: "status", "aria-live": "polite" });
  const more = h("button", { class: "more", type: "button" });
  const draw = () => {
    // A sync may have moved someone from a page to the next one since the first was read.
    const found = new Map();
    let page = 0;
    let part;
    do {
      part = need(`halo/${page}`, shape, draw);
      for (const followed of part ?? []) if (!found.has(followed.person)) found.set(followed.person, followed);
      page++;
    } while (part && found.size < haloPicks.limit && page * data.halo_page < haloSize);

    const drawn = [...found.values()].slice(rows.children.length, haloPicks.limit);
    const most = found.values().next().value?.followers;
    rows.append(...drawn.map((followed, i) => h("li", {}, row(followed, rows.children.length + i, most))));
    status.replaceChildren(...[part === null ? missing("The rest of the halo") : part === undefined ? "Loading..." : ""].flat());
    const left = haloSize - rows.children.length;
    more.hidden = !part || left <= 0;
    more.textContent = `Show ${fmt(Math.min(PAGE, left))} more`;
  };
  more.addEventListener("click", () => {
    haloPicks.limit += PAGE;
    draw();
  });
  draw();
  return [
    intro,
    h("div", { class: "cols", "aria-hidden": "true" }, h("span", { class: "col-who" }, "Person"), h("span", { class: "col-keys" }, "People on the list who follow them")),
    rows,
    status,
    more,
    h("p", { class: "source" }, h("a", { href: "data/halo.json", download: true }, "Download the halo as JSON"), ", each key with its number of followers on the list."),
  ];
}

function proofLink(proof, at) {
  return h(
    "span",
    { class: "when" },
    day(at),
    h("a", { class: "proof", href: `${VIEWER}/${encode("note", proof)}`, rel: "noopener", title: `Event ${proof}` }, "Proof"),
  );
}

const ask = (title, text) => h("a", { href: `${SOURCE}/issues/new?title=${encodeURIComponent(title)}`, rel: "noopener" }, text);

function reviewOf(who) {
  const { review } = who;
  const once = review && review.label !== "reviewed";
  return h(
    "section",
    { class: "given" },
    h("h2", {}, "Why they are on the list"),
    h("p", { class: "sum spaced" }, `${why(who)}.`.replace(/\.\.$/, ".")),
    once && h("p", { class: "caption" }, "They were added for this work alone, and have yet to be read on everything they do."),
    h("p", { class: "links" }, review?.url && h("a", { href: review.url, rel: "noopener" }, once ? "See this work" : "Read an event that shows it"), ask(`Contest ${who.npub}`, "Contest it")),
  );
}

// The most followed people, and a button for the others.
function firstOf(people, line) {
  const sorted = [...people].sort(SORTS.most.by);
  const shown = h("ul", { class: "engagers" }, sorted.slice(0, VOUCHERS_SHOWN).map(line));
  if (sorted.length <= VOUCHERS_SHOWN) return shown;
  const rest = h("button", { class: "more", type: "button" }, `Show ${fmt(sorted.length - VOUCHERS_SHOWN)} more`);
  rest.addEventListener("click", () => {
    shown.append(...sorted.slice(VOUCHERS_SHOWN).map(line));
    rest.remove();
  });
  return [shown, rest];
}

function followersOf(near) {
  const { followers } = near;
  if (!followers.length) return null;
  const line = (by) =>
    h("li", { class: "follower" }, h("a", { class: "by", href: `#/key/${by.npub}` }, avatar(by), identity(by)), by.follows && proofLink(by.follows.id, by.follows.at));
  return h(
    "section",
    { class: "given" },
    h("h2", {}, "Who on the list follows them"),
    h("p", { class: "caption" }, "The date is that of the whole follow list, the last time it changed."),
    firstOf(followers, line),
  );
}

function reportersOf(who, { reporters }) {
  if (!reporters.length) return null;
  const line = (by) => h("li", { class: "follower" }, h("a", { class: "by", href: `#/key/${by.npub}` }, avatar(by), identity(by)));
  return h(
    "section",
    { class: "given" },
    h("h2", {}, "Who on the list reported them"),
    h("p", { class: "caption" }, "Two people are enough to take a key out of the halo, whatever their reasons."),
    firstOf(reporters, line),
    h("p", { class: "links" }, h("a", { href: `#/moderation/${who.npub}` }, "Read the reports, and say whether they are justified")),
  );
}

function verdict(who, near) {
  const { pubkey } = who;
  const followed = (n) => `${count(n, "person on the list follows", "people on the list follow")} this key`;
  if (onList(pubkey)) {
    const byHand = [
      followsIgnored.has(pubkey) && " Its follows count for no one: that was decided by hand.",
      reportsIgnored.has(pubkey) && " Its reports are ignored: that was decided by hand.",
    ];
    return ["On the list.", ...byHand.filter(Boolean)].join("");
  }
  const gone = removed.get(pubkey);
  if (gone) return `Taken off the list for ${REMOVED_FOR[gone.label] ?? gone.label}. It stays out of the halo, however many people follow it.`;
  if (keptOut.has(pubkey)) return "Kept out of the halo by hand, however many people follow it.";
  if (near.state === "loading") return "Looking for who follows this key...";
  if (near.state === "missing") return "Not on the list. Who follows this key could not be read, so it may be in the halo.";
  const n = near.followers.length;
  if (near.inHalo) return `In the halo: ${followed(n)}. No one read it.${keptIn.has(pubkey) ? " The reports do not take it out: that was decided by hand." : ""}`;
  if (near.reporters.length) return `Taken out of the halo: ${count(near.reporters.length, "person", "people")} on the list reported this key, and ${fmt(n)} follow it. No one read it.`;
  return `Unknown. ${n ? followed(n) : "No one on the list follows this key"}, and the halo asks for ${fmt(data.min_followers)}. Unknown is not a no.`;
}

function keyView(npub) {
  const decoded = decode(npub);
  if (decoded?.hrp !== "npub" || decoded.hex.length !== 64) return lost();
  const near = neighbour(decoded.hex);
  const who = known(decoded.hex);
  const gone = removed.get(who.pubkey);
  const out = gone || keptOut.has(who.pubkey);
  document.title = `${label(who)}, Agate`;

  const copy = h("button", { class: "copy", type: "button" }, "Copy");
  copy.addEventListener("click", async () => {
    await navigator.clipboard.writeText(who.npub);
    copy.textContent = "Copied";
    setTimeout(() => (copy.textContent = "Copy"), 1500);
  });

  return [
    h(
      "header",
      { class: "profile" },
      avatar(who, "big"),
      h(
        "div",
        {},
        h("h1", {}, label(who)),
        who.nip05 && h("p", { class: "handle" }, who.nip05),
        who.about && h("p", { class: "about" }, who.about),
        h("p", { class: "keyline" }, h("code", {}, who.npub), copy, h("a", { href: `${VIEWER}/${who.npub}`, rel: "noopener" }, "Open on njump")),
        h("p", { class: `verdict ${onList(who.pubkey) || near.inHalo ? "listed" : ""}` }, verdict(who, near)),
        gone && h("p", {}, `${capital(gone.text)}. `, gone.url && h("a", { href: gone.url, rel: "noopener" }, "Read an event that shows it")),
        !onList(who.pubkey) && !out && h("p", { class: "links" }, ask(`Review ${who.npub}`, "Ask for a review")),
      ),
    ),
    onList(who.pubkey) && reviewOf(who),
    !out && reportersOf(who, near),
    !out && followersOf(near),
  ];
}

// What the reader does on the moderation pages. `mine` holds the opinions they signed, by the id
// of the report, and is `undefined` until it was asked for.
const desk = { reason: "", where: "", limit: PAGE, drafts: new Map(), open: new Set(), mine: undefined, unread: false };

function opinionsReady() {
  const pubkey = signedIn();
  if (!pubkey || desk.mine) return;
  const mine = (desk.mine = new Map());
  opinionsOf(pubkey)
    .then((found) => found.forEach((opinion, report) => mine.has(report) || mine.set(report, opinion)))
    .catch(() => (desk.unread = true))
    .then(() => desk.mine === mine && current?.kind === "moderation" && again());
}

const moderatorKeys = new Set();
const moderates = ({ pubkey }) => moderatorKeys.has(pubkey);

function signedInAgain() {
  desk.mine = undefined;
  desk.unread = false;
  again();
}

const reasonOf = ({ reason }) => (reason == null ? "none" : reason in REASONS ? reason : "other");
const involved = (made, report) => [made.person.pubkey, report.by.pubkey].includes(signedIn());
const answerTo = (report) => report.events.map(({ id }) => desk.mine?.get(id)).find(Boolean);
const waiting = (made) => made.reports.filter((report) => !answerTo(report) && !involved(made, report));
const waits = (made) => waiting(made).length > 0;

function shapeCases({ moderators = [], keys, cases }) {
  const who = keys.map(person);
  for (const key of moderators) moderatorKeys.add(key);
  return cases.map((made) => {
    const reports = made.reports.map((report) => {
      const opinions = (report.opinions ?? []).map((opinion) => ({ ...opinion, by: who[opinion.by] }));
      return { ...report, by: who[report.by], opinions, outside: STANCES.map((stance) => report.outside?.[stance] ?? 0) };
    });
    return {
      person: who[made.key],
      where: made.listed ? "list" : made.taken_out ? "out" : "halo",
      reports,
      latest: Math.max(...reports.map(({ events }) => events.at(-1).at)),
      // A moderator can answer everything: the others still have to be asked.
      heard: Math.min(...reports.map(({ opinions }) => opinions.filter(({ by }) => !moderates(by)).length)),
    };
  });
}

// Those that wait for an opinion come first, and how many reports someone got has no say in it.
const queued = (cases) => [...cases].sort((a, b) => waits(b) - waits(a) || a.heard - b.heard || b.latest - a.latest);

function accountBar() {
  const pubkey = signedIn();
  if (!pubkey) return null;
  const who = known(pubkey);
  const leave = h("button", { class: "copy", type: "button" }, "Sign out");
  leave.addEventListener("click", () => {
    signOut();
    signedInAgain();
  });
  return h(
    "div",
    { class: "account" },
    h("a", { class: "by", href: `#/key/${who.npub}` }, avatar(who), identity(who)),
    leave,
    !onList(pubkey) && !moderates(who) && h("p", { class: "caption" }, "This key is not on the list, so its answers are counted apart."),
    desk.unread && h("p", { class: "caption" }, "Your earlier answers could not be read, so you may see a question again."),
  );
}

function qrCode(rows) {
  const path = rows.flatMap((row, y) => row.map((dark, x) => dark && `M${x} ${y}h1v1h-1z`)).filter(Boolean);
  const code = svg("svg", { viewBox: `0 0 ${rows.length} ${rows.length}`, class: "qr", role: "img", "aria-label": "QR code for a signer app", "shape-rendering": "crispEdges" });
  code.append(svg("path", { d: path.join("") }));
  return code;
}

const approval = (box) => (address) => {
  if (!/^https:\/\//.test(address)) return;
  box.replaceChildren("Your signer asks you to approve on ", h("a", { href: address, target: "_blank", rel: "noopener" }, new URL(address).host), ".");
};

/** Waits for what `work` asks the signer, until the reader gives up. */
function askSigner(status, work, asked = new AbortController()) {
  const says = h("span", {}, "Waiting for your signer...");
  const cancel = h("button", { class: "copy", type: "button" }, "Cancel");
  cancel.addEventListener("click", () => asked.abort());
  status.replaceChildren(says, " ", cancel);
  return new Promise((resolve, reject) => {
    asked.signal.addEventListener("abort", () => reject(new Error("Cancelled.")));
    work(asked.signal, approval(says)).then(resolve, reject);
  });
}

let invitation = null;

function signIn() {
  const status = h("p", { class: "caption", role: "status" });
  let last = null;
  const attempt = async (button, work) => {
    last?.abort();
    const asked = (last = new AbortController());
    button.disabled = true;
    try {
      await askSigner(status, work, asked);
      invitation?.abort();
      signedInAgain();
    } catch (error) {
      if (last === asked) status.textContent = error?.message || String(error);
      button.disabled = false;
    }
  };

  const extension = h("button", { class: "more", type: "button" }, "Browser extension");
  extension.addEventListener("click", () => attempt(extension, useExtension));
  const far = h("button", { class: "more", type: "button", "aria-expanded": "false" }, "Remote signer");
  const panel = h("div", { class: "remote", hidden: true });
  far.addEventListener("click", async () => {
    panel.hidden = !panel.hidden;
    far.setAttribute("aria-expanded", String(!panel.hidden));
    invitation?.abort();
    if (panel.hidden) return;

    const address = h("input", { type: "text", placeholder: "bunker://...", "aria-label": "Address of your signer", autocomplete: "off", autocapitalize: "off", spellcheck: "false" });
    const connect = h("button", { class: "more", type: "submit" }, "Connect");
    const form = h("form", {}, address, connect);
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      attempt(connect, (signal, onauth) => useBunker(address.value.trim(), signal, onauth));
    });
    const scan = h("div", { class: "scan" }, h("p", { class: "caption" }, "Preparing an address..."));
    panel.replaceChildren(scan, h("p", {}, "Or paste the address that your signer gives:"), form);

    const waiting = (invitation = new AbortController());
    try {
      const { uri, qr, connected } = await invite(waiting.signal, approval(status));
      const copy = h("button", { class: "copy", type: "button" }, "Copy the address");
      copy.addEventListener("click", async () => {
        await navigator.clipboard.writeText(uri);
        copy.textContent = "Copied";
      });
      scan.replaceChildren(qrCode(qr), h("div", {}, h("p", {}, "Scan this with your signer app, or ", h("a", { href: uri }, "open it on this device"), "."), copy));
      await connected;
      signedInAgain();
    } catch (error) {
      if (!waiting.signal.aborted) scan.replaceChildren(h("p", { class: "caption" }, `No signer answered: ${error.message}`));
    }
  });
  return h("div", { class: "sign-in" }, h("p", {}, "Sign in to publish it:"), h("div", { class: "ways" }, extension, far), status, panel);
}

function moderationView() {
  document.title = "Moderation, Agate";
  const intro = h("header", { class: "intro" }, h("h1", {}, "Are these reports justified?"));
  opinionsReady();
  const cases = need("moderation", shapeCases, again);
  if (!cases) return [intro, h("p", { class: "notice" }, cases === undefined ? "Loading the reports..." : missing("The reports"))];

  const reports = cases.flatMap((made) => made.reports);
  intro.append(
    h(
      "p",
      { class: "lede" },
      `People on the list signed ${count(reports.length, "report", "reports")} on ${count(cases.length, "person", "people")} on the list or around it. Two reports by different people take a key out of the halo, but no one off the list.`,
    ),
    h("p", { class: "lede" }, "Anyone can say whether a report is justified. Your answer is a public event that you sign. It changes nothing by itself, but it helps to decide by hand who to put back."),
  );
  if (!cases.length) return [intro, h("p", { class: "notice" }, "There is no report to look at.")];

  const all = queued(cases);
  const shown = () =>
    all.filter((made) => (!desk.reason || made.reports.some((report) => reasonOf(report) === desk.reason)) && (!desk.where || made.where === desk.where));
  const { rows, status, more, draw } = paged(desk, all, shown, caseRow);
  const reasons = Object.keys(REASONS).filter((reason) => reports.some((report) => reasonOf(report) === reason));
  draw();
  return [
    intro,
    accountBar(),
    h(
      "div",
      { class: "tools" },
      h(
        "div",
        { class: "picks" },
        h("label", {}, "Reported for ", picker(desk, "reason", [["", "any reason"], ...reasons.map((reason) => [reason, REASONS[reason][0].toLowerCase()])], draw)),
        h("label", {}, "Who ", picker(desk, "where", [["", "anyone"], ["list", "on the list"], ["halo", "in the halo"], ["out", "taken out of the halo"]], draw)),
      ),
    ),
    status,
    rows,
    more,
    h("p", { class: "source" }, h("a", { href: "data/moderation.json", download: true }, "Download the reports and the answers as JSON")),
  ];
}

// The picture of someone reported is not loaded: it may be what they were reported for.
const faceless = ({ pubkey }, size) => avatar({ pubkey }, size);

function caseRow(made) {
  const { person: who, reports, latest, heard } = made;
  const reasons = [...new Set(reports.map((report) => REASONS[reasonOf(report)][0]))];
  const answered = signedIn() && !waits(made);
  return h(
    "a",
    { class: "row result", href: `#/moderation/${who.npub}` },
    faceless(who),
    identity(who),
    h(
      "span",
      { class: "note" },
      `${reasons.join(", ")}. ${count(reports.length, "report", "reports")}, ${reports.length > 1 ? "the last " : ""}on `,
      day(latest),
      `. ${answered ? "You answered." : heard ? "" : "Waiting for an answer."}`,
    ),
  );
}

function caseView(npub) {
  const decoded = decode(npub);
  if (decoded?.hrp !== "npub" || decoded.hex.length !== 64) return lost();
  opinionsReady();
  const back = h("p", { class: "back" }, h("a", { href: "#/moderation" }, "All the reports"));
  const cases = need("moderation", shapeCases, again);
  if (!cases) return [back, h("p", { class: "notice" }, cases === undefined ? "Loading the reports..." : missing("The reports"))];
  const made = cases.find(({ person: who }) => who.pubkey === decoded.hex);
  if (!made) return [back, h("p", { class: "notice" }, "No one on the list reported this key, or the key is neither on the list nor in its halo. ", h("a", { href: `#/key/${npub}` }, "See what Agate knows about it"), ".")];

  const who = made.person;
  document.title = `Reports on ${label(who)}, Agate`;
  const standing = h("p", { class: "verdict" });
  const stand = () => (standing.textContent = verdict(who, neighbour(who.pubkey, stand)));
  stand();
  const next = queued(cases).find((other) => other !== made && waits(other));
  return [
    back,
    h(
      "header",
      { class: "profile" },
      faceless(who, "big"),
      h(
        "div",
        {},
        h("h1", {}, label(who)),
        who.nip05 && h("p", { class: "handle" }, who.nip05),
        who.about && h("p", { class: "about" }, who.about),
        h("p", { class: "keyline" }, h("code", {}, who.npub), h("a", { href: `#/key/${who.npub}` }, "See their picture and what Agate knows about them")),
        standing,
      ),
    ),
    accountBar(),
    reportsOn(made),
    next && h("p", { class: "next" }, h("a", { href: `#/moderation/${next.person.npub}` }, `Next: ${label(next.person)}`)),
  ];
}

function reportsOn(made) {
  const answered = [];
  // An answer can be about several reports, and it changes how many wait for one.
  const redraw = () => answered.forEach((draw) => draw());
  return [...made.reports].reverse().map((report) => {
    const answer = h("div", { class: "answer" });
    const draw = () => {
      const opinion = answerTo(report);
      const asking = !involved(made, report) && (!opinion || desk.open.has(report));
      answer.replaceChildren(...[asking ? question(made, report, opinion, redraw) : answers(made, report, opinion, draw)].flat(Infinity).filter(Boolean));
    };
    answered.push(draw);
    draw();
    return h("section", { class: "membership" }, filed(made, report), answer);
  });
}

const reportedFor = ({ reason }) => (reason && !(reason in REASONS) ? `Reported for "${reason}"` : REASONS[reason ?? "none"][1]);

function filed(made, report) {
  const { by, events } = report;
  const once = events.length === 1;
  const byline = h("a", { class: "by", href: `#/key/${by.npub}` }, avatar(by), identity(by));
  const line = ({ id, at, text, note }) => [
    !once && h("p", { class: "filed" }, proofLink(id, at)),
    text && h("p", { class: "said" }, h("q", {}, text)),
    note && reportedNote(note, made.person),
  ];
  const latest = [...events].reverse();
  const shown = h("div", {}, latest.slice(0, ACTS_SHOWN).flatMap(line));
  const rest = events.length > ACTS_SHOWN && h("button", { class: "more", type: "button" }, `Show ${fmt(events.length - ACTS_SHOWN)} more`);
  if (rest) {
    rest.addEventListener("click", () => {
      shown.append(...latest.slice(ACTS_SHOWN).flatMap(line).filter(Boolean));
      rest.remove();
    });
  }
  return [
    h("h2", {}, reportedFor(report), !once && `, ${fmt(events.length)} times`),
    h("div", { class: "follower" }, byline, once && proofLink(events[0].id, events[0].at)),
    shown,
    rest,
    !events.some(({ note }) => note) && h("p", { class: "caption" }, "This is about the person as a whole, not about a note."),
  ].filter(Boolean);
}

function reportedNote(id, reported) {
  const box = h("div", { class: "quoted" });
  const away = () => h("a", { href: `${VIEWER}/${encode("note", id)}`, rel: "noopener" }, "Open on njump");
  const show = h("button", { class: "more", type: "button" }, "Show the note it is about");
  show.addEventListener("click", async () => {
    show.disabled = true;
    show.textContent = "Looking for the note...";
    const event = await eventById(id);
    if (!event) {
      box.replaceChildren(h("p", { class: "caption" }, "The relays that Agate asks do not have this note: it may have been deleted. ", away()));
      return;
    }
    const text = event.kind === 4 ? "" : event.content.trim();
    const author = known(event.pubkey);
    box.replaceChildren(
      ...[
        text ? h("blockquote", {}, text.length > NOTE_CHARS ? `${text.slice(0, NOTE_CHARS)}...` : text) : h("p", {}, event.kind === 4 ? "This is an encrypted message, which no one else can read." : "There is no text in it."),
        event.pubkey !== reported.pubkey && h("p", {}, "It was written by ", h("a", { href: `#/key/${author.npub}` }, label(author)), ", not by the person reported."),
        h("p", { class: "caption" }, "Written on ", day(event.created_at), ". Pictures and videos are not loaded here. ", away()),
      ].filter(Boolean),
    );
  });
  box.append(show);
  return box;
}

function question(made, report, opinion, redraw) {
  const { opinions, outside } = report;
  const { id } = report.events[0];
  if (!desk.drafts.has(report)) desk.drafts.set(report, { stance: opinion?.stance, text: opinion?.text ?? "", all: false });
  const draft = desk.drafts.get(report);
  const alike = waiting(made).filter((other) => other !== report && other.reason === report.reason);

  const rest = h("div", { class: "publish", hidden: !draft.stance });
  const choices = STANCES.map((stance, i) => {
    const radio = h("input", { type: "radio", id: `${stance}-${id}`, name: id, value: stance, checked: draft.stance === stance });
    radio.addEventListener("change", () => {
      draft.stance = stance;
      rest.hidden = false;
    });
    return h("label", { class: `chip s${i}` }, radio, h("span", { class: "swatch" }), SAYS[i]);
  });

  const why = h("textarea", { id: `why-${id}`, rows: "2", maxlength: String(OPINION_CHARS) });
  why.value = draft.text;
  why.addEventListener("input", () => (draft.text = why.value));
  rest.append(h("label", { class: "because" }, "Why? You can leave this empty.", why));
  if (alike.length) {
    const all = h("input", { type: "checkbox", id: `all-${id}`, checked: draft.all });
    all.addEventListener("change", () => (draft.all = all.checked));
    const others = `the ${count(alike.length, "other report", "other reports")}`;
    rest.append(h("label", { class: "alike" }, all, ` Say the same of ${others} on them ${report.reason == null ? "that give no reason" : "for the same reason"}`));
  }
  if (signedIn()) {
    const status = h("p", { class: "caption", role: "status" }, "Everyone can read your answer, the person reported too.");
    const send = h("button", { class: "more", type: "button" }, "Sign and publish");
    send.addEventListener("click", async () => {
      const stance = draft.stance;
      const text = draft.text.trim();
      const judged = draft.all ? [report, ...alike] : [report];
      const ids = judged.flatMap(({ events }) => events.map((event) => event.id));
      send.disabled = true;
      try {
        const event = await askSigner(status, (_, onauth) => sign(opinionOn(ids, stance, text, opinion?.at), onauth));
        status.textContent = "Publishing...";
        await publish(event);
        for (const reported of ids) desk.mine.set(reported, { stance, text, at: event.created_at, proof: event.id });
        for (const done of judged) desk.drafts.delete(done);
        desk.open.delete(report);
        redraw();
        document.getElementById(`answer-${id}`).focus({ preventScroll: true });
      } catch (error) {
        status.textContent = error?.message || String(error);
        send.disabled = false;
      }
    });
    rest.append(send, status);
  } else {
    rest.append(signIn());
  }

  const heard = opinions.length + outside.reduce((a, b) => a + b, 0);
  return [
    h("fieldset", {}, h("legend", {}, "Is this report justified?"), h("div", { class: "chips" }, choices)),
    rest,
    h("p", { class: "caption" }, heard && !opinion ? `There ${heard === 1 ? "is" : "are"} ${count(heard, "answer", "answers")} already. You see ${heard === 1 ? "it" : "them"} once you gave yours.` : !opinion && "No one answered yet."),
  ];
}

const stanceCount = (counts) => sentence(SAYS.map((says, i) => counts[i] && `${fmt(counts[i])} ${["yes", "no", "can't tell"][i]}`).filter(Boolean));

function answers(made, report, opinion, draw) {
  const me = signedIn();
  const others = report.opinions.filter(({ by }) => by.pubkey !== me && !moderates(by));
  const moderators = report.opinions.filter(({ by }) => by.pubkey !== me && moderates(by));
  const counts = STANCES.map((stance) => others.filter((other) => other.stance === stance).length);
  // Agate counted the reader too, unless the answer is newer than what it read.
  const mine = opinion && !onList(me) && !moderatorKeys.has(me) && opinion.at < data.generated_at ? STANCES.indexOf(opinion.stance) : -1;
  const strangers = report.outside.map((n, i) => (i === mine ? Math.max(0, n - 1) : n));
  const apart = strangers.reduce((a, b) => a + b, 0);

  const change = h("button", { class: "copy", type: "button" }, "Change it");
  change.addEventListener("click", () => {
    desk.open.add(report);
    draw();
  });
  const line = ({ by, stance, text, proof, at }) =>
    h(
      "li",
      { class: "engager" },
      h("a", { class: "by", href: `#/key/${by.npub}` }, avatar(by), identity(by)),
      h(
        "ul",
        { class: "acts" },
        h(
          "li",
          { class: `act s${STANCES.indexOf(stance)}` },
          h("span", { class: "swatch" }),
          h("span", { class: "what" }, h("span", { class: "did" }, SAYS[STANCES.indexOf(stance)]), text && [" ", h("q", {}, text)]),
          proofLink(proof, at),
        ),
      ),
    );
  return [
    opinion
      ? h("p", { class: "sum", id: `answer-${report.events[0].id}`, tabindex: "-1" }, `Your answer: ${SAYS[STANCES.indexOf(opinion.stance)]}. `, change)
      : h("p", { class: "caption" }, made.person.pubkey === me ? "This report is about you, so it is for others to judge." : "You signed this report, so it is for others to judge."),
    moderators.length > 0 && [h("h3", {}, moderators.length > 1 ? "What the moderators say" : "What the moderator says"), h("ol", { class: "engagers" }, moderators.map(line))],
    others.length > 0 && [
      h("h3", {}, "What the list says"),
      strip(counts, 0, 0, stanceCount(counts), "s"),
      h("ol", { class: "engagers" }, others.map(line)),
    ],
    h(
      "p",
      { class: "caption" },
      !others.length && "No one else on the list answered yet. ",
      apart > 0 && `Outside the list: ${stanceCount(strangers)}. One person can hold many keys, so these are counted apart${apart >= OUTSIDERS_KEPT - 1 ? `, up to ${OUTSIDERS_KEPT}` : ""}. `,
      "Read on ", day(data.generated_at, times), ".",
    ),
  ];
}

function asKey(text) {
  const bare = text.replace(/^nostr:/, "");
  if (/^[0-9a-f]{64}$/i.test(bare)) return encode("npub", bare.toLowerCase());
  const decoded = decode(bare);
  return decoded?.hrp === "npub" && decoded.hex.length === 64 ? bare.toLowerCase() : null;
}

function searchView(query) {
  document.title = `${query}, Agate`;
  const needle = query.toLowerCase();
  const shape = (rows) => new Map(rows.map(([pubkey, name, nip05, followers]) => [person({ pubkey, name, nip05 }), followers]));
  const names = need("names", shape, again);
  const followed = (who) => who.followers ?? names?.get(who) ?? 0;
  const byKey = needle.startsWith("npub1");
  const hits = [...people.values()]
    .filter(
      (who) =>
        who.name?.toLowerCase().includes(needle) ||
        who.nip05?.toLowerCase().includes(needle) ||
        (byKey && who.npub.startsWith(needle)) ||
        who.pubkey.startsWith(needle),
    )
    .sort((a, b) => onList(b.pubkey) - onList(a.pubkey) || followed(b) - followed(a));

  const intro = h("header", { class: "intro" }, h("h1", { class: "quiet" }, `Matches for "${query}"`));
  const state = names === undefined ? "Looking through the halo..." : names === null && "Only the list was searched: the halo could not be read.";
  const status = state && h("p", { class: "status" }, state);
  if (!hits.length) {
    return [intro, status, names !== undefined && h("p", { class: "notice" }, "No name or key matches. To check a key, paste its whole npub or its 64 hex characters.")];
  }
  const note = (who) => {
    if (onList(who.pubkey)) return `On the list. ${why(who)}`;
    if (names?.has(who)) return `In the halo, followed by ${fmt(names.get(who))} people on the list`;
    return "Neither on the list nor in its halo";
  };
  return [
    intro,
    status,
    hits.length > RESULTS_SHOWN && h("p", { class: "status" }, `Showing the first ${RESULTS_SHOWN} of ${fmt(hits.length)}. Type more to narrow it down.`),
    h(
      "ul",
      { class: "rows plain" },
      hits.slice(0, RESULTS_SHOWN).map((who) => h("li", {}, h("a", { class: "row result", href: `#/key/${who.npub}` }, avatar(who), identity(who), h("span", { class: "note" }, note(who))))),
    ),
  ];
}

function lost() {
  document.title = "Agate";
  return [h("p", { class: "notice" }, "Nothing lives at this address. ", h("a", { href: "#/" }, "Go to the home page"))];
}

function route() {
  const [, kind = "", ...rest] = location.hash.split("/");
  const arg = decodeURIComponent(rest.join("/"));
  if (kind === "key") return { kind, arg, id: `key/${arg}` };
  if (kind === "moderation") return { kind, arg, id: arg ? `${kind}/${arg}` : kind };
  if (kind === "search" && arg.trim()) return { kind, arg: arg.trim(), id: "search" };
  if (kind === "") return { kind: "home", id: "" };
  return ["list", "halo", "stats"].includes(kind) && !arg ? { kind, id: kind } : { kind: "lost", id: "lost" };
}

const scrolls = new Map();
let current = null;
let lastPlace = "";

function render({ typing = false, still = false } = {}) {
  const from = current;
  const to = route();
  current = null;
  awaited.clear();
  if (!still) files.forEach((data, name) => data === null && files.delete(name));

  if (["home", "list", "halo", "stats"].includes(to.kind) || to.id === "moderation") lastPlace = to.id;
  if (to.kind !== "search") input.value = "";
  else if (document.activeElement !== input) input.value = to.arg;

  const tab = (kind, name, n) => h("a", { href: `#/${kind}`, "aria-current": to.kind === kind ? "page" : null }, name, n != null && [" ", h("span", { class: "n" }, fmt(n))]);
  nav.replaceChildren(tab("list", "The list", listed.size), tab("halo", "The halo", haloSize), tab("moderation", "Moderation"));

  const views = { home: homeView, list: listView, halo: haloView, stats: statsView, key: () => keyView(to.arg), search: () => searchView(to.arg), moderation: () => (to.arg ? caseView(to.arg) : moderationView()), lost };
  const writing = still && view.contains(document.activeElement) ? document.activeElement : null;
  const content = views[to.kind]();
  view.replaceChildren(...[content].flat(Infinity).filter(Boolean));
  view.className = to.kind;

  if (still) {
    current = to;
    if (writing?.id) resume(writing);
    return;
  }
  // Coming back from a key to its list lands where the reader left it.
  const back = (["list", "halo"].includes(to.kind) && from?.kind === "key") || (to.id === "moderation" && from?.kind === "moderation");
  scrollTo({ top: back ? (scrolls.get(to.id) ?? 0) : 0, behavior: "instant" });
  if (from && !typing) view.focus({ preventScroll: true });
  current = to;
}

// The page was drawn again under the reader: their cursor goes back where it was.
function resume({ id, selectionStart, selectionEnd }) {
  const field = document.getElementById(id);
  field?.focus({ preventScroll: true });
  if (selectionStart != null) field?.setSelectionRange(selectionStart, selectionEnd);
}

function go(hash, replace) {
  if (replace) {
    history.replaceState(null, "", hash);
    render({ typing: true });
  } else {
    location.hash = hash;
  }
}

let typed;
input.addEventListener("input", () => {
  clearTimeout(typed);
  typed = setTimeout(() => {
    const query = input.value.trim();
    const key = asKey(query);
    const searching = current?.kind === "search";
    if (key) go(`#/key/${key}`, false);
    else if (query) go(`#/search/${encodeURIComponent(query)}`, searching);
    else if (searching) go(`#/${lastPlace}`, true);
  }, 120);
});
document.getElementById("lookup").addEventListener("submit", (event) => event.preventDefault());

history.scrollRestoration = "manual";
addEventListener("scroll", () => current && scrolls.set(current.id, scrollY), { passive: true });
addEventListener("hashchange", () => render({ typing: document.activeElement === input }));

if (await load()) {
  const links = (keys) =>
    [...keys].flatMap((pubkey, i) => {
      const who = known(pubkey);
      const link = h("a", { href: `#/key/${who.npub}` }, label(who));
      return i ? [", ", link] : [link];
    });
  const byHand = (keys, text) => (keys.size ? [h("p", {}, text, links(keys), ".")] : []);
  foot.append(
    h("p", {}, "A key that is neither on the list nor in its halo is unknown, and unknown is not a no. What puts a key there is a signed Nostr event that you can read."),
    ...byHand(keptOut, "Kept out of the halo by hand: "),
    ...byHand(followsIgnored, "On the list, but their follows count for no one: "),
    ...byHand(reportsIgnored, "On the list, but their reports are ignored: "),
    ...byHand(keptIn, "Kept in the halo by hand, whatever the reports: "),
    h("p", {}, "Built on ", day(data.generated_at), " from ", h("a", { href: SOURCE, rel: "noopener" }, "nostr-allowlist"), " and events seen on Nostr relays. The code is on ", h("a", { href: CODE, rel: "noopener" }, "GitHub"), "."),
  );
  render();
} else {
  view.replaceChildren(h("p", { class: "notice" }, "No list data found. Run ", h("code", {}, "agate site"), " to build it, then reload."));
}
