/**
 * Goldens for `ubume_core::time`: ISO strings and the locale formats the app shows, at random
 * instants in several zones. Each case records the zone's offset at that instant so the Rust
 * side can replay it with a fixed offset and no time zone database.
 */
import { int, pick, rng, writeGolden } from "../lib.ts";

const random = rng(8122026);
const zones = ["UTC", "Africa/Johannesburg", "America/New_York", "America/St_Johns", "Asia/Kolkata", "Asia/Kathmandu", "Australia/Lord_Howe", "Pacific/Chatham", "Pacific/Kiritimati", "Pacific/Pago_Pago", "Europe/London"];

function offsetSeconds(ms: number, timeZone: string): number {
  const parts = Object.fromEntries(
    new Intl.DateTimeFormat("en-US", { timeZone, hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric", era: "short" })
      .formatToParts(new Date(ms))
      .map((part) => [part.type, part.value]),
  );
  const year = parts.era === "BC" ? 1 - Number(parts.year) : Number(parts.year);
  const wall = new Date(0);
  wall.setUTCFullYear(year, Number(parts.month) - 1, Number(parts.day));
  wall.setUTCHours(Number(parts.hour), Number(parts.minute), Number(parts.second), 0);
  return Math.round((wall.getTime() - Math.floor(Math.trunc(ms) / 1000) * 1000) / 1000);
}

const instants = [
  0, 1, -1, 999, 1000, 86_399_999, 86_400_000, -86_400_000, 1_700_000_000_000, 1_796_734_509_000, 951_782_400_000, 951_868_800_000,
  1_709_164_800_000, 4_102_444_800_000, 946_684_799_999, 946_684_800_000, 1_711_846_800_000, 1_730_595_600_000, 1.5, -0.5, 1_700_000_000_123.75,
  ...Array.from({ length: 3000 }, () => int(random, -2_000_000_000, 4_200_000_000) * 1000 + int(random, 0, 999)),
];

const formats = instants.map((ms) => {
  const timeZone = pick(random, zones);
  const date = new Date(ms);
  return {
    ms,
    offsetSeconds: offsetSeconds(ms, timeZone),
    time: date.toLocaleTimeString([], { timeZone }),
    timeShort: date.toLocaleTimeString([], { timeZone, hour: "2-digit", minute: "2-digit" }),
    monthDay: date.toLocaleDateString([], { timeZone, month: "short", day: "numeric" }),
    clock24: new Intl.DateTimeFormat("en-GB", { timeZone, hour: "2-digit", minute: "2-digit" }).format(date),
    weekday: new Intl.DateTimeFormat("en-US", { timeZone, weekday: "short" }).format(date),
    isoDate: new Intl.DateTimeFormat("en-CA", { timeZone, dateStyle: "short" }).format(date),
  };
});

const isoInstants = [...instants, 8.64e15, -8.64e15, 8.64e15 + 1, NaN, Infinity, -62_167_219_200_000, -62_167_219_200_001, 253_402_300_799_999, 253_402_300_800_000, -62_198_755_200_000, 1e15, -1e15];
const iso = isoInstants.map((ms) => {
  let text: string | null = null;
  try {
    text = new Date(ms).toISOString();
  } catch {}
  return { ms: Number.isFinite(ms) ? ms : String(ms), text };
});

const parseTexts = [
  "2026-12-08T13:05:09.000Z", "2026-12-08T13:05:09Z", "2026-12-08T13:05Z", "2026-12-08", "2026-12", "2026", "2026-12-08T13:05:09.5Z",
  "2026-12-08T13:05:09.123456Z", "2026-12-08T13:05:09+02:00", "2026-12-08T13:05:09-05:30", "2026-12-08T24:00:00Z", "2026-12-08T24:00:01Z",
  "2026-02-29", "2024-02-29", "2026-13-01", "2026-00-10", "2026-12-32", "2026-12-08T25:00Z", "2026-12-08T13:60Z", "2026-12-08T13:05:60Z",
  "+275760-09-13T00:00:00.000Z", "+275760-09-13T00:00:00.001Z", "-271821-04-20T00:00:00.000Z", "-000000-01-01T00:00:00Z", "+002026-12-08T00:00:00Z",
  "0000-01-01T00:00:00Z", "0001-01-01", "9999-12-31T23:59:59.999Z", "", "not a date", "2026-12-08T", "2026-12-08T13", "2026-12-08T13:05:09.Z",
  "2026-12-08T13:05:09+0200", "2026-12-08T13:05:09+24:00", "2026-12-08t13:05:09z", " 2026-12-08", "2026-12-08 ", "2026-1-8", "20261208",
  "1970-01-01T00:00:00.000Z", "1969-12-31T23:59:59.999Z", "2026-12-08T13:05:09.1Z", "2026-12-08T13:05:09.12Z", "2026-12-08T13:05:09.9999Z",
  ...isoInstants.filter((ms) => Number.isFinite(ms) && Math.abs(ms as number) <= 8.64e15).slice(0, 400).map((ms) => new Date(ms as number).toISOString()),
];
const parse = parseTexts.map((text) => {
  const value = Date.parse(text);
  return { text, ms: Number.isNaN(value) ? null : value };
});

writeGolden("core", "time.json", { formats, iso, parse });
