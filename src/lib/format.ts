// Pure formatting helpers (unit-tested).

export function formatElapsed(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  const mm = String(m).padStart(2, "0");
  const ss = String(sec).padStart(2, "0");
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

export function formatDuration(seconds: number | null): string {
  if (seconds == null || !isFinite(seconds)) return "—";
  return formatElapsed(Math.round(seconds));
}

export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}

export function toDb(linear: number): number {
  return linear <= 1e-6 ? -Infinity : 20 * Math.log10(linear);
}

export function fromDb(db: number): number {
  return Math.pow(10, db / 20);
}

export function formatDb(db: number): string {
  if (!isFinite(db)) return "−∞ dB";
  const r = Math.round(db * 10) / 10;
  const sign = r > 0 ? "+" : r < 0 ? "−" : "";
  return `${sign}${Math.abs(r).toFixed(1)} dB`;
}

/** Map dBFS to 0..1 on a meter whose floor is `floor` dB. */
export function meterPosition(db: number, floor = -60): number {
  if (!isFinite(db) || db <= floor) return 0;
  if (db >= 0) return 1;
  return 1 - db / floor;
}

export function formatWhen(ms: number, now = Date.now()): string {
  const d = new Date(ms);
  const today = new Date(now);
  const sameDay = d.toDateString() === today.toDateString();
  const yesterday = new Date(now - 86_400_000).toDateString() === d.toDateString();
  const time = d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  if (sameDay) return `Today ${time}`;
  if (yesterday) return `Yesterday ${time}`;
  return `${d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: d.getFullYear() === today.getFullYear() ? undefined : "numeric" })} ${time}`;
}

/** Normalise a KeyboardEvent into a Tauri accelerator like "CommandOrControl+Alt+R". */
export function accelerator(e: Pick<KeyboardEvent, "key" | "code" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">): string | null {
  const mods: string[] = [];
  if (e.ctrlKey) mods.push("CommandOrControl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (e.metaKey) mods.push("Super");
  let key: string | null = null;
  if (/^Key[A-Z]$/.test(e.code)) key = e.code.slice(3);
  else if (/^Digit[0-9]$/.test(e.code)) key = e.code.slice(5);
  else if (/^F([1-9]|1[0-9]|2[0-4])$/.test(e.code)) key = e.code;
  else if (["Space", "Home", "End", "PageUp", "PageDown", "Insert", "Pause"].includes(e.code)) key = e.code;
  if (!key || mods.length === 0) return null;
  return [...mods, key].join("+");
}

export function prettyAccelerator(acc: string): string {
  return acc.replace("CommandOrControl", "Ctrl").replace("Super", "Win").split("+").join(" + ");
}
