import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { loadCollapsedDictionaries } from "./dictConfig.svelte";

export type ProfileId = "ja" | "en";

export const activeProfile = $state<{ id: ProfileId; ready: boolean }>({
  id: "ja",
  ready: false,
});

let initialized = false;

export async function initProfile(): Promise<ProfileId> {
  if (!initialized) {
    initialized = true;
    listen<string>("belldandy://profile-changed", ({ payload }) => {
      if (payload === "ja" || payload === "en") {
        activeProfile.id = payload;
        void loadCollapsedDictionaries(payload);
      }
    });
  }
  try {
    const current = await invoke<string>("profile_get_active");
    if (current === "ja" || current === "en") {
      activeProfile.id = current;
    }
  } catch {
    // keep default
  }
  activeProfile.ready = true;
  await loadCollapsedDictionaries(activeProfile.id).catch(() => {});
  return activeProfile.id;
}

export async function switchProfile(next: ProfileId): Promise<ProfileId> {
  if (activeProfile.id === next && activeProfile.ready) return next;
  const applied = await invoke<string>("profile_set_active", { profile: next });
  if (applied === "ja" || applied === "en") {
    activeProfile.id = applied;
    activeProfile.ready = true;
    await loadCollapsedDictionaries(applied).catch(() => {});
  }
  return activeProfile.id;
}

export function profileForBookLanguage(bookLanguage?: string | null): ProfileId | null {
  if (!bookLanguage) return null;
  const lower = bookLanguage.trim().toLowerCase();
  if (lower.startsWith("en")) return "en";
  if (lower.startsWith("ja") || lower.startsWith("jp")) return "ja";
  return null;
}
