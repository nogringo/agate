// Signs with a browser extension (NIP-07) or with a remote signer (NIP-46). The page never sees
// the key of the reader.
const KEPT = "agate-signer";
const CONNECT_RELAYS = ["wss://promenade.fiatjaf.com", "wss://relay.ditto.pub", "wss://relay.primal.net"];
// Long enough to find the phone and to approve.
const PATIENCE = 120_000;
// A phone drops the connections of the page while the signer is in front.
const STAYS = { enableReconnect: true };

let session = stored();
let remote = null;

function stored() {
  try {
    return JSON.parse(localStorage.getItem(KEPT));
  } catch {
    return null;
  }
}

function keep(next) {
  session = next;
  localStorage.setItem(KEPT, JSON.stringify(next));
}

const library = () => import("./vendor/nip46.js");
const toHex = (bytes) => [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
const fromHex = (hex) => Uint8Array.from(hex.match(/../g), (byte) => parseInt(byte, 16));

/** The key that the reader signs with, or null. */
export const signedIn = () => session?.pubkey ?? null;

export function signOut() {
  remote?.close();
  remote = session = null;
  localStorage.removeItem(KEPT);
}

export async function useExtension() {
  if (!window.nostr) throw new Error("This browser has no Nostr extension.");
  keep({ method: "extension", pubkey: await window.nostr.getPublicKey() });
}

async function keepRemote(signer, secret) {
  const pubkey = await signer.getPublicKey();
  remote = signer;
  keep({ method: "remote", pubkey, secret: toHex(secret), bunker: { ...signer.bp, secret: null } });
}

/** An address for a signer to open or to scan. `connected` resolves once it did. */
export async function invite(signal) {
  const { BunkerSigner, SimplePool, createNostrConnectURI, encode, generateSecretKey, getPublicKey } = await library();
  const secret = generateSecretKey();
  const uri = createNostrConnectURI({
    clientPubkey: getPublicKey(secret),
    relays: CONNECT_RELAYS,
    secret: toHex(crypto.getRandomValues(new Uint8Array(16))),
    perms: ["sign_event:1985"],
    name: "Agate",
    url: location.origin,
  });
  const params = { pool: new SimplePool(STAYS), timeout: PATIENCE };
  const connected = BunkerSigner.fromURI(secret, uri, params, signal).then((signer) => keepRemote(signer, secret));
  return { uri, qr: encode(uri).data, connected };
}

export async function useBunker(address, onauth) {
  const { BunkerSigner, SimplePool, generateSecretKey, parseBunkerInput } = await library();
  const bunker = address.startsWith("bunker://") ? await parseBunkerInput(address) : null;
  if (!bunker?.relays.length) throw new Error("This is not a bunker:// address with a relay in it.");
  const secret = generateSecretKey();
  const signer = BunkerSigner.fromBunker(secret, bunker, { pool: new SimplePool(STAYS), timeout: PATIENCE, onauth });
  await signer.connect({ name: "Agate", url: location.origin });
  await keepRemote(signer, secret);
}

async function connection(onauth) {
  if (remote) return remote;
  const { BunkerSigner, SimplePool } = await library();
  const params = { pool: new SimplePool(STAYS), timeout: PATIENCE, onauth };
  return (remote = BunkerSigner.fromBunker(fromHex(session.secret), session.bunker, params));
}

/** `onauth` gets the address of a page when the signer wants the reader to approve there. */
export async function sign(template, onauth) {
  const { method, pubkey } = session;
  if (method === "extension" && !window.nostr) throw new Error("The Nostr extension does not answer.");
  const event = method === "extension" ? await window.nostr.signEvent(template) : await (await connection(onauth)).signEvent(template);
  if (event.pubkey !== pubkey) throw new Error("Your signer used another key. Sign out, then in again.");
  return event;
}
