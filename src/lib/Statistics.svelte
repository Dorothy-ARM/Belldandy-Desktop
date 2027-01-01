<script lang="ts">
  import { listen } from "@tauri-apps/api/event";
  import { Film, Gamepad2, Headphones, Settings, Trash2, Upload, X } from "@lucide/svelte";
  import DailyGoal from "./DailyGoal.svelte";
  import FushiExportSection from "./FushiExportSection.svelte";
  import LearningTrendReport from "./LearningTrendReport.svelte";
  import PageHeader from "./PageHeader.svelte";
  import { t } from "./i18n.svelte";
  import ReadingTime from "./ReadingTime.svelte";
  import StatisticsEdit from "./StatisticsEdit.svelte";
  import StatisticsSettings from "./StatisticsSettings.svelte";
  import { schemeUrl } from "./scheme";
  import { saveStatsConfig, statsConfig } from "./statsConfig.svelte";
  import {
    formatNumber,
    formatUnits,
    readingSpeed,
    StatisticsModel,
  } from "./statsModel.svelte";

  const model = new StatisticsModel();
  let activeTab = $state<"daily" | "trend">("daily");
  let edit = $state<ReturnType<typeof StatisticsEdit>>();
  let settingsDialog = $state<HTMLDialogElement>();
  let fushiExportDialog = $state<HTMLDialogElement>();

  $effect(() => {
    statsConfig.statisticsResetTime;
    statsConfig.includeFushiInStats;
    statsConfig.fushiDbPath;
    model.load();
  });

  function mediaKindLabel(kind: string | null | undefined): string {
    switch (kind) {
      case "video":
        return t("动漫/视频", "Video");
      case "game":
        return "Galgame";
      case "audiobook":
        return t("轻小说·听读", "Book · Audio");
      default:
        return t("书籍", "Book");
    }
  }

  $effect(() => {
    const timer = setInterval(() => model.refreshDate(), 1000);
    const unlisten = listen("sync://books-changed", () => model.scheduleLoad());
    return () => {
      clearInterval(timer);
      unlisten.then((fn) => fn());
    };
  });

  const books = $derived(model.periodBooks);
  const visible = $derived(books.slice(0, model.visibleBookCount));
  const longest = $derived(books[0]?.readingTime ?? 0);
</script>

<svelte:window
  onfocus={() => {
    model.refreshDate();
    if (statsConfig.includeFushiInStats) model.load(true);
  }}
/>

<div class="flex h-full flex-col bg-base-100">
  <PageHeader title={t("阅读统计", "Statistics")}>
    {#snippet actions()}
      <div class="join mr-2">
        <button
          class="btn join-item btn-xs {activeTab === 'daily' ? 'btn-active' : 'btn-ghost'}"
          onclick={() => (activeTab = "daily")}
        >
          {t("日常统计", "Daily")}
        </button>
        <button
          class="btn join-item btn-xs {activeTab === 'trend' ? 'btn-active' : 'btn-ghost'}"
          onclick={() => (activeTab = "trend")}
        >
          {t("学习趋势", "Trend Report")}
        </button>
      </div>
      {#if activeTab === "daily"}
        <button
          class="btn btn-xs mr-1 {statsConfig.includeFushiInStats ? 'btn-secondary btn-outline' : 'btn-ghost'}"
          title={t("合并 Fushi 的动漫、Galgame、英语和阅读统计", "Include Fushi anime, galgame, English & reading stats")}
          onclick={() => {
            statsConfig.includeFushiInStats = !statsConfig.includeFushiInStats;
            saveStatsConfig();
          }}
        >
          {statsConfig.includeFushiInStats ? t("含 Fushi", "Fushi On") : t("仅本机", "Local Only")}
        </button>
      {/if}
      <div class="join mr-1">
        {#each [["all", t("全部", "All")], ["ja", "日本語"], ["en", "English"]] as const as [lang, label] (lang)}
          <button
            class="btn join-item btn-xs {model.languageFilter === lang ? 'btn-active' : 'btn-ghost'}"
            onclick={() => (model.languageFilter = lang)}
          >
            {label}
          </button>
        {/each}
      </div>
      <button
        class="btn btn-ghost btn-xs mr-1"
        title={t("将 Belldandy 阅读记录导出为 Fushi 可导入的 .hoshi 包", "Export Belldandy reading records for Fushi")}
        onclick={() => fushiExportDialog?.showModal()}
      >
        <Upload class="size-3.5" />
        {t("导出到 Fushi", "Export to Fushi")}
      </button>
      <button
        class="btn btn-ghost btn-sm btn-square"
        title={t("统计设置", "Settings")}
        onclick={() => settingsDialog?.showModal()}
      >
        <Settings class="size-4" />
      </button>
    {/snippet}
  </PageHeader>

  <main class="min-h-0 flex-1 overflow-y-auto">
    <div class="@container mx-auto flex max-w-6xl flex-col gap-5 p-4">
      {#if activeTab === "trend"}
        <LearningTrendReport language={model.languageFilter} />
      {:else}
      <div class="grid items-start gap-5 @5xl:grid-cols-2">
        <section class="flex flex-col gap-2">
          <h2 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
            {t("每日目标", "Daily Goal")}
          </h2>
          <DailyGoal {model} />
        </section>

        <section class="flex flex-col gap-2">
          <h2 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
            {t("阅读时长", "Reading Time")}
          </h2>
          <ReadingTime {model} />
          <div class="card border border-base-300 bg-base-100">
            <ul class="list">
              <li class="list-row items-center py-2.5">
                <span class="list-col-grow text-sm">{t("已读字数", "Characters Read")}</span>
                <span class="text-sm text-base-content/70 tabular-nums">
                  {formatNumber(model.summary.charactersRead)}
                </span>
              </li>
              <li class="list-row items-center py-2.5">
                <span class="list-col-grow text-sm">{t("阅读速度", "Reading Speed")}</span>
                <span class="text-sm text-base-content/70 tabular-nums">
                  {formatNumber(readingSpeed(model.readingSummary))} {t("字/小时", "/ h")}
                </span>
              </li>
              {#if model.selectedDay === null}
                <li class="list-row items-center py-2.5">
                  <span class="list-col-grow text-sm">{t("累计时长", "Total Time")}</span>
                  <span class="text-sm text-base-content/70 tabular-nums">
                    {formatUnits(model.summary.readingTime)}
                  </span>
                </li>
              {/if}
            </ul>
          </div>
        </section>
      </div>

      {#if books.length > 0}
        <section class="flex flex-col gap-2">
          <h2 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
            {statsConfig.includeFushiInStats
              ? t("作品与媒体明细（含 Fushi）", "Books & Media (incl. Fushi)")
              : t("书籍明细", "Books")}
          </h2>
          <div class="card overflow-hidden border border-base-300 bg-base-100">
            <ul class="list">
              {#each visible as book (book.id)}
                {@const isFushi = book.origin === "fushi"}
                <li class="list-row items-center {isFushi ? '' : 'has-[button.list-col-grow:hover]:bg-base-200'}">
                  {#if book.cover}
                    <img
                      src={schemeUrl("cover", book.isDeleted ? `archive/${book.id}` : book.id) +
                        "?w=120"}
                      alt=""
                      class="h-12 w-[34px] rounded object-cover"
                    />
                  {:else if isFushi && book.mediaKind === "video"}
                    <div class="flex h-12 w-[34px] items-center justify-center rounded bg-warning/15 text-warning">
                      <Film class="size-4" />
                    </div>
                  {:else if isFushi && book.mediaKind === "game"}
                    <div class="flex h-12 w-[34px] items-center justify-center rounded bg-secondary/15 text-secondary">
                      <Gamepad2 class="size-4" />
                    </div>
                  {:else if isFushi && book.mediaKind === "audiobook"}
                    <div class="flex h-12 w-[34px] items-center justify-center rounded bg-primary/15 text-primary">
                      <Headphones class="size-4" />
                    </div>
                  {:else}
                    <div class="h-12 w-[34px] rounded bg-base-content/20"></div>
                  {/if}
                  <button
                    class="list-col-grow min-w-0 text-left {isFushi ? 'cursor-default' : 'after:absolute after:inset-0'}"
                    disabled={isFushi}
                    onclick={() => {
                      if (!isFushi) edit?.show(book.folder, book.title);
                    }}
                  >
                    <div class="flex items-center gap-1.5">
                      {#if book.isDeleted}
                        <Trash2 class="size-3.5 shrink-0 text-base-content/50" />
                      {/if}
                      {#if isFushi}
                        <span class="badge badge-xs badge-secondary badge-outline shrink-0">
                          Fushi · {mediaKindLabel(book.mediaKind)}
                        </span>
                      {/if}
                      <span class="truncate text-sm">{book.title}</span>
                    </div>
                    <div class="mt-1 flex items-center gap-2 pr-2">
                      <span
                        class="h-[5px] rounded-full bg-base-content/25"
                        style="width: {longest > 0
                          ? Math.max((book.readingTime / longest) * 60, 2)
                          : 0}%"
                      ></span>
                      <span class="text-xs text-base-content/50 tabular-nums">
                        {formatUnits(book.readingTime)}
                      </span>
                    </div>
                  </button>
                  <div class="hidden w-24 flex-col items-end @2xl:flex">
                    <span class="text-sm tabular-nums">{formatNumber(book.charactersRead)}</span>
                    <span class="text-xs text-base-content/50">{t("字数", "Characters")}</span>
                  </div>
                  <div class="hidden w-24 flex-col items-end @2xl:flex">
                    <span class="text-sm tabular-nums">
                      {book.mediaKind !== "video" && book.mediaKind !== "game" && readingSpeed(book) > 0
                        ? `${formatNumber(readingSpeed(book))} ${t("字/小时", "/ h")}`
                        : "—"}
                    </span>
                    <span class="text-xs text-base-content/50">{t("阅读速度", "Reading Speed")}</span>
                  </div>
                </li>
              {/each}
            </ul>
          </div>
          {#if model.visibleBookCount < books.length}
            <button
              class="btn btn-ghost btn-sm self-start"
              onclick={() => (model.visibleBookCount += 5)}
            >
              {t("显示更多", "Show More")}
            </button>
          {/if}
        </section>
      {/if}
      {/if}
    </div>
  </main>
</div>

<StatisticsEdit bind:this={edit} onChanged={() => model.load()} />

<dialog class="modal" bind:this={settingsDialog}>
  <div class="modal-box flex max-w-md flex-col gap-6">
    <div class="flex items-center justify-between">
      <h3 class="text-base font-semibold">{t("统计设置", "Statistics Settings")}</h3>
      <form method="dialog">
        <button class="btn btn-ghost btn-sm btn-square" title={t("关闭", "Close")}><X class="size-4" /></button>
      </form>
    </div>
    <StatisticsSettings />
  </div>
  <form method="dialog" class="modal-backdrop">
    <button>{t("关闭", "close")}</button>
  </form>
</dialog>

<dialog class="modal" bind:this={fushiExportDialog}>
  <div class="modal-box flex max-w-md flex-col gap-4">
    <div class="flex items-center justify-between">
      <h3 class="text-base font-semibold">{t("导出阅读记录到 Fushi", "Export Reading Records to Fushi")}</h3>
      <form method="dialog">
        <button class="btn btn-ghost btn-sm btn-square" title={t("关闭", "Close")}><X class="size-4" /></button>
      </form>
    </div>
    <FushiExportSection defaultLanguage={model.languageFilter} />
  </div>
  <form method="dialog" class="modal-backdrop">
    <button>{t("关闭", "close")}</button>
  </form>
</dialog>
