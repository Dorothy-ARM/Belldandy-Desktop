<script lang="ts">
  import { t, uiLabel } from "./i18n.svelte";
  import { ALargeSmall, ArrowDown, ArrowUp, Check, Clock, GripVertical, Hourglass, Percent, SlidersHorizontal, UserPen } from "@lucide/svelte";
  import MojiIcon from "./MojiIcon.svelte";
  import { saveShellConfig, shellConfig } from "./shellConfig.svelte";
  import type { SortOption } from "./types";

  let {
    option,
    reversed,
    custom,
    onpick,
  }: { option: SortOption; reversed: boolean; custom: boolean; onpick: (option: SortOption) => void } = $props();

  const options = [
    ["Recent", Clock],
    ["Title", ALargeSmall],
    ["Author", UserPen],
    ["Progress", Percent],
    ["Time Read", Hourglass],
    ["Characters", MojiIcon],
  ] as const;

  const shown = [
    ["Progress Bar", "bookshelfShowProgressBar"],
    ["Percentage", "bookshelfShowPercentage"],
    ["Characters", "bookshelfShowCharacters"],
    ["Title", "bookshelfShowTitle"],
    ["Author", "bookshelfShowAuthor"],
  ] as const;

  let open = $state(false);
  let menu = $state<HTMLDivElement>();

  $effect(() => {
    if (!open) return;
    const outside = (event: Event) => {
      if (!menu?.contains(event.target as Node)) open = false;
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key === "Escape") open = false;
    };
    window.addEventListener("pointerdown", outside, true);
    window.addEventListener("keydown", escape);
    return () => {
      window.removeEventListener("pointerdown", outside, true);
      window.removeEventListener("keydown", escape);
    };
  });

  function pick(next: SortOption) {
    onpick(next);
    open = false;
  }
</script>

<div bind:this={menu} class="dropdown dropdown-end dropdown-open">
  <button class="btn btn-ghost btn-sm btn-square" title={t("排序与视图", "Sort and view")} onclick={() => (open = !open)}>
    <SlidersHorizontal class="size-4" />
  </button>
  {#if open}
    <div class="dropdown-content z-10 mt-1 flex w-56 flex-col gap-1 rounded-box border border-base-300 bg-base-100 p-2 shadow-md">
      <ul class="menu w-full p-0">
        <li class="menu-title">{t("排序方式", "Sorting by...")}</li>
        {#each options as [value, Icon] (value)}
          <li>
            <button
              class={option === value ? "menu-active" : ""}
              onclick={() => pick(value)}
            >
              <Icon class="size-4" />
              {uiLabel(value)}
              {#if option === value}
                {#if (value === "Title" || value === "Author") !== reversed}
                  <ArrowUp class="ml-auto size-3.5" />
                {:else}
                  <ArrowDown class="ml-auto size-3.5" />
                {/if}
              {/if}
            </button>
          </li>
        {/each}
        {#if custom}
          <li>
            <button
              class={option === "Custom" ? "menu-active" : ""}
              onclick={() => pick("Custom")}
            >
              <GripVertical class="size-4" />
              {t("自定义", "Custom")}
            </button>
          </li>
        {/if}
        <li class="menu-title">{t("布局", "Layout")}</li>
      </ul>
      <div class="join w-full px-1">
        {#each ["Grid", "List"] as const as layout (layout)}
          <button
            class="btn btn-sm join-item flex-1 {shellConfig.bookshelfLayout === layout ? 'btn-active' : ''}"
            onclick={() => {
              shellConfig.bookshelfLayout = layout;
              saveShellConfig();
            }}
          >
            {uiLabel(layout)}
          </button>
        {/each}
      </div>
      {#if shellConfig.bookshelfLayout === "Grid"}
        <ul class="menu w-full p-0">
          <li class="menu-title">{t("显示内容", "Show")}</li>
          {#each shown as [label, key] (key)}
            <li>
              <button
                onclick={() => {
                  shellConfig[key] = !shellConfig[key];
                  saveShellConfig();
                }}
              >
                {uiLabel(label)}
                {#if shellConfig[key]}
                  <Check class="ml-auto size-3.5" />
                {/if}
              </button>
            </li>
          {/each}
        </ul>
      {/if}
      <ul class="menu w-full p-0">
        <li class="menu-title">{t("封面", "Covers")}</li>
      </ul>
      <div class="join w-full px-1 pb-1">
        {#each ["Show", "Blur", "Hide"] as const as mode (mode)}
          <button
            class="btn btn-sm join-item flex-1 {shellConfig.bookshelfCoverMode === mode ? 'btn-active' : ''}"
            onclick={() => {
              shellConfig.bookshelfCoverMode = mode;
              saveShellConfig();
            }}
          >
            {uiLabel(mode)}
          </button>
        {/each}
      </div>
    </div>
  {/if}
</div>
