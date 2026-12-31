import type { ProfileId } from "./profile.svelte";
import type { LookupEntry } from "./types";

export type LookupHistoryItem = {
  id: string;
  profile: ProfileId;
  query: string;
  expression: string;
  reading: string;
  timestamp: number;
  source: "dictionary" | "reader";
};

const STORAGE_KEY = "belldandy.lookupHistory.v1";
const MAX_PER_PROFILE = 200;
const MAX_QUERY_LEN = 48;

function loadInitial(): LookupHistoryItem[] {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(
      (item): item is LookupHistoryItem =>
        item &&
        typeof item.id === "string" &&
        (item.profile === "ja" || item.profile === "en") &&
        typeof item.query === "string" &&
        typeof item.expression === "string" &&
        typeof item.timestamp === "number",
    );
  } catch {
    return [];
  }
}

let persistTimer: ReturnType<typeof setTimeout> | null = null;
let pendingItems: LookupHistoryItem[] | null = null;

function flushPersist() {
  if (persistTimer) {
    clearTimeout(persistTimer);
    persistTimer = null;
  }
  if (!pendingItems) return;
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(pendingItems));
  } catch {}
  pendingItems = null;
}

if (typeof window !== "undefined") {
  window.addEventListener("pagehide", flushPersist);
  window.addEventListener("beforeunload", flushPersist);
}

function persist(items: LookupHistoryItem[], immediate = false) {
  pendingItems = items;
  if (immediate) {
    flushPersist();
    return;
  }
  if (persistTimer) clearTimeout(persistTimer);
  persistTimer = setTimeout(flushPersist, 350);
}

export const lookupHistory = $state<{ items: LookupHistoryItem[] }>({
  items: loadInitial(),
});

export function recordLookupHistory(
  profile: ProfileId,
  query: string,
  topEntry: LookupEntry | undefined,
  source: "dictionary" | "reader",
) {
  const trimmed = query.trim();
  if (!trimmed || !topEntry) return;
  const rawExpr = typeof topEntry.expression === "string" ? topEntry.expression.trim() : "";
  const rawReading = typeof topEntry.reading === "string" ? topEntry.reading.trim() : "";
  const rawMatched = typeof topEntry.matched === "string" ? topEntry.matched.trim() : "";
  const expression = rawExpr || rawMatched || trimmed.slice(0, MAX_QUERY_LEN);
  const reading = rawReading && rawReading !== expression ? rawReading : "";
  // Avoid persisting long copied paragraphs from clipboard monitor or reader scans
  const storedQuery =
    trimmed.length > MAX_QUERY_LEN
      ? (rawMatched || expression).slice(0, MAX_QUERY_LEN)
      : trimmed;
  const dedupeKey = `${profile}:${expression.toLowerCase()}`;
  const sameProfile = lookupHistory.items
    .filter((item) => item.profile === profile)
    .filter((item) => `${item.profile}:${(item.expression || item.query).toLowerCase()}` !== dedupeKey);
  const otherProfiles = lookupHistory.items.filter((item) => item.profile !== profile);
  const nextSameProfile: LookupHistoryItem[] = [
    {
      id: `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
      profile,
      query: storedQuery,
      expression,
      reading,
      timestamp: Date.now(),
      source,
    },
    ...sameProfile,
  ].slice(0, MAX_PER_PROFILE);
  const next = [...nextSameProfile, ...otherProfiles].sort((a, b) => b.timestamp - a.timestamp);
  lookupHistory.items = next;
  persist(next);
}

export function removeLookupHistory(id: string) {
  const next = lookupHistory.items.filter((item) => item.id !== id);
  lookupHistory.items = next;
  persist(next);
}

export function clearLookupHistory(profile?: ProfileId) {
  const next = profile
    ? lookupHistory.items.filter((item) => item.profile !== profile)
    : [];
  lookupHistory.items = next;
  persist(next);
}
