import { levels, moments } from "./axis.js";
import { decode, encode } from "./bech32.js";
import { pebble, slice, svg } from "./slice.js";

const LISTS = [
  { id: "articles", title: "Article authors", one: "Article author", who: "Author", work: "article", works: "articles" },
  { id: "specs", title: "Spec authors", one: "Spec author", who: "Author", work: "spec", works: "specs" },
  { id: "themes", title: "Theme creators", one: "Theme creator", who: "Creator", work: "theme", works: "themes" },
  { id: "repos", title: "Git developers", one: "Git developer", who: "Developer", work: "repository", works: "repositories" },
  { id: "wiki", title: "Wiki authors", one: "Wiki author", who: "Author", work: "wiki article", works: "wiki articles" },
  { id: "apps", title: "App developers", one: "App developer", who: "Developer", work: "app", works: "apps" },
  { id: "reports", title: "Reporters", one: "Reporter", who: "Reporter", work: "report", works: "reports", engaged: "confirmed", ofTheNetwork: true },
];
// Same order as ACTIONS in src/index.rs.
const ACTIONS = [
  { did: "commented", one: "comment", many: "comments" },
  { did: "replied", one: "reply", many: "replies" },
  { did: "reacted", one: "reaction", many: "reactions" },
  { did: "zapped", one: "zap", many: "zaps" },
  { did: "confirmed", one: "confirmation", many: "confirmations" },
  { did: "opened an issue", one: "issue", many: "issues" },
  { did: "sent a patch", one: "patch", many: "patches" },
  { did: "opened a pull request", one: "pull request", many: "pull requests" },
];
// A key that did several things gets the band of the costliest one.
const BAND_ORDER = [6, 7, 5, 0, 1, 3, 2, 4];
const VIEWER = "https://njump.me";
const PAGE = 200;
const ACTS_SHOWN = 3;
const RESULTS_SHOWN = 100;
const NAMES_SHOWN = 5;
const VOUCHERS_SHOWN = 10;
const HALOS_NAMED = 3;
const BANDS_CUT = 24;
// How much of a key src/site.rs writes to name a follower.
const KEY_START = 16;
const DAY = 86_400;

const view = document.getElementById("view");
const nav = document.getElementById("lists");
const foot = document.getElementById("foot");
const input = document.getElementById("q");

// Two halos never mix: following those who engage is worth less than following the list.
const HALOS = [
  ...LISTS.map((list) => ({ id: list.id, list, ring: "halo", whose: list.title.toLowerCase() })),
  ...LISTS.filter((list) => !list.ofTheNetwork).map((list) => ({ id: `${list.id}-engagers`, list, ring: "engagers-halo", whose: `people who engage with ${list.works}` })),
];

const people = new Map();
let journal = null;
// How many people are around each list. Who they are comes in other files.
let around = null;
// When each key of the network was last read.
const lastRead = new Map();
// What was decided by hand: keys taken out, keys whose engagement no longer counts, and
// keys that are no longer reporters.
const excluded = new Set();
const unheardKeys = new Set();
const unreliableReporters = new Set();
const seedKeys = new Set();
const numbers = new Intl.NumberFormat("en");
const dates = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short", year: "numeric" });
const times = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
const moment = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });
const TICKS = {
  Hours: new Intl.DateTimeFormat("en-GB", { hour: "2-digit", minute: "2-digit" }),
  Date: new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short" }),
  Month: new Intl.DateTimeFormat("en-GB", { month: "short" }),
  FullYear: new Intl.DateTimeFormat("en-GB", { year: "numeric" }),
};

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

function tally(counts) {
  return counts.map((n, action) => n && count(n, ACTIONS[action].one, ACTIONS[action].many)).filter(Boolean);
}

function breakdown(counts) {
  return counts
    .map((n, action) => n && `${fmt(n)} ${ACTIONS[action].did}`)
    .filter(Boolean)
    .join(", ");
}

// `on` holds the lists a key is on, `off` the ones it got engagement for without making it.
function stranger(pubkey) {
  let npub;
  return {
    pubkey,
    // Names bring tens of thousands of keys in, and few of them are shown.
    get npub() {
      return (npub ??= encode("npub", pubkey));
    },
    on: new Map(),
    off: new Map(),
    gave: [],
  };
}
const known = (pubkey) => people.get(pubkey) ?? stranger(pubkey);
const ofTheNetwork = (who) => seedKeys.has(who.pubkey) || who.on.size > 0;

function person(key) {
  const who = known(key.pubkey);
  people.set(key.pubkey, who);
  if (key.name) who.name = key.name;
  if (key.nip05) who.nip05 = key.nip05.replace(/^_@/, "");
  if (key.about) who.about = key.about;
  if (key.picture?.startsWith("https://")) who.picture = key.picture;
  return who;
}

function member(list, keys, raw, listed) {
  const works = raw.shown.map((work) => ({ ...work, acts: 0 }));
  const byKey = new Map();
  for (const entry of raw.engagement) {
    const act = { ...entry, by: keys[entry.by], work: works[entry.work], text: entry.text || "" };
    act.work.acts++;
    if (!byKey.has(act.by)) byKey.set(act.by, { person: act.by, acts: [] });
    byKey.get(act.by).acts.push(act);
  }
  // Acts arrive oldest first, so engagers are in the order they first showed up.
  const engagers = [...byKey.values()];
  for (const engager of engagers) {
    engager.actions = new Set(engager.acts.map((act) => act.action));
    engager.band = BAND_ORDER.find((action) => engager.actions.has(action));
  }
  const made = {
    list,
    listed,
    person: keys[raw.key],
    workCount: raw.works,
    works,
    engagers,
    counts: ACTIONS.map((_, action) => engagers.filter((e) => e.actions.has(action)).length),
    independent: raw.independent ?? 0,
    uncounted: raw.uncounted ?? 0,
    latest: raw.engagement.at(-1)?.at ?? 0,
  };
  (listed ? made.person.on : made.person.off).set(list.id, made);
  for (const engager of engagers) engager.person.gave.push({ member: made, acts: engager.acts });
  return made;
}

async function read(name) {
  try {
    const response = await fetch(`data/${name}.json`);
    return response.ok ? await response.json() : null;
  } catch {
    return null;
  }
}

// The files about the people around the lists weigh tens of megabytes together, so each one is
// read when a page needs it.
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
  const [log, sizes, ...lists] = await Promise.all(["journal", "around", ...LISTS.map((list) => list.id)].map(read));
  around = sizes;
  LISTS.forEach((list, i) => {
    const data = lists[i];
    list.data = data;
    list.members = [];
    list.unlisted = [];
    list.around = { engagers: { sort: "most", actions: new Set(), limit: PAGE }, halo: { limit: PAGE }, "engagers-halo": { limit: PAGE } };
    if (!data) return;
    const keys = data.keys.map(person);
    list.members = data.members.map((raw) => member(list, keys, raw, true));
    list.unlisted = (data.unlisted ?? []).map((raw) => member(list, keys, raw, false));
    list.floor = list.ofTheNetwork ? 0 : data.min_engagers;
    list.state = { min: list.floor, sort: "keys", actions: new Set(), limit: PAGE };
    for (const key of data.seeds ?? []) seedKeys.add(key);
    for (const key of data.exclusions?.keys ?? []) excluded.add(key);
    for (const key of data.exclusions?.engagement ?? []) unheardKeys.add(key);
    for (const key of data.exclusions?.reports ?? []) unreliableReporters.add(key);
  });
  if (log) {
    const keys = log.keys.map(person);
    const named = (positions) => (positions ?? []).map((i) => keys[i]);
    const visits = log.visits.map((visit) => ({ ...visit, members: named(visit.members), joined: named(visit.joined) }));
    journal = { ...log, visits };
    for (const [i, when] of Object.entries(log.read)) lastRead.set(keys[i].pubkey, when);
  }
  return lists.some(Boolean);
}

// What the page of a key shows when it is around a list.
function neighbour(pubkey) {
  const shard = need(`keys/${pubkey.slice(0, 2)}`, (data) => data, again);
  const raw = shard?.people.find((key) => key.pubkey === pubkey);
  if (raw) person(raw);
  const engaged = LISTS.filter((list) => raw?.engaged?.[list.id]).map((list) => {
    const { counts, people: met, deeds } = raw.engaged[list.id];
    const does = deeds.map((deed) => {
      const work = shard.works[deed.work];
      return { ...deed, text: deed.text ?? "", work: { ...work, by: known(work.by) } };
    });
    return { list, met, deeds: does, ...tallied(counts) };
  });
  return {
    state: shard ? "ready" : shard === null ? "missing" : "loading",
    engaged,
    halos: HALOS.filter((halo) => raw?.halos?.[halo.id]).map((halo) => ({ ...halo, followers: raw.halos[halo.id] })),
    answers: (raw?.answers ?? []).map((answer) => ({ ...answer, text: answer.text ?? "", person: known(answer.by) })),
    network: raw?.network ?? [],
    engagers: raw?.engagers ?? [],
  };
}

function tallied(byAction) {
  const counts = ACTIONS.map((_, action) => byAction[action] ?? 0);
  return { counts, total: counts.reduce((a, b) => a + b, 0) };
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

function actionChips(state, names, having, draw) {
  return ACTIONS.map((action, i) => {
    if (!(action.many in names)) return null;
    const chip = h(
      "button",
      { type: "button", class: `chip a${i}`, "aria-pressed": String(state.actions.has(i)) },
      h("span", { class: "swatch" }),
      `${action.did} `,
      h("span", { class: "n" }, fmt(having(i))),
    );
    chip.addEventListener("click", () => {
      if (!state.actions.delete(i)) state.actions.add(i);
      chip.setAttribute("aria-pressed", String(state.actions.has(i)));
      state.limit = PAGE;
      draw();
    });
    return chip;
  });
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

function rings(list, ring) {
  const sizes = around?.lists[list.id];
  const tabs = [
    ["", list.title, list.members.length],
    ["halo", "Halo", sizes?.halo],
    ...(list.ofTheNetwork
      ? []
      : [
          ["engagers", "Who engages", sizes?.engagers],
          ["engagers-halo", "Their halo", sizes?.engagers_halo],
        ]),
  ];
  return h(
    "nav",
    { class: "rings", "aria-label": "Around this list" },
    tabs.map(([id, name, n]) =>
      h(
        "a",
        { href: `#/${list.id}${id && `/${id}`}`, "aria-current": ring === id ? "page" : null },
        name,
        n != null && [" ", h("span", { class: "n" }, fmt(n))],
      ),
    ),
  );
}

const SORTS = {
  keys: { name: "Most keys engaged", by: (a, b) => b.engagers.length - a.engagers.length },
  works: { name: (list) => `Most ${list.works}`, by: (a, b) => b.workCount - a.workCount },
  recent: { name: "Latest engagement", by: (a, b) => b.latest - a.latest },
  name: {
    name: "Name",
    by: (a, b) => !a.person.name - !b.person.name || label(a.person).localeCompare(label(b.person)),
  },
};

// A band per person, like the slice of a key has one per engager.
function cut(list) {
  const top = list.members.filter((made) => made.engagers.length).sort(SORTS.keys.by).slice(0, BANDS_CUT);
  if (!top.length) return pebble("0");
  const mostly = ({ counts }) => BAND_ORDER.reduce((best, action) => (counts[action] > counts[best] ? action : best));
  return slice(
    top[0].person.pubkey,
    top.map((made) => ({ weight: Math.sqrt(made.engagers.length), cls: `a${mostly(made)}` })),
  );
}

function totals() {
  if (!journal) return null;
  const works = LISTS.filter((list) => !list.ofTheNetwork)
    .flatMap((list) => list.members)
    .flatMap((made) => made.works.filter((work) => work.acts));
  const acts = works.reduce((sum, work) => sum + work.acts, 0);
  return h(
    "p",
    { class: "totals" },
    h("strong", {}, count(journal.network, "key", "keys")),
    " in the network that Agate trusts, each counted once however many lists it is on. ",
    journal.around != null && [h("strong", {}, `${fmt(journal.around)} more`), " around it, who engage with its works or are in a halo. "],
    h("strong", {}, count(acts, "signed engagement", "signed engagements")),
    ` with ${count(works.length, "work", "works")} to prove the lists.`,
  );
}

function homeView() {
  document.title = "Agate";
  const tile = (list, ...more) =>
    h(
      "li",
      {},
      h(
        "a",
        { class: "cut", href: `#/${list.id}` },
        cut(list),
        h("div", {}, h("h2", {}, list.title), h("p", { class: "people" }, list.data ? count(list.members.length, "person", "people") : "No data"), more),
      ),
    );
  return [
    h(
      "header",
      { class: "intro" },
      h("h1", {}, "Lists of Nostr keys you can trust, with the proof"),
      h(
        "p",
        { class: "lede" },
        `Agate looks at what spammers do not bother with, like writing a spec or publishing an app. A key gets on a list once ${vouched(LISTS.find((list) => list.data))} that Agate already trusts engaged with its work, and each engagement is a signed event you can read.`,
      ),
      h("p", { class: "lede" }, "Relays and apps can download a list to let in the strangers worth hearing from."),
      totals(),
    ),
    h("ul", { class: "cuts" }, LISTS.filter((list) => !list.ofTheNetwork).map((list) => tile(list))),
    h(
      "ul",
      { class: "cuts apart" },
      LISTS.filter((list) => list.ofTheNetwork).map((list) => tile(list, h("p", { class: "why" }, "People Agate already trusts who reported someone. A report alone earns no trust."))),
    ),
    h("p", { class: "caption" }, `Each band is a person, up to ${BANDS_CUT} per list, starting outside with those that the most keys engaged with. Its color is what most of these keys did:`),
    h("ul", { class: "legend" }, ACTIONS.map(({ did }, action) => h("li", { class: `a${action}` }, h("span", { class: "swatch" }), did))),
  ];
}

function listView(list) {
  document.title = `${list.title}, Agate`;
  const { data, members, state } = list;
  const intro = h("header", { class: "intro" }, h("h1", {}, list.title), rings(list, ""));
  if (!data) {
    return [intro, h("p", { class: "notice" }, "The data for this list is missing. Run ", h("code", {}, "agate site"), " to build it.")];
  }
  const asked = data.min_engagers > 1 ? `at least ${fmt(data.min_engagers)} independent keys` : "at least one key";
  intro.append(
    h(
      "p",
      { class: "lede" },
      list.ofTheNetwork
        ? `${count(members.length, "key", "keys")} of the network, a seed or a key on another list, reported someone. The reports that others confirmed are shown, but no one needs a confirmation to be here.`
        : `${count(members.length, "person has", "people have")} ${asked} of the network, from outside their own group, engaging with their work.`,
      list.unlisted.length > 0 && ` ${count(list.unlisted.length, "more has", "more have")} too few of them: look a key up to see what it lacks.`,
    ),
  );
  if (!members.length) return [intro, h("p", { class: "notice" }, "No one is on this list yet.")];

  const most = Math.max(...members.map((made) => made.engagers.length));
  const shown = () =>
    members
      .filter((made) => made.engagers.length >= state.min && [...state.actions].every((action) => made.counts[action]))
      .sort(SORTS[state.sort].by);
  const { rows, status, more, draw } = paged(state, members, shown, (made, i) =>
    h(
      "a",
      { class: "row", href: `#/key/${made.person.npub}` },
      h("span", { class: "rank" }, fmt(i + 1)),
      avatar(made.person),
      identity(made.person),
      h("span", { class: "made" }, count(made.workCount, list.work, list.works)),
      strip(made.counts, made.engagers.length, most, breakdown(made.counts)),
      h("span", { class: "keys" }, fmt(made.engagers.length), h("span", { class: "hidden" }, " keys engaged")),
    ),
  );
  const chips = actionChips(state, data.events, (i) => members.filter((made) => made.counts[i]).length, draw);
  const floors = [1, 2, 3, 5, 10, 20].filter((n) => n > list.floor && n <= most);
  const atLeast = (n) => (n ? `${count(n, "key", "keys")} or more` : "any number of keys");
  const sorts = Object.entries(SORTS).map(([id, sort]) => [id, typeof sort.name === "string" ? sort.name : sort.name(list)]);

  draw();
  return [
    intro,
    h(
      "div",
      { class: "tools" },
      h("div", { class: "chips", role: "group", "aria-label": "Only keep people someone has" }, h("span", { class: "hint" }, "Someone else"), chips),
      h(
        "div",
        { class: "picks" },
        h("label", {}, "Engaged by ", picker(state, "min", [list.floor, ...floors].map((n) => [n, atLeast(n)]), draw)),
        h("label", {}, "Sort by ", picker(state, "sort", sorts, draw)),
      ),
    ),
    status,
    h(
      "div",
      { class: "cols", "aria-hidden": "true" },
      h("span", { class: "col-who" }, list.who),
      h("span", { class: "col-made" }, list.works[0].toUpperCase() + list.works.slice(1)),
      h("span", { class: "col-keys" }, "Keys that engaged"),
    ),
    rows,
    more,
    h(
      "p",
      { class: "source" },
      `Counted from ${count(data.works, list.work, list.works)}, ${sentence(Object.entries(data.events).map(([name, n]) => `${fmt(n)} ${name}`))} that point at them. `,
      h("a", { href: `data/${list.id}.json`, download: true }, "Download this list as JSON"),
    ),
  ];
}

const vouched = (list) => (list.data?.min_engagers > 1 ? `${fmt(list.data.min_engagers)} independent keys` : "one key");

const missing = (what) => [`${what} could not be read. Reload the page, or run `, h("code", {}, "agate site"), " to write them again."];

const ENGAGER_SORTS = {
  most: { name: "Most engagement", by: (a, b) => b.total - a.total },
  people: { name: "Most people engaged with", by: (a, b) => b.people - a.people },
  recent: { name: "Latest engagement", by: (a, b) => b.at - a.at },
  name: { name: "Name", by: SORTS.name.by },
};

function engagersView(list) {
  const title = `People who engage with ${list.works}`;
  document.title = `${title}, Agate`;
  const { data } = list;
  const state = list.around.engagers;
  const intro = h("header", { class: "intro" }, h("h1", {}, title), rings(list, "engagers"));
  const shape = (rows) => rows.map((row) => ({ person: person(row), people: row.people, at: row.at, ...tallied(row.counts) }));
  const engagers = need(`engagers/${list.id}`, shape, again);
  if (!engagers || !data) return [intro, h("p", { class: "notice" }, engagers === undefined ? "Loading the people who engage..." : missing("The people who engage"))];
  const inside = engagers.filter((made) => ofTheNetwork(made.person)).length;
  intro.append(
    h(
      "p",
      { class: "lede" },
      `${count(engagers.length, "person", "people")} engaged with the ${list.works} of someone on the list. ${fmt(inside)} belong to the network, and ${vouched(list)} of the network follow or answered each of the ${fmt(engagers.length - inside)} others. They bring no one onto a list.`,
    ),
  );
  if (!engagers.length) return [intro, h("p", { class: "notice" }, "No one is on this list yet.")];

  const most = Math.max(...engagers.map((made) => made.total));
  const shown = () =>
    engagers.filter((made) => [...state.actions].every((action) => made.counts[action])).sort(ENGAGER_SORTS[state.sort].by);
  const { rows, status, more, draw } = paged(state, engagers, shown, (made, i) =>
    h(
      "a",
      { class: "row", href: `#/key/${made.person.npub}` },
      h("span", { class: "rank" }, fmt(i + 1)),
      avatar(made.person),
      identity(made.person),
      h("span", { class: "made" }, count(made.people, "person", "people")),
      strip(made.counts, made.total, most, sentence(tally(made.counts))),
      h("span", { class: "keys" }, fmt(made.total), h("span", { class: "hidden" }, " engagements")),
    ),
  );
  draw();
  return [
    intro,
    h(
      "div",
      { class: "tools" },
      h(
        "div",
        { class: "chips", role: "group", "aria-label": "Only keep people who" },
        h("span", { class: "hint" }, "They"),
        actionChips(state, data.events, (i) => engagers.filter((made) => made.counts[i]).length, draw),
      ),
      h("div", { class: "picks" }, h("label", {}, "Sort by ", picker(state, "sort", Object.entries(ENGAGER_SORTS).map(([id, sort]) => [id, sort.name]), draw))),
    ),
    status,
    h(
      "div",
      { class: "cols", "aria-hidden": "true" },
      h("span", { class: "col-who" }, "Person"),
      h("span", { class: "col-made" }, "Engaged with"),
      h("span", { class: "col-keys" }, "What they did"),
    ),
    rows,
    more,
    h("p", { class: "source" }, h("a", { href: `data/engagers/${list.id}.json`, download: true }, "Download these people as JSON")),
  ];
}

function haloView(list, ring) {
  const { id, whose } = HALOS.find((halo) => halo.list === list && halo.ring === ring);
  const title = `Halo of the ${whose}`;
  document.title = `${title}, Agate`;
  const state = list.around[ring];
  const sizes = around?.lists[list.id];
  const intro = h("header", { class: "intro" }, h("h1", {}, title), rings(list, ring));
  if (!sizes || !list.data) return [intro, h("p", { class: "notice" }, missing("The people in this halo"))];

  const inner = ring === "halo";
  const total = inner ? sizes.halo : sizes.engagers_halo;
  const least = list.data.min_engagers;
  intro.append(
    h(
      "p",
      { class: "lede" },
      `${count(total, "key", "keys")}, each followed by at least ${least > 1 ? fmt(least) : "one"} of the ${fmt(inner ? list.members.length : sizes.engagers)} ${whose}. `,
      inner
        ? "The halo is there for the people who only post notes, and it brings no one onto a list."
        : `It is easier to get into than the halo of the ${list.title.toLowerCase()}, since most of these people are on no list themselves. It brings no one onto a list either.`,
    ),
  );
  if (!total) return [intro, h("p", { class: "notice" }, "No one is in this halo yet.")];

  const shape = (rows) => rows.map((row) => ({ ...row, person: person(row) }));
  const row = ({ person: who, followers, engages }, i, most) =>
    h(
      "a",
      { class: "row", href: `#/key/${who.npub}` },
      h("span", { class: "rank" }, fmt(i + 1)),
      avatar(who),
      identity(who),
      h("span", { class: "made" }, who.on.size ? "On a list" : engages ? "Engages too" : ""),
      strip([followers], followers, most, count(followers, "follower", "followers"), "n"),
      h("span", { class: "keys" }, fmt(followers), h("span", { class: "hidden" }, " followers")),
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
      part = need(`halo/${id}/${page}`, shape, draw);
      for (const followed of part ?? []) if (!found.has(followed.person)) found.set(followed.person, followed);
      page++;
    } while (part && found.size < state.limit && page * around.halo_page < total);

    const drawn = [...found.values()].slice(rows.children.length, state.limit);
    const most = found.values().next().value?.followers;
    rows.append(...drawn.map((followed, i) => h("li", {}, row(followed, rows.children.length + i, most))));
    status.replaceChildren(...[part === null ? missing("The rest of this halo") : part === undefined ? "Loading..." : ""].flat());
    const left = total - rows.children.length;
    more.hidden = !part || left <= 0;
    more.textContent = `Show ${fmt(Math.min(PAGE, left))} more`;
  };
  more.addEventListener("click", () => {
    state.limit += PAGE;
    draw();
  });
  draw();
  return [
    intro,
    h(
      "div",
      { class: "cols", "aria-hidden": "true" },
      h("span", { class: "col-who" }, "Person"),
      h("span", { class: "col-keys" }, inner ? `${list.title} who follow them` : "People who engage and follow them"),
    ),
    rows,
    status,
    more,
    h("p", { class: "source" }, h("a", { href: `data/halo/${id}.json`, download: true }, "Download the keys of this halo as JSON")),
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

function actLine(act, list) {
  const said = act.action === 2 ? (act.text === "+" ? "" : act.text) : act.text;
  return h(
    "li",
    { class: `act a${act.action}` },
    h("span", { class: "swatch" }),
    h(
      "span",
      { class: "what" },
      h("span", { class: "did" }, ACTIONS[act.action].did),
      said && (act.action === 2 ? ` ${said}` : [" ", h("q", {}, said)]),
      act.action === 4 ? " " : " on ",
      h("a", { href: act.work.url, rel: "noopener" }, act.work.title || `an untitled ${list.work}`),
      act.work.by && [" by ", h("a", { href: `#/key/${act.work.by.npub}` }, label(act.work.by))],
    ),
    proofLink(act.proof, act.at),
  );
}

function actList(acts, list) {
  const line = (act) => actLine(act, list);
  const shown = h("ul", { class: "acts" }, acts.slice(0, ACTS_SHOWN).map(line));
  if (acts.length <= ACTS_SHOWN) return shown;
  const rest = h("button", { class: "more small", type: "button" }, `Show ${fmt(acts.length - ACTS_SHOWN)} more`);
  rest.addEventListener("click", () => {
    shown.append(...acts.slice(ACTS_SHOWN).map(line));
    rest.remove();
  });
  return [shown, rest];
}

function membership(made) {
  const { list, engagers } = made;
  const anchor = (i) => `by-${list.id}-${i}`;
  const jump = (i) => () => {
    const row = document.getElementById(anchor(i));
    const calm = matchMedia("(prefers-reduced-motion: reduce)").matches;
    row.scrollIntoView({ block: "center", behavior: calm ? "auto" : "smooth" });
    row.classList.add("lit");
    setTimeout(() => row.classList.remove("lit"), 1800);
  };
  const engaged = made.works.filter((work) => work.acts).length;
  const quiet = made.workCount - made.works.length;
  const chained = !made.listed && engagers.length > made.independent;

  return h(
    "section",
    { class: "membership" },
    h("h2", {}, made.listed ? list.one : `Not on the ${list.title.toLowerCase()} list`),
    h(
      "div",
      { class: "evidence" },
      slice(
        made.person.pubkey,
        engagers.map((engager, i) => ({
          weight: Math.sqrt(engager.acts.length),
          cls: `a${engager.band}`,
          title: `${label(engager.person)}: ${sentence([...engager.actions].sort().map((a) => ACTIONS[a].did))}`,
          onclick: jump(i),
        })),
        { label: `${count(engagers.length, "key", "keys")} engaged: ${breakdown(made.counts)}` },
      ),
      h(
        "div",
        { class: "reading" },
        h(
          "p",
          { class: "sum" },
          `${count(engagers.length, "other key", "other keys")} ${list.engaged ?? "engaged with"} ${made.listed ? `${fmt(engaged)} of ${count(made.workCount, list.work, list.works)}` : count(engaged, list.work, list.works)}.`,
          !made.listed && ` That makes ${count(made.independent, "independent key", "independent keys")}, and this list asks for ${fmt(list.data.min_engagers)}.`,
        ),
        chained && h("p", { class: "caption" }, "Two keys are independent when the seeds reach each of them by its own chain of engagement, and the two chains share no key."),
        made.uncounted > 0 && h("p", { class: "caption" }, `Not counted: ${count(made.uncounted, "key", "keys")} outside the network, part of it only through them, or set aside by hand.`),
        h(
          "ul",
          { class: "legend" },
          made.counts.map((n, action) => n > 0 && h("li", { class: `a${action}` }, h("span", { class: "swatch" }), `${fmt(n)} ${ACTIONS[action].did}`)),
        ),
        engagers.length > 0 && h("p", { class: "caption" }, "One band per key, the first to engage on the outside. Select a band to find its key below."),
      ),
    ),
    engagers.length > 0 && h("h3", {}, "Who engaged"),
    h(
      "ol",
      { class: "engagers" },
      engagers.map((engager, i) =>
        h(
          "li",
          { id: anchor(i), class: "engager" },
          h("a", { class: "by", href: `#/key/${engager.person.npub}` }, avatar(engager.person), identity(engager.person)),
          actList(engager.acts, list),
        ),
      ),
    ),
    h("h3", {}, list.works[0].toUpperCase() + list.works.slice(1)),
    h(
      "ul",
      { class: "works" },
      made.works.map((work) =>
        h(
          "li",
          {},
          h("a", { href: work.url, rel: "noopener" }, work.title || "Untitled"),
          h("span", { class: "tally" }, work.acts ? count(work.acts, "engagement", "engagements") : "none yet"),
        ),
      ),
      quiet > 0 && h("li", { class: "rest" }, `and ${fmt(quiet)} more that no one ${list.engaged ?? "engaged with"}`),
    ),
  );
}

function given(who) {
  if (!who.gave.length) return null;
  const rows = [...who.gave].sort((a, b) => b.acts.length - a.acts.length);
  return h(
    "section",
    { class: "given" },
    h("h2", {}, "Engaged with"),
    h(
      "ul",
      { class: "rows plain" },
      rows.map(({ member: made, acts }) => {
        const tally = ACTIONS.map((action, i) => {
          const n = acts.filter((act) => act.action === i).length;
          return n && count(n, action.one, action.many);
        }).filter(Boolean);
        return h(
          "li",
          {},
          h(
            "a",
            { class: "row result", href: `#/key/${made.person.npub}` },
            avatar(made.person),
            identity(made.person),
            h("span", { class: "note" }, `${made.listed ? made.list.one : `Not on the ${made.list.title.toLowerCase()} list`}, ${tally.join(", ")}`),
          ),
        );
      }),
    ),
  );
}

function engagement(engaged) {
  if (!engaged.length) return null;
  return h(
    "section",
    { class: "given" },
    h("h2", {}, "What they did"),
    engaged.flatMap(({ list, counts, met, total, deeds }) => [
      h("p", { class: "sum spaced" }, `${sentence(tally(counts))} on the ${list.works} of ${count(met, "person", "people")}.`),
      h("ul", { class: "acts flush" }, deeds.map((deed) => actLine(deed, list))),
      total > deeds.length && h("p", { class: "caption" }, `The latest ${fmt(deeds.length)} of ${fmt(total)}.`),
    ]),
  );
}

function halos(near) {
  if (!near.halos.length) return null;
  return h(
    "section",
    { class: "given" },
    h("h2", {}, "Halos they are in"),
    h(
      "ul",
      { class: "works" },
      near.halos.map(({ list, ring, whose, followers }) =>
        h("li", {}, h("a", { href: `#/${list.id}/${ring}` }, `Halo of the ${whose}`), h("span", { class: "tally" }, `${fmt(followers)} of them ${followers === 1 ? "follows" : "follow"} this key`)),
      ),
    ),
  );
}

// `starts` holds the first characters of each key, as the file of follow lists is read apart.
function followersOf(starts) {
  const follower = ({ person: by, proof, at }) =>
    h("li", { class: "follower" }, h("a", { class: "by", href: `#/key/${by.npub}` }, avatar(by), identity(by)), proofLink(proof, at));
  const shape = (rows) => new Map(rows.map((row) => [row.pubkey.slice(0, KEY_START), { person: person(row), proof: row.proof, at: row.at }]));
  const box = h("div");
  const draw = () => {
    const lists = need("followers", shape, draw);
    if (!lists) {
      box.replaceChildren(h("p", { class: "caption" }, ...(lists === null ? missing("The follow lists") : ["Loading who they are..."])));
      return;
    }
    const followers = starts.map((start) => lists.get(start)).filter(Boolean).sort(SORTS.name.by);
    const shown = h("ul", { class: "engagers" }, followers.slice(0, VOUCHERS_SHOWN).map(follower));
    box.replaceChildren(shown);
    if (followers.length <= VOUCHERS_SHOWN) return;
    const rest = h("button", { class: "more", type: "button" }, `Show ${fmt(followers.length - VOUCHERS_SHOWN)} more`);
    rest.addEventListener("click", () => {
      shown.append(...followers.slice(VOUCHERS_SHOWN).map(follower));
      rest.remove();
    });
    box.append(rest);
  };
  draw();
  return box;
}

function vouchers({ answers, network, engagers }) {
  const answer = ({ person: by, action, text, to, proof, at }) =>
    h(
      "li",
      { class: "engager" },
      h("a", { class: "by", href: `#/key/${by.npub}` }, avatar(by), identity(by)),
      h(
        "ul",
        { class: "acts" },
        h(
          "li",
          { class: `act a${action}` },
          h("span", { class: "swatch" }),
          h(
            "span",
            { class: "what" },
            h("span", { class: "did" }, action === 2 ? "reacted" : "answered"),
            text && text !== "+" && (action === 2 ? ` ${text}` : [" ", h("q", {}, text)]),
            " to ",
            h("a", { href: `${VIEWER}/${encode("note", to)}`, rel: "noopener" }, "what they wrote"),
          ),
          proofLink(proof, at),
        ),
      ),
    );
  const dated = h("p", { class: "caption" }, "The date is that of the whole follow list, the last time it changed.");
  return [
    (answers.length > 0 || network.length > 0) &&
      h(
        "section",
        { class: "given" },
        h("h2", {}, "Who in the network knows them"),
        answers.length > 0 && [h("h3", {}, `${count(answers.length, "key", "keys")} answered them`), h("ul", { class: "engagers" }, answers.map(answer))],
        network.length > 0 && [h("h3", {}, `${count(network.length, "key follows", "keys follow")} them`), dated, followersOf(network)],
      ),
    engagers.length > 0 &&
      h(
        "section",
        { class: "given" },
        h("h2", {}, "Who else follows them"),
        h("p", { class: "caption" }, `${count(engagers.length, "person", "people")} who engage with the works of a list without being on one.`),
        followersOf(engagers),
      ),
  ];
}

function engagedWith(who) {
  const listed = who.gave.filter(({ member: made }) => made.listed).length;
  if (listed) return `engaged with ${count(listed, "person", "people")} who are`;
  return `engaged with ${count(who.gave.length, "person", "people")} who are not on one either`;
}

function verdict(who, near) {
  const on = [...who.on.values()];
  const byHand = [
    seedKeys.has(who.pubkey) && " It is one of the seeds, which the network starts from.",
    unheardKeys.has(who.pubkey) && " Its engagement was set aside by hand: it counts for no one.",
    unreliableReporters.has(who.pubkey) && " It was taken off the reporters by hand.",
  ]
    .filter(Boolean)
    .join("");
  const [inner, outer] = [near.halos.filter((halo) => halo.ring === "halo"), near.halos.filter((halo) => halo.ring !== "halo")];
  const beside = [
    near.engaged.length && ` One of the people who engage with ${sentence(near.engaged.map(({ list }) => list.works))}.`,
    inner.length && ` In the halo of ${inner.length > HALOS_NAMED ? `${inner.length} lists` : `the ${sentence(inner.map((halo) => halo.whose))}`}.`,
    outer.length && ` In the halo of the people who engage with ${outer.length > HALOS_NAMED ? `${outer.length} kinds of works` : sentence(outer.map(({ list }) => list.works))}.`,
    near.state === "loading" && " Looking at the people around the lists...",
    near.state === "missing" && " The people around the lists could not be read, so it may be one of them.",
  ]
    .filter(Boolean)
    .join("");
  if (on.length === 1) return `On the ${on[0].list.title.toLowerCase()} list.${beside}${byHand}`;
  if (on.length) return `On ${on.length} lists: ${sentence(on.map((made) => made.list.title.toLowerCase()))}.${beside}${byHand}`;
  if (excluded.has(who.pubkey)) return "Taken out by hand. This key is on no list, and its engagement counts for no one.";
  const had = [...who.off.values()].map(({ list }) => `its ${list.works}`);
  const lacking = `Too few independent keys of the network engaged with ${sentence(had)} so far: the count is below.`;
  if (near.engaged.length || near.halos.length) return `${beside.trim()}${who.off.size ? ` ${lacking}` : ""}${byHand}`;
  if (who.off.size) return `Not on a list. ${lacking} Unknown is not a no.${beside}`;
  if (who.gave.length) return `Not on a list. This key is here because it ${engagedWith(who)}. Unknown is not a no.${beside}`;
  if (near.state === "loading") return beside.trim();
  if (near.state === "missing") return `Not on a list.${beside}`;
  return "Unknown. This key is on no list. Unknown is not a no: it only means that too few keys of the network engaged with its work, answered it or follow it.";
}

function freshness(who) {
  const when = lastRead.get(who.pubkey);
  if (!when) return null;
  const steps = [
    ["what it did", when.activity],
    ["who it follows", when.follows],
    ["its relays", when.relays],
  ].filter(([, at]) => at);
  if (!steps.length) return null;
  return h("p", { class: "caption" }, "Last read: ", steps.flatMap(([what, at], i) => [i ? ", " : "", `${what} on `, day(at, times)]), ".");
}

function names(keys) {
  const links = keys.slice(0, NAMES_SHOWN).map((who) => h("a", { href: `#/key/${who.npub}` }, label(who)));
  const rest = keys.length - links.length;
  if (rest) links.push(count(rest, "other", "others"));
  return links.flatMap((link, i) => (i ? [i === links.length - 1 ? " and " : ", ", link] : [link]));
}

function visitLines({ at, members, joined, candidates = 0, published = 0 }) {
  return [
    members.length > 0 && ["Read what ", names(members), " did"],
    joined.length > 0 && [names(joined), " joined the network"],
    candidates > 0 && [`Checked ${count(candidates, "candidate", "candidates")}, ${fmt(published)} published a work`],
  ]
    .filter(Boolean)
    .map((line) => h("li", { class: "visit" }, h("span", { class: "stamp" }, day(at, times)), h("span", {}, line.flat())));
}

// The size of the network holds until the next change, so the line goes by steps.
function growthChart(points) {
  const [start, end] = [points[0][0], points.at(-1)[0]];
  const marks = levels(Math.max(...points.map(([, n]) => n)));
  const x = (at) => ((at - start) / (end - start || 1)) * 100;
  const y = (n) => 100 - (n / marks.at(-1)) * 100;
  const put = (el, left, top) => {
    if (left != null) el.style.left = `${left}%`;
    if (top != null) el.style.top = `${top}%`;
    return el;
  };

  const line = points.map(([at, n], i) => (i ? `H${x(at).toFixed(2)}V${y(n).toFixed(2)}` : `M0 ${y(n).toFixed(2)}`)).join("");
  const last = points.at(-1)[1];
  const total = put(h("span", { class: "total" }, fmt(last)), null, y(last));
  const cursor = h("span", { class: "cursor", hidden: true });
  const dot = put(h("span", { class: "dot" }), 100, y(last));
  const tip = h("p", { class: "tip", role: "status", hidden: true });
  const plot = h(
    "div",
    { class: "plot", tabindex: "0", role: "group", "aria-label": `${count(last, "key", "keys")} in the network, from ${fmt(points[0][1])} on ${dates.format(start * 1000)}. Use the arrow keys to read the other days.` },
    marks.map((n) => put(h("span", { class: "level" }, h("span", {}, fmt(n))), null, y(n))),
    svg("svg", { viewBox: "0 0 100 100", preserveAspectRatio: "none", "aria-hidden": "true" }, svg("path", { class: "area", d: `${line}V100H0Z` }), svg("path", { class: "line", d: line })),
    moments(start, end).map(({ at, unit }, i) => put(h("span", { class: `moment ${i % 2 ? "spare" : ""}` }, TICKS[unit].format(at * 1000)), x(at))),
    cursor,
    dot,
    total,
    tip,
  );

  let shown = points.length - 1;
  const show = (i) => {
    shown = Math.max(0, Math.min(points.length - 1, i));
    const [at, n] = points[shown];
    put(cursor, x(at));
    put(dot, x(at), y(n));
    put(tip, x(at));
    tip.classList.toggle("before", x(at) > 50);
    tip.replaceChildren(h("strong", {}, count(n, "key", "keys")), " ", day(at, moment));
    cursor.hidden = tip.hidden = false;
    total.hidden = true;
  };
  const rest = () => {
    shown = points.length - 1;
    put(dot, 100, y(last));
    cursor.hidden = tip.hidden = true;
    total.hidden = false;
  };
  plot.addEventListener("pointermove", (event) => {
    const { left, width } = plot.getBoundingClientRect();
    const at = start + ((event.clientX - left) / width) * (end - start);
    const next = points.findIndex((point) => point[0] >= at);
    if (next < 1) show(next < 0 ? points.length - 1 : 0);
    else show(at - points[next - 1][0] < points[next][0] - at ? next - 1 : next);
  });
  plot.addEventListener("pointerleave", rest);
  plot.addEventListener("blur", rest);
  plot.addEventListener("keydown", (event) => {
    const to = { ArrowLeft: shown - 1, ArrowRight: shown + 1, Home: 0, End: points.length - 1 }[event.key];
    if (to == null) return;
    event.preventDefault();
    show(to);
  });

  const daily = new Map(points.map(([at, n]) => [dates.format(at * 1000), n]));
  return h(
    "figure",
    { class: "growth" },
    h("figcaption", {}, "Keys in the network"),
    plot,
    h(
      "details",
      {},
      h("summary", {}, "Show the days it changed"),
      h(
        "table",
        {},
        h("thead", {}, h("tr", {}, h("th", { scope: "col" }, "Day"), h("th", { scope: "col" }, "Keys at the end of it"))),
        h("tbody", {}, [...daily].reverse().map(([date, n]) => h("tr", {}, h("td", {}, date), h("td", {}, fmt(n))))),
      ),
    ),
  );
}

function journalView() {
  document.title = "Journal, Agate";
  const intro = h("header", { class: "intro" }, h("h1", {}, "Journal"));
  if (!journal) return [intro, h("p", { class: "notice" }, "The journal is missing. Run ", h("code", {}, "agate site"), " to build it.")];
  const fresh = Object.values(journal.read).filter((when) => when.activity > journal.generated_at - DAY).length;
  intro.append(
    h("p", { class: "lede" }, `Agate reads about a few keys at a time. The ${count(journal.network, "key", "keys")} of the network, seeds and listed keys, get a visit every day, and their relays and follows are read every week. ${fresh < journal.network ? fmt(fresh) : "All"} of them got one in the last 24 hours.`),
    h("p", { class: "lede" }, `The candidates are the ${count(journal.candidates, "key", "keys")} that they engaged with or follow. ${journal.unread ? `${fmt(journal.unread)} of them wait for a first visit.` : "All of them got a visit."}`),
  );
  if (journal.growth?.length) intro.append(growthChart([...journal.growth, [journal.generated_at, journal.network]]));
  if (!journal.visits.length) return [intro, h("p", { class: "notice" }, "Nothing was read yet.")];
  return [intro, h("ol", { class: "visits" }, journal.visits.flatMap(visitLines))];
}

function keyView(npub) {
  const decoded = decode(npub);
  if (decoded?.hrp !== "npub" || decoded.hex.length !== 64) return lost();
  const near = neighbour(decoded.hex);
  const who = known(decoded.hex);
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
        h("p", { class: `verdict ${who.on.size || near.engaged.length || near.halos.length ? "listed" : ""}` }, verdict(who, near)),
        freshness(who),
      ),
    ),
    [...who.on.values(), ...who.off.values()].map(membership),
    engagement(near.engaged),
    halos(near),
    vouchers(near),
    given(who),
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
  const shape = (rows) =>
    new Map(rows.map(([pubkey, name, nip05, engaged, halos, followers]) => [person({ pubkey, name, nip05 }), { engaged, halos, followers }]));
  const names = need("names", shape, again);
  const reach = (who) => Math.max(0, ...[...who.on.values()].map((made) => made.engagers.length));
  const followed = (who) => names?.get(who)?.followers ?? 0;
  const byKey = needle.startsWith("npub1");
  const hits = [...people.values()]
    .filter(
      (who) =>
        who.name?.toLowerCase().includes(needle) ||
        who.nip05?.toLowerCase().includes(needle) ||
        (byKey && who.npub.startsWith(needle)) ||
        who.pubkey.startsWith(needle),
    )
    .sort((a, b) => reach(b) - reach(a) || b.gave.length - a.gave.length || followed(b) - followed(a));

  const intro = h("header", { class: "intro" }, h("h1", { class: "quiet" }, `Matches for "${query}"`));
  const state = names === undefined ? "Looking through the people around the lists..." : names === null && "Only the lists were searched: the people around them could not be read.";
  const status = state && h("p", { class: "status" }, state);
  if (!hits.length) {
    return [intro, status, names !== undefined && h("p", { class: "notice" }, "No name or key on the lists matches. To check a key, paste its whole npub or its 64 hex characters.")];
  }
  return [
    intro,
    status,
    hits.length > RESULTS_SHOWN && h("p", { class: "status" }, `Showing the first ${RESULTS_SHOWN} of ${fmt(hits.length)}. Type more to narrow it down.`),
    h(
      "ul",
      { class: "rows plain" },
      hits.slice(0, RESULTS_SHOWN).map((who) => {
        const on = [...who.on.values()].map((made) => `${made.list.one}, ${count(made.engagers.length, "key", "keys")} engaged`);
        const off = [...who.off.values()].map((made) => `Not on the ${made.list.title.toLowerCase()} list, ${fmt(made.independent)} of ${fmt(made.list.data.min_engagers)} independent keys`);
        const near = names?.get(who);
        const engages = LISTS.filter((list) => near?.engaged.includes(list.id)).map((list) => list.works);
        const halos = HALOS.filter((halo) => near?.halos.includes(halo.id));
        const beside = [
          engages.length && `Engages with ${sentence(engages)}`,
          halos.length && `In ${count(halos.length, "halo", "halos")}, followed by ${count(near.followers, "key", "keys")}`,
        ].filter(Boolean);
        const notes = [...on, ...off, ...beside];
        const note = notes.length ? notes.join("; ") : who.gave.length ? `Not on a list, ${engagedWith(who)}` : "Not on a list";
        return h("li", {}, h("a", { class: "row result", href: `#/key/${who.npub}` }, avatar(who), identity(who), h("span", { class: "note" }, note)));
      }),
    ),
  ];
}

function lost() {
  document.title = "Agate";
  return [h("p", { class: "notice" }, "Nothing lives at this address. ", h("a", { href: "#/" }, "Go to the lists"))];
}

function route() {
  const [, kind = "", ...rest] = location.hash.split("/");
  const arg = decodeURIComponent(rest.join("/"));
  if (kind === "key") return { kind, arg, id: `key/${arg}` };
  if (kind === "journal") return { kind, id: kind };
  if (kind === "search" && arg.trim()) return { kind, arg: arg.trim(), id: "search" };
  if (kind === "") return { kind: "home", id: "" };
  const list = LISTS.find((l) => l.id === kind);
  const ring = list && (arg === "" || arg === "halo" || (!list.ofTheNetwork && arg in LIST_VIEWS));
  return list && ring ? { kind: "list", list, ring: arg, id: arg ? `${list.id}/${arg}` : list.id } : { kind: "lost", id: "lost" };
}

const scrolls = new Map();
let current = null;
let lastPlace = "";

const LIST_VIEWS = { "": listView, engagers: engagersView, halo: haloView, "engagers-halo": haloView };

function render({ typing = false, still = false } = {}) {
  const from = current;
  const to = route();
  current = null;
  awaited.clear();
  if (!still) files.forEach((data, name) => data === null && files.delete(name));

  if (to.kind === "home" || to.kind === "list") lastPlace = to.id;
  if (to.kind !== "search") input.value = "";
  else if (document.activeElement !== input) input.value = to.arg;

  nav.replaceChildren(
    ...LISTS.map((list) =>
      h(
        "a",
        { href: `#/${list.id}`, "aria-current": to.list === list ? "page" : null },
        list.title,
        " ",
        h("span", { class: "n" }, fmt(list.members.length)),
      ),
    ),
    h("a", { href: "#/journal", "aria-current": to.kind === "journal" ? "page" : null }, "Journal"),
  );

  const views = { home: homeView, list: () => LIST_VIEWS[to.ring](to.list, to.ring), key: () => keyView(to.arg), search: () => searchView(to.arg), journal: journalView, lost };
  const content = views[to.kind]();
  view.replaceChildren(...[content].flat(Infinity).filter(Boolean));
  view.className = to.kind;

  if (still) {
    current = to;
    return;
  }
  // Coming back from a key to its list lands where the reader left it.
  const back = to.kind === "list" && from?.kind === "key";
  scrollTo({ top: back ? (scrolls.get(to.id) ?? 0) : 0, behavior: "instant" });
  if (from && !typing) view.focus({ preventScroll: true });
  current = to;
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
  const built = Math.max(...LISTS.map((list) => list.data?.generated_at ?? 0));
  const link = (pubkey) => {
    const npub = encode("npub", pubkey);
    return h("a", { href: `#/key/${npub}` }, label(people.get(pubkey) ?? { npub }));
  };
  const links = (keys) => [...keys].map(link).flatMap((key, i) => (i ? [", ", key] : [key]));
  const data = LISTS.find((list) => list.data?.seeds)?.data;
  const seeds = data?.seeds ?? [];
  const least = data?.min_engagers > 1 ? `${fmt(data.min_engagers)} keys of the network, reached by chains of engagement that share no key,` : "one key of the network";
  foot.append(
    h("p", {}, "A key is either on a list or unknown, and unknown is not a no. Every membership rests on signed Nostr events: follow a proof link to read one."),
    ...(seeds.length ? [h("p", {}, "The network is ", links(seeds), ` and the keys on the lists. Only its engagement counts: a key gets on a list once ${least} engaged with its work. The reporters are the keys of the network that reported someone.`)] : []),
    h("p", {}, "Around each list is a halo: the keys that people on the list follow. Around each list of works are the people who engage with them too, with a halo of their own. None of them brings anyone onto a list."),
    ...(excluded.size ? [h("p", {}, "Taken out by hand, with what only they brought in: ", links(excluded), ".")] : []),
    ...(unheardKeys.size ? [h("p", {}, "Still listed, but their engagement was set aside by hand: ", links(unheardKeys), ".")] : []),
    ...(unreliableReporters.size ? [h("p", {}, "Taken off the reporters by hand: ", links(unreliableReporters), ".")] : []),
    h("p", {}, "Built on ", day(built), " from events seen on Nostr relays."),
  );
  render();
} else {
  view.replaceChildren(h("p", { class: "notice" }, "No list data found. Run ", h("code", {}, "agate site"), " to build it, then reload."));
}
