// Signs with a browser extension (NIP-07) or with a remote signer (NIP-46). The page never sees
// the key of the reader.
const KEPT = "agate-signer";
const CONNECT_RELAYS = ["wss://promenade.fiatjaf.com", "wss://relay.ditto.pub", "wss://relay.primal.net"];
// A phone drops the connections of the page while the signer is in front.
const STAYS = { enableReconnect: true };

let session = stored();
let remote = null;
// The connection outlives a request, and each request shows the address to approve at in its own place.
let showAddress = null;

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
// 0 is no limit: no one can tell how long a person needs to read a request.
const paramsWith = (pool) => ({ pool, timeout: 0, authTimeout: 0, onauth: (address) => showAddress?.(address) });
const toHex = (bytes) => [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
const fromHex = (hex) => Uint8Array.from(hex.match(/../g), (byte) => parseInt(byte, 16));

/** The key that the reader signs with, or null. */
export const signedIn = () => session?.pubkey ?? null;

export function signOut() {
  remote?.close();
  remote = session = null;
  localStorage.removeItem(KEPT);
}

// Those who sign in give up with `signal`. What a signer answers after that does not count.

export async function useExtension(signal) {
  if (!window.nostr) throw new Error("This browser has no Nostr extension.");
  const pubkey = await window.nostr.getPublicKey();
  signal.throwIfAborted();
  keep({ method: "extension", pubkey });
}

async function keepRemote(signer, secret, signal, greet) {
  const stop = () => signer.close();
  signal.addEventListener("abort", stop);
  try {
    if (signal.aborted) stop();
    await greet?.();
    const pubkey = await signer.getPublicKey();
    signal.throwIfAborted();
    remote = signer;
    keep({ method: "remote", pubkey, secret: toHex(secret), bunker: { ...signer.bp, secret: null } });
  } finally {
    signal.removeEventListener("abort", stop);
  }
}

/**
 * An address for a signer to open or to scan. `connected` resolves once it did.
 * Here and below, `onauth` gets the address of a page when the signer wants the reader to approve there.
 */
export async function invite(signal, onauth) {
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
  showAddress = onauth;
  const connected = BunkerSigner.fromURI(secret, uri, paramsWith(new SimplePool(STAYS)), signal).then((signer) => keepRemote(signer, secret, signal));
  return { uri, qr: encode(uri).data, connected };
}

export async function useBunker(address, signal, onauth) {
  const { BunkerSigner, SimplePool, generateSecretKey, parseBunkerInput } = await library();
  const bunker = address.startsWith("bunker://") ? await parseBunkerInput(address) : null;
  if (!bunker?.relays.length) throw new Error("This is not a bunker:// address with a relay in it.");
  const secret = generateSecretKey();
  showAddress = onauth;
  const signer = BunkerSigner.fromBunker(secret, bunker, paramsWith(new SimplePool(STAYS)));
  await keepRemote(signer, secret, signal, () => signer.connect({ name: "Agate", url: location.origin }));
}

async function connection() {
  if (remote) return remote;
  const { BunkerSigner, SimplePool } = await library();
  return (remote = BunkerSigner.fromBunker(fromHex(session.secret), session.bunker, paramsWith(new SimplePool(STAYS))));
}

export async function sign(template, onauth) {
  showAddress = onauth;
  const { method, pubkey } = session;
  if (method === "extension" && !window.nostr) throw new Error("The Nostr extension does not answer.");
  const event = method === "extension" ? await window.nostr.signEvent(template) : await (await connection()).signEvent(template);
  if (event.pubkey !== pubkey) throw new Error("Your signer used another key. Sign out, then in again.");
  return event;
}
