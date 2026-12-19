import { decode, encode } from "./bech32.js";
import { pebble, slice } from "./slice.js";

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

const view = document.getElementById("view");
const nav = document.getElementById("lists");
const foot = document.getElementById("foot");
const input = document.getElementById("q");

const people = new Map();
let journal = null;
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

function breakdown(counts) {
  return counts
    .map((n, action) => n && `${fmt(n)} ${ACTIONS[action].did}`)
    .filter(Boolean)
    .join(", ");
}

// `on` holds the lists a key is on, `off` the ones it got engagement for without making it.
const stranger = (pubkey) => ({ pubkey, npub: encode("npub", pubkey), on: new Map(), off: new Map(), gave: [] });

function person(key) {
  let known = people.get(key.pubkey);
  if (!known) {
    known = stranger(key.pubkey);
    people.set(key.pubkey, known);
  }
  if (key.name) known.name = key.name;
  if (key.nip05) known.nip05 = key.nip05.replace(/^_@/, "");
  if (key.about) known.about = key.about;
  if (key.picture?.startsWith("https://")) known.picture = key.picture;
  return known;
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

async function load() {
  const [log, ...files] = await Promise.all(["journal", ...LISTS.map((list) => list.id)].map(read));
  LISTS.forEach((list, i) => {
    const data = files[i];
    list.data = data;
    list.members = [];
    list.unlisted = [];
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
  return files.some(Boolean);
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

function strip(made, most) {
  const bar = h("span", { class: "strip", role: "img", "aria-label": breakdown(made.counts), title: breakdown(made.counts) });
  if (made.engagers.length) bar.style.width = `${Math.max(6, Math.sqrt(made.engagers.length / most) * 100)}%`;
  made.counts.forEach((n, action) => {
    if (!n) return;
    const part = h("span", { class: `a${action}` });
    part.style.flexGrow = n;
    bar.append(part);
  });
  return h("span", { class: "strip-track" }, bar);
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

function listView(list) {
  document.title = `${list.title}, Agate`;
  const { data, members, state } = list;
  const intro = h("header", { class: "intro" }, h("h1", {}, list.title));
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
  const rows = h("ol", { class: "rows" });
  const status = h("p", { class: "status", "aria-live": "polite" });
  const more = h("button", { class: "more", type: "button" });

  const draw = () => {
    const shown = members
      .filter((made) => made.engagers.length >= state.min && [...state.actions].every((action) => made.counts[action]))
      .sort(SORTS[state.sort].by);
    status.textContent = !shown.length
      ? "No one matches. Loosen a filter to see more."
      : shown.length < members.length
        ? `${fmt(shown.length)} of ${fmt(members.length)} match.`
        : "";
    rows.replaceChildren(
      ...shown.slice(0, state.limit).map((made, i) =>
        h(
          "li",
          {},
          h(
            "a",
            { class: "row", href: `#/key/${made.person.npub}` },
            h("span", { class: "rank" }, fmt(i + 1)),
            avatar(made.person),
            identity(made.person),
            h("span", { class: "made" }, count(made.workCount, list.work, list.works)),
            strip(made, most),
            h("span", { class: "keys" }, fmt(made.engagers.length), h("span", { class: "hidden" }, " keys engaged")),
          ),
        ),
      ),
    );
    more.hidden = shown.length <= state.limit;
    more.textContent = `Show ${fmt(Math.min(PAGE, shown.length - state.limit))} more`;
  };
  more.addEventListener("click", () => {
    state.limit += PAGE;
    draw();
  });

  const chips = ACTIONS.map((action, i) => {
    if (!(action.many in data.events)) return null;
    const having = members.filter((made) => made.counts[i]).length;
    const chip = h(
      "button",
      { type: "button", class: `chip a${i}`, "aria-pressed": String(state.actions.has(i)) },
      h("span", { class: "swatch" }),
      `${action.did} `,
      h("span", { class: "n" }, fmt(having)),
    );
    chip.addEventListener("click", () => {
      if (!state.actions.delete(i)) state.actions.add(i);
      chip.setAttribute("aria-pressed", String(state.actions.has(i)));
      state.limit = PAGE;
      draw();
    });
    return chip;
  });

  const select = (field, options) => {
    const control = h(
      "select",
      {},
      options.map(([value, text]) => h("option", { value, selected: String(state[field]) === String(value) }, text)),
    );
    control.addEventListener("change", () => {
      state[field] = field === "min" ? Number(control.value) : control.value;
      state.limit = PAGE;
      draw();
    });
    return control;
  };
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
        h("label", {}, "Engaged by ", select("min", [list.floor, ...floors].map((n) => [n, atLeast(n)]))),
        h("label", {}, "Sort by ", select("sort", sorts)),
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
    ),
    h(
      "span",
      { class: "when" },
      day(act.at),
      h("a", { class: "proof", href: `${VIEWER}/${encode("note", act.proof)}`, rel: "noopener", title: `Event ${act.proof}` }, "Proof"),
    ),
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
        made.uncounted > 0 && h("p", { class: "caption" }, `Not counted: ${count(made.uncounted, "key", "keys")} that are part of the network only through them, or that were set aside by hand.`),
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

function engagedWith(who) {
  const listed = who.gave.filter(({ member: made }) => made.listed).length;
  if (listed) return `engaged with ${count(listed, "person", "people")} who are`;
  return `engaged with ${count(who.gave.length, "person", "people")} who are not on one either`;
}

function verdict(who) {
  const on = [...who.on.values()];
  const byHand = [
    seedKeys.has(who.pubkey) && " It is one of the seeds, which the network starts from.",
    unheardKeys.has(who.pubkey) && " Its engagement was set aside by hand: it counts for no one.",
    unreliableReporters.has(who.pubkey) && " It was taken off the reporters by hand.",
  ]
    .filter(Boolean)
    .join("");
  if (on.length === 1) return `On the ${on[0].list.title.toLowerCase()} list.${byHand}`;
  if (on.length) return `On ${on.length} lists: ${sentence(on.map((made) => made.list.title.toLowerCase()))}.${byHand}`;
  if (excluded.has(who.pubkey)) return "Taken out by hand. This key is on no list, and its engagement counts for no one.";
  if (who.off.size) {
    const had = [...who.off.values()].map(({ list }) => `its ${list.works}`);
    return `Not on a list. Too few independent keys of the network engaged with ${sentence(had)} so far: the count is below. Unknown is not a no.`;
  }
  if (who.gave.length) return `Not on a list. This key is here because it ${engagedWith(who)}. Unknown is not a no.`;
  return "Unknown. This key is on no list. Unknown is not a no: it only means that no key of the network was seen engaging with an article, a spec, a theme, a repository, a wiki article or an app from this key.";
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

function journalView() {
  document.title = "Journal, Agate";
  const intro = h("header", { class: "intro" }, h("h1", {}, "Journal"));
  if (!journal) return [intro, h("p", { class: "notice" }, "The journal is missing. Run ", h("code", {}, "agate site"), " to build it.")];
  intro.append(
    h("p", { class: "lede" }, `Agate reads about a few keys at a time. The ${count(journal.network, "key", "keys")} of the network, seeds and listed keys, get a visit every day, and their relays and follows are read every week.`),
    h("p", { class: "lede" }, `The candidates are the ${count(journal.candidates, "key", "keys")} that they engaged with or follow. ${journal.unread ? `${fmt(journal.unread)} of them wait for a first visit.` : "All of them got a visit."}`),
  );
  if (!journal.visits.length) return [intro, h("p", { class: "notice" }, "Nothing was read yet.")];
  return [intro, h("ol", { class: "visits" }, journal.visits.flatMap(visitLines))];
}

function keyView(npub) {
  const decoded = decode(npub);
  if (decoded?.hrp !== "npub" || decoded.hex.length !== 64) return lost();
  const who = people.get(decoded.hex) ?? stranger(decoded.hex);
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
        h("p", { class: `verdict ${who.on.size ? "listed" : ""}` }, verdict(who)),
        freshness(who),
      ),
    ),
    [...who.on.values(), ...who.off.values()].map(membership),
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
  const reach = (who) => Math.max(0, ...[...who.on.values()].map((made) => made.engagers.length));
  const hits = [...people.values()]
    .filter(
      (who) =>
        who.name?.toLowerCase().includes(needle) ||
        who.nip05?.toLowerCase().includes(needle) ||
        who.npub.startsWith(needle) ||
        who.pubkey.startsWith(needle),
    )
    .sort((a, b) => reach(b) - reach(a) || b.gave.length - a.gave.length);

  const intro = h("header", { class: "intro" }, h("h1", { class: "quiet" }, `Matches for "${query}"`));
  if (!hits.length) {
    return [intro, h("p", { class: "notice" }, "No name or key on the lists matches. To check a key, paste its whole npub or its 64 hex characters.")];
  }
  return [
    intro,
    hits.length > RESULTS_SHOWN && h("p", { class: "status" }, `Showing the first ${RESULTS_SHOWN} of ${fmt(hits.length)}. Type more to narrow it down.`),
    h(
      "ul",
      { class: "rows plain" },
      hits.slice(0, RESULTS_SHOWN).map((who) => {
        const on = [...who.on.values()].map((made) => `${made.list.one}, ${count(made.engagers.length, "key", "keys")} engaged`);
        const off = [...who.off.values()].map((made) => `Not on the ${made.list.title.toLowerCase()} list, ${fmt(made.independent)} of ${fmt(made.list.data.min_engagers)} independent keys`);
        const note = on.length || off.length ? [...on, ...off].join("; ") : `Not on a list, ${engagedWith(who)}`;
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
  const list = LISTS.find((l) => l.id === kind) ?? (kind === "" ? LISTS[0] : null);
  return list ? { kind: "list", list, id: list.id } : { kind: "lost", id: "lost" };
}

const scrolls = new Map();
let current = null;
let lastList = LISTS[0].id;

function render({ typing = false } = {}) {
  const from = current;
  const to = route();
  current = null;

  if (to.kind === "list") lastList = to.list.id;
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

  const views = { list: () => listView(to.list), key: () => keyView(to.arg), search: () => searchView(to.arg), journal: journalView, lost };
  const content = views[to.kind]();
  view.replaceChildren(...[content].flat(Infinity).filter(Boolean));
  view.className = to.kind;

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
    else if (searching) go(`#/${lastList}`, true);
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
    ...(excluded.size ? [h("p", {}, "Taken out by hand, with what only they brought in: ", links(excluded), ".")] : []),
    ...(unheardKeys.size ? [h("p", {}, "Still listed, but their engagement was set aside by hand: ", links(unheardKeys), ".")] : []),
    ...(unreliableReporters.size ? [h("p", {}, "Taken off the reporters by hand: ", links(unreliableReporters), ".")] : []),
    h("p", {}, "Built on ", day(built), " from events seen on Nostr relays."),
  );
  render();
} else {
  view.replaceChildren(h("p", { class: "notice" }, "No list data found. Run ", h("code", {}, "agate site"), " to build it, then reload."));
}
