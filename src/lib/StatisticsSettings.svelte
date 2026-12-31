<script lang="ts">
  import { t, uiLabel } from "./i18n.svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { ask, open } from "@tauri-apps/plugin-dialog";
  import SettingRow from "./SettingRow.svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import {
    statsConfig,
    saveStatsConfig,
    type StatisticsAutostartMode,
  } from "./statsConfig.svelte";
  import { configureSync } from "./syncConfig.svelte";
  import type { BookStatistics } from "./types";

  type ExternalSourcesInfo = {
    fushiDbPath: string | null;
    fushiConnected: boolean;
    fushiBooks: number;
    fushiVideos: number;
    fushiGames: number;
    fushiEnglishEvents: number;
    ankiDbPath: string | null;
    ankiConnected: boolean;
    ankiReviews: number;
    ankiMined: number;
  };

  const autostartModes: StatisticsAutostartMode[] = ["Off", "Page Turn", "On"];

  let archivedCount = $state(0);
  let externalSources = $state<ExternalSourcesInfo | null>(null);

  $effect(() => {
    loadArchivedCount();
    const unlisten = listen("sync://books-changed", loadArchivedCount);
    return () => {
      unlisten.then((fn) => fn());
    };
  });

  $effect(() => {
    statsConfig.fushiDbPath;
    statsConfig.ankiDbPath;
    refreshExternalSources();
  });

  async function refreshExternalSources() {
    externalSources = await invoke<ExternalSourcesInfo>("detect_external_sources", {
      fushiDbPath: statsConfig.fushiDbPath || null,
      ankiDbPath: statsConfig.ankiDbPath || null,
    }).catch(() => null);
  }

  async function browseFushiDb() {
    const picked = await open({
      title: t("选择 Fushi 数据库 (fushi.db)", "Select Fushi Database (fushi.db)"),
      filters: [{ name: "SQLite DB", extensions: ["db", "sqlite", "sqlite3"] }],
    });
    if (typeof picked === "string" && picked) {
      statsConfig.fushiDbPath = picked;
      saveStatsConfig();
    }
  }

  async function browseAnkiDb() {
    const picked = await open({
      title: t("选择 Anki 数据库 (collection.anki2)", "Select Anki Database (collection.anki2)"),
      filters: [{ name: "Anki Collection", extensions: ["anki2"] }],
    });
    if (typeof picked === "string" && picked) {
      statsConfig.ankiDbPath = picked;
      saveStatsConfig();
    }
  }

  async function loadArchivedCount() {
    const books = await invoke<BookStatistics[]>("load_all_statistics", {
      resetTime: Math.round(statsConfig.statisticsResetTime * 60),
    });
    archivedCount = books.filter((book) => book.isDeleted).length;
  }

  const archiveWarning = $derived(t(
    `将清除 ${archivedCount} 本已删除书籍的统计记录。`,
    `This will delete the statistics of ${archivedCount} deleted books.`,
  ));

  async function clearArchive() {
    if (!(await ask(archiveWarning, {
      title: t("清空归档？", "Clear Archive?"),
      okLabel: t("清空", "Clear"), cancelLabel: t("取消", "Cancel"),
      kind: "warning",
    }))) return;
    await invoke("clear_statistics_archive");
    await loadArchivedCount();
  }

  function resetTimeToInput(hours: number): string {
    const total = Math.round(hours * 60);
    const h = Math.floor(total / 60);
    const m = total % 60;
    return `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}`;
  }

  function parseResetTime(value: string): number {
    const [h, m] = value.split(":").map(Number);
    if (!Number.isFinite(h) || !Number.isFinite(m)) return statsConfig.statisticsResetTime;
    return h + m / 60;
  }
</script>

<section class="flex flex-col gap-3">
  <SettingRow compact label={t("自动开始统计", "Autostart")}>
    <div class="join">
      {#each autostartModes as mode (mode)}
        <button
          class="btn join-item btn-sm {statsConfig.statisticsAutostartMode === mode
            ? 'btn-active'
            : ''}"
          onclick={() => {
            if (statsConfig.statisticsAutostartMode === mode) return;
            statsConfig.statisticsAutostartMode = mode;
            saveStatsConfig();
          }}
        >
          {uiLabel(mode)}
        </button>
      {/each}
    </div>
  </SettingRow>
  <SettingRow compact label={t("每日重置时间", "Reset Time")}>
    <input
      type="time"
      class="input input-sm w-32"
      value={resetTimeToInput(statsConfig.statisticsResetTime)}
      onchange={(e) => {
        statsConfig.statisticsResetTime = parseResetTime(e.currentTarget.value);
        saveStatsConfig();
        configureSync();
      }}
    />
  </SettingRow>
  <SettingToggle
    compact
    label={t("转入后台时暂停", "Pause in Background")}
    bind:checked={statsConfig.statisticsPauseInBackground}
    onchange={saveStatsConfig}
  />
  <SettingToggle
    compact
    label={t("空闲时暂停", "Pause When Idle")}
    bind:checked={statsConfig.statisticsPauseWhenIdle}
    onchange={saveStatsConfig}
  />
  {#if statsConfig.statisticsPauseWhenIdle}
    <SettingRow compact label={t("空闲时长", "Idle Time")}>
      <label class="input input-sm w-32">
        <input
          type="number"
          class="min-w-0 flex-1 tabular-nums"
          min="1"
          step="1"
          required
          value={statsConfig.statisticsIdleTime}
          onchange={(e) => {
            if (!e.currentTarget.reportValidity()) return;
            statsConfig.statisticsIdleTime = e.currentTarget.valueAsNumber;
            saveStatsConfig();
          }}
        />
        <span class="text-base-content/60">{t("分钟", "min")}</span>
      </label>
    </SettingRow>
  {/if}
  <SettingToggle
    compact
    label={t("不保存空白阅读记录", "Skip Saving Empty Sessions")}
    bind:checked={statsConfig.statisticsSkipEmptySessions}
    onchange={saveStatsConfig}
  />
  <SettingToggle
    compact
    label={t("隐藏首页统计概览", "Hide Stats Overview on Home")}
    bind:checked={statsConfig.statisticsHideOnHome}
    onchange={saveStatsConfig}
  />
</section>

<SettingsSection title={t("Fushi 与外部数据源接入", "Fushi & External Sources")} compact>
  <SettingToggle
    compact
    label={t("日常统计整合 Fushi（动漫 / Galgame / 英语）", "Include Fushi in Daily Stats (Anime / Galgame / EN)")}
    bind:checked={statsConfig.includeFushiInStats}
    onchange={saveStatsConfig}
  />
  <div class="flex flex-col gap-1.5 rounded-lg bg-base-200/60 p-2.5 text-xs">
    <div class="flex items-center justify-between gap-2">
      <span class="font-medium">
        Fushi DB
        {#if externalSources?.fushiConnected}
          <span class="badge badge-xs badge-success ml-1">{t("已连接", "Connected")}</span>
        {:else}
          <span class="badge badge-xs badge-ghost ml-1">{t("未检测", "Not found")}</span>
        {/if}
      </span>
      <div class="flex items-center gap-1">
        {#if statsConfig.fushiDbPath}
          <button
            class="btn btn-ghost btn-xs"
            onclick={() => {
              statsConfig.fushiDbPath = "";
              saveStatsConfig();
            }}
          >
            {t("自动", "Auto")}
          </button>
        {/if}
        <button class="btn btn-outline btn-xs" onclick={browseFushiDb}>
          {t("选择文件", "Browse")}
        </button>
      </div>
    </div>
    <p class="truncate text-[11px] text-base-content/60" title={externalSources?.fushiDbPath ?? ""}>
      {externalSources?.fushiDbPath ?? t("未找到 fushi.db，可手动指定路径", "fushi.db not detected")}
    </p>
    {#if externalSources?.fushiConnected}
      <p class="text-[11px] text-base-content/70 tabular-nums">
        {t("已接入", "Loaded")}: {externalSources.fushiBooks} {t("本书", "books")} ·
        {externalSources.fushiVideos} {t("集动漫", "videos")} ·
        {externalSources.fushiGames} Galgame ·
        {externalSources.fushiEnglishEvents} {t("条英语记录", "EN records")}
      </p>
    {/if}
  </div>

  <div class="flex flex-col gap-1.5 rounded-lg bg-base-200/60 p-2.5 text-xs">
    <div class="flex items-center justify-between gap-2">
      <span class="font-medium">
        Anki DB
        {#if externalSources?.ankiConnected}
          <span class="badge badge-xs badge-info ml-1">{t("已连接", "Connected")}</span>
        {:else}
          <span class="badge badge-xs badge-ghost ml-1">{t("未检测", "Not found")}</span>
        {/if}
      </span>
      <div class="flex items-center gap-1">
        {#if statsConfig.ankiDbPath}
          <button
            class="btn btn-ghost btn-xs"
            onclick={() => {
              statsConfig.ankiDbPath = "";
              saveStatsConfig();
            }}
          >
            {t("自动", "Auto")}
          </button>
        {/if}
        <button class="btn btn-outline btn-xs" onclick={browseAnkiDb}>
          {t("选择文件", "Browse")}
        </button>
      </div>
    </div>
    <p class="truncate text-[11px] text-base-content/60" title={externalSources?.ankiDbPath ?? ""}>
      {externalSources?.ankiDbPath ?? t("未找到 collection.anki2，可手动指定路径", "collection.anki2 not detected")}
    </p>
    {#if externalSources?.ankiConnected}
      <p class="text-[11px] text-base-content/70 tabular-nums">
        {externalSources.ankiReviews.toLocaleString()} {t("条复习", "reviews")} ·
        {externalSources.ankiMined.toLocaleString()} {t("张挖矿卡", "mined cards")}
      </p>
    {/if}
  </div>
</SettingsSection>

{#if archivedCount > 0}
  <SettingsSection title={t("归档", "Archive")} compact>
    <SettingRow compact label={t("清空归档", "Clear Archive")}>
      <button class="btn btn-error btn-sm" onclick={clearArchive}>{t("清空", "Clear")}</button>
    </SettingRow>
    <p class="text-xs text-base-content/60">
      {archiveWarning}
    </p>
  </SettingsSection>
{/if}
