// NIP-19 keys and ids are bech32 (BIP-173).
const CHARSET = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const GENERATOR = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];

function polymod(values) {
  let chk = 1;
  for (const value of values) {
    const top = chk >>> 25;
    chk = ((chk & 0x1ffffff) << 5) ^ value;
    for (let i = 0; i < 5; i++) {
      if ((top >>> i) & 1) chk ^= GENERATOR[i];
    }
  }
  return chk;
}

function expand(hrp) {
  const codes = [...hrp].map((c) => c.charCodeAt(0));
  return [...codes.map((c) => c >>> 5), 0, ...codes.map((c) => c & 31)];
}

function regroup(values, from, to, pad) {
  const out = [];
  let acc = 0;
  let bits = 0;
  for (const value of values) {
    acc = (acc << from) | value;
    bits += from;
    while (bits >= to) {
      bits -= to;
      out.push((acc >>> bits) & ((1 << to) - 1));
    }
    acc &= (1 << bits) - 1;
  }
  if (pad && bits > 0) out.push((acc << (to - bits)) & ((1 << to) - 1));
  if (!pad && (bits >= from || acc !== 0)) return null;
  return out;
}

export function encode(hrp, hex) {
  const bytes = hex.match(/../g).map((byte) => parseInt(byte, 16));
  const words = regroup(bytes, 8, 5, true);
  const chk = polymod([...expand(hrp), ...words, 0, 0, 0, 0, 0, 0]) ^ 1;
  const checksum = [5, 4, 3, 2, 1, 0].map((i) => (chk >>> (5 * i)) & 31);
  return `${hrp}1${[...words, ...checksum].map((w) => CHARSET[w]).join("")}`;
}

/** Returns `{ hrp, hex }`, or null when the text is not valid bech32. */
export function decode(text) {
  const lower = text.toLowerCase();
  const split = lower.lastIndexOf("1");
  if (split < 1 || lower.length - split < 7) return null;
  const hrp = lower.slice(0, split);
  const words = [...lower.slice(split + 1)].map((c) => CHARSET.indexOf(c));
  if (words.includes(-1) || polymod([...expand(hrp), ...words]) !== 1) return null;
  const bytes = regroup(words.slice(0, -6), 5, 8, false);
  if (!bytes) return null;
  return { hrp, hex: bytes.map((b) => b.toString(16).padStart(2, "0")).join("") };
}
