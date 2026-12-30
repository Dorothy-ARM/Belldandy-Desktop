<script lang="ts">
  import { BookOpen, ChartLine, LibraryBig, Settings } from "@lucide/svelte";
  import { t } from "./i18n.svelte";
  import { activeProfile, switchProfile } from "./profile.svelte";
  import Titlebar from "./Titlebar.svelte";
  import type { AppView } from "./types";

  let {
    view,
    onNavigate,
  }: {
    view: AppView;
    onNavigate: (view: AppView) => void;
  } = $props();

  const destinations = $derived([
    ["books", t("书架", "Books"), LibraryBig],
    ["dictionary", t("词典", "Dictionary"), BookOpen],
    ["statistics", t("统计", "Statistics"), ChartLine],
  ] as const);

  const menu =
    "menu w-full gap-1 px-1.5 [--menu-active-bg:var(--color-base-300)] " +
    "[--menu-active-fg:var(--color-base-content)]";

  const item = "tooltip tooltip-right mx-auto flex size-11 items-center justify-center p-0";

  function toggleProfile() {
    switchProfile(activeProfile.id === "en" ? "ja" : "en");
  }
</script>

<aside class="flex w-18 shrink-0 flex-col border-r border-base-300 bg-base-200">
  <Titlebar class="bg-base-200" />
  <ul class="{menu} flex-1 pt-2">
    {#each destinations as [id, label, Icon] (id)}
      <li>
        <button
          class="{item} {view === id ? 'menu-active' : ''}"
          data-tip={label}
          onclick={() => onNavigate(id)}
        >
          <Icon class="size-6 {view === id ? '' : 'opacity-55'}" />
        </button>
      </li>
    {/each}
  </ul>
  <ul class="{menu} pb-2">
    <li>
      <button
        class="{item} text-xs font-semibold tracking-wide"
        data-tip={activeProfile.id === "en"
          ? t("当前：English Profile（点击切换日语）", "Profile: English (click for Japanese)")
          : t("当前：日本語 Profile（点击切换英语）", "Profile: Japanese (click for English)")}
        onclick={toggleProfile}
      >
        <span class="rounded-md border border-base-content/20 px-1.5 py-0.5 text-[11px] leading-none">
          {activeProfile.id === "en" ? "EN" : "日"}
        </span>
      </button>
    </li>
    <li>
      <button
        class="{item} {view === 'settings' ? 'menu-active' : ''}"
        data-tip={t("设置", "Settings")}
        onclick={() => onNavigate("settings")}
      >
        <Settings class="size-6 {view === 'settings' ? '' : 'opacity-55'}" />
      </button>
    </li>
  </ul>
</aside>
