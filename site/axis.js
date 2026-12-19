const STEPS = [
  ["Hours", 1],
  ["Hours", 3],
  ["Hours", 6],
  ["Hours", 12],
  ["Date", 1],
  ["Date", 2],
  ["Date", 7],
  ["Date", 14],
  ["Month", 1],
  ["Month", 3],
  ["Month", 6],
  ["FullYear", 1],
  ["FullYear", 5],
];

/** Round values from 0 up to the first one that reaches `most`. */
export function levels(most, steps = 3) {
  const rough = Math.max(1, most / steps);
  const power = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 5, 10].map((n) => n * power).find((n) => n >= rough);
  const count = Math.max(1, Math.ceil(most / step));
  return Array.from({ length: count + 1 }, (_, i) => i * step);
}

// Midnight goes by its day, and January by its year.
function named(date, unit) {
  if (unit === "Hours" && !date.getHours()) return "Date";
  if (unit === "Month" && !date.getMonth()) return "FullYear";
  return unit;
}

/** Round moments between two times, in seconds: at most `room` of them, in the reader's time zone. */
export function moments(from, to, room = 5) {
  for (const [unit, n] of STEPS) {
    const date = new Date(from * 1000);
    date.setHours(0, 0, 0, 0);
    if (unit === "Month" || unit === "FullYear") date.setMonth(0, 1);
    const found = [];
    while (found.length <= room && date <= to * 1000) {
      if (date >= from * 1000) found.push({ at: date / 1000, unit: named(date, unit) });
      date[`set${unit}`](date[`get${unit}`]() + n);
    }
    if (found.length <= room) return found;
  }
  return [];
}
