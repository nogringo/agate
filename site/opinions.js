// `sync` reads the opinions there: DEFAULT_RELAYS in src/main.rs.
const RELAYS = ["wss://relay.primal.net", "wss://relay.ditto.pub"];
// Serves every report that the page shows.
const REPORTS_AT = "wss://agate.uid.ovh";
// Same as in src/cases.rs.
const NAMESPACE = "ovh.uid.agate.report";
export const STANCES = ["justified", "unjustified", "unsure"];
const LABEL = 1985;
const PAGE = 500;
const PATIENCE = 10_000;

// Sends a message to a relay and hands what comes back to `take`, until it returns something.
function talk(url, message, take) {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(url);
    const end = (settle, value) => {
      clearTimeout(late);
      settle(value);
      socket.close();
    };
    const host = new URL(url).host;
    const fail = (why) => end(reject, new Error(`${host}: ${why}`));
    const late = setTimeout(() => fail("no answer in time"), PATIENCE);
    socket.addEventListener("open", () => socket.send(JSON.stringify(message)));
    socket.addEventListener("close", () => fail("no connection"));
    socket.addEventListener("message", ({ data }) => {
      try {
        const result = take(JSON.parse(data));
        if (result !== undefined) end(resolve, result);
      } catch (error) {
        fail(error.message);
      }
    });
  });
}

function ask(url, filter) {
  const events = [];
  return talk(url, ["REQ", "agate", filter], ([type, , content]) => {
    if (type === "EVENT") events.push(content);
    if (type === "EOSE") return events;
    if (type === "CLOSED") throw new Error(content || "refused");
  });
}

async function askAll(url, filter) {
  const events = new Map();
  let until;
  for (;;) {
    const page = await ask(url, { ...filter, limit: PAGE, ...(until && { until }) });
    const fresh = page.filter((event) => !events.has(event.id));
    if (!fresh.length) return [...events.values()];
    for (const event of fresh) events.set(event.id, event);
    until = Math.min(...page.map((event) => event.created_at));
  }
}

const tagged = (event, name) => event.tags.filter((tag) => tag[0] === name);

/** The last opinion of a key on each report, by the id of the report. */
export async function opinionsOf(pubkey) {
  const filter = { kinds: [LABEL], authors: [pubkey], "#L": [NAMESPACE] };
  const answers = await Promise.allSettled(RELAYS.map((url) => askAll(url, filter)));
  if (answers.every(({ status }) => status === "rejected")) throw answers[0].reason;
  const opinions = new Map();
  for (const event of answers.flatMap(({ value }) => value ?? [])) {
    const stance = tagged(event, "l").find((tag) => tag[2] === NAMESPACE)?.[1];
    if (event.pubkey !== pubkey || !STANCES.includes(stance)) continue;
    for (const [, report] of tagged(event, "e")) {
      if (opinions.has(report) && opinions.get(report).at >= event.created_at) continue;
      opinions.set(report, { stance, text: event.content, at: event.created_at, proof: event.id });
    }
  }
  return opinions;
}

/** An event to sign (NIP-32). It names no one: a `p` tag would put the label on that person. */
export function opinionOn(reports, stance, text, after = 0) {
  return {
    kind: LABEL,
    created_at: Math.max(Math.floor(Date.now() / 1000), after + 1),
    tags: [
      ["L", NAMESPACE],
      ["l", stance, NAMESPACE],
      ...reports.map((id) => ["e", id, REPORTS_AT]),
    ],
    content: text,
  };
}

/** Resolves once a relay took the event. The others may still be at it. */
export async function publish(event) {
  const send = async (url) => {
    const [taken, why] = await talk(url, ["EVENT", event], ([type, id, ...answer]) => (type === "OK" && id === event.id ? answer : undefined));
    if (!taken) throw new Error(`${new URL(url).host}: ${why || "refused"}`);
  };
  try {
    await Promise.any(RELAYS.map(send));
  } catch ({ errors }) {
    throw new Error(`No relay took your answer. ${errors.map((error) => error.message).join(". ")}.`);
  }
}

async function hash({ pubkey, created_at, kind, tags, content }) {
  const bytes = new TextEncoder().encode(JSON.stringify([0, pubkey, created_at, kind, tags, content]));
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  return [...digest].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** The event with this id, or null when no relay has it. A relay cannot pass off another one. */
export function eventById(id) {
  const find = async (url) => {
    const [event] = await ask(url, { ids: [id], limit: 1 });
    if (!event || (await hash(event)) !== id) throw new Error("not found");
    return event;
  };
  return Promise.any(RELAYS.map(find)).catch(() => null);
}
