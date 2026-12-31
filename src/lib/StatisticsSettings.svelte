<script lang="ts">
  import { t, uiLabel } from "./i18n.svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { ask } from "@tauri-apps/plugin-dialog";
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

  const autostartModes: StatisticsAutostartMode[] = ["Off", "Page Turn", "On"];

  let archivedCount = $state(0);

  $effect(() => {
    loadArchivedCount();
    const unlisten = listen("sync://books-changed", loadArchivedCount);
    return () => {
      unlisten.then((fn) => fn());
    };
  });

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
