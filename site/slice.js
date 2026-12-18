const NS = "http://www.w3.org/2000/svg";
const TAU = Math.PI * 2;
const BOX = 200;
const RADIUS = 78;
const RIND = 0.035;

export function svg(tag, attrs = {}, ...children) {
  const el = document.createElementNS(NS, tag);
  for (const [name, value] of Object.entries(attrs)) {
    if (value != null) el.setAttribute(name, value);
  }
  el.append(...children);
  return el;
}

function seeded(hex) {
  let a = parseInt(hex.slice(0, 8), 16) | 0;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function stone(random) {
  return {
    waves: [2, 3, 4, 5].map((k) => ({
      k,
      amp: ((0.35 + random() * 0.65) * 0.11) / (k - 1),
      phase: random() * TAU,
    })),
    lean: random() * TAU,
    reach: 0.06 + random() * 0.1,
  };
}

/** The outline of the stone shrunk to `t`. Inner outlines get rounder and lean off centre, and never cross. */
function outline(shape, t, points) {
  const off = shape.reach * RADIUS * (1 - t);
  const cx = BOX / 2 + Math.cos(shape.lean) * off;
  const cy = BOX / 2 + Math.sin(shape.lean) * off;
  const calm = 0.35 + 0.65 * t;
  let d = "";
  for (let i = 0; i < points; i++) {
    const angle = (i / points) * TAU;
    let r = 1;
    for (const wave of shape.waves) r += wave.amp * calm * Math.cos(wave.k * angle + wave.phase);
    r *= RADIUS * t;
    const x = (cx + r * Math.cos(angle)).toFixed(1);
    const y = (cy + r * Math.sin(angle)).toFixed(1);
    d += `${i ? "L" : "M"}${x} ${y}`;
  }
  return `${d}Z`;
}

/**
 * A cross-section of a stone whose shape comes from the key.
 * `bands` run from the outside in: `{ weight, cls, title, onclick }`.
 */
export function slice(pubkey, bands, { label, hollow = 0.14, points = 96 } = {}) {
  const random = seeded(pubkey);
  const shape = stone(random);
  const root = svg("svg", { viewBox: `0 0 ${BOX} ${BOX}`, class: "slice" });
  if (label) {
    root.setAttribute("role", "img");
    root.setAttribute("aria-label", label);
  } else {
    root.setAttribute("aria-hidden", "true");
  }
  root.append(svg("path", { d: outline(shape, 1, points), class: "rind" }));

  const total = bands.reduce((sum, band) => sum + band.weight, 0);
  const room = 1 - RIND - hollow;
  let t = 1 - RIND;
  let shade = 0;
  bands.forEach((band, i) => {
    shade = (shade + 1 + Math.floor(random() * 2)) % 3;
    const path = svg("path", {
      d: outline(shape, t, points),
      class: `band ${band.cls} v${shade}`,
    });
    path.style.animationDelay = `${Math.round((i / bands.length) * 600)}ms`;
    if (band.title) path.append(svg("title", {}, band.title));
    if (band.onclick) {
      path.classList.add("pick");
      path.addEventListener("click", band.onclick);
    }
    root.append(path);
    t -= (room * band.weight) / total;
  });
  root.append(svg("path", { d: outline(shape, hollow, points), class: "hollow" }));
  return root;
}

/** Stands in for a missing profile picture. */
export function pebble(pubkey) {
  const bands = ["n0", "n1", "n2"].map((cls) => ({ weight: 1, cls }));
  return slice(pubkey, bands, { hollow: 0.22, points: 40 });
}
