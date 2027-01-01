<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { save } from "@tauri-apps/plugin-dialog";
  import { CheckCircle2, CircleAlert, Upload } from "@lucide/svelte";
  import { t } from "./i18n.svelte";
  import { uiError } from "./uiError";

  type FushiExportSummary = {
    exportedBooks: number;
    archivedBooks: number;
    includedEpubs: number;
    totalSessions: number;
    archiveBytes: number;
    language: string;
  };

  let {
    defaultLanguage = "all",
  }: {
    defaultLanguage?: "all" | "ja" | "en";
  } = $props();

  let language = $state<"all" | "ja" | "en">("all");
  let includeEpubs = $state(false);
  let busy = $state(false);
  let error = $state("");
  let summary = $state<FushiExportSummary | null>(null);

  $effect(() => {
    language = defaultLanguage;
  });

  function defaultFileName() {
    const d = new Date();
    const pad = (v: number) => String(v).padStart(2, "0");
    const langTag = language === "all" ? "" : `_${language.toUpperCase()}`;
    return `Fushi_Belldandy_Books${langTag}_${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}_${pad(d.getHours())}-${pad(d.getMinutes())}-${pad(d.getSeconds())}.hoshi`;
  }

  function formatSize(bytes: number): string {
    if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
    return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  }

  async function runExport() {
    const destination = await save({
      defaultPath: defaultFileName(),
      filters: [{ name: t("Hoshi 备份（Fushi 可导入）", "Hoshi Backup (Fushi compatible)"), extensions: ["hoshi"] }],
    });
    if (!destination) return;
    busy = true;
    error = "";
    summary = null;
    try {
      summary = await invoke<FushiExportSummary>("export_fushi_books_backup", {
        destination,
        includeEpubs,
        language,
      });
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-3">
  <p class="text-xs leading-relaxed text-base-content/70">
    {t(
      "生成 Fushi「第三方导入 → 选择备份文件」可直接识别的 .hoshi 导入包，保留每条阅读记录原始 ID（重复导入不重复计数）。",
      "Create a .hoshi package compatible with Fushi's Third-Party Import. Original session IDs are preserved so re-importing never double-counts.",
    )}
  </p>

  <div class="flex flex-wrap items-center justify-between gap-2">
    <span class="text-sm">{t("导出语种", "Language Scope")}</span>
    <div class="join">
      {#each [["ja", t("仅日语", "Japanese")], ["en", t("仅英语", "English")], ["all", t("全部", "All")]] as const as [val, label] (val)}
        <button
          type="button"
          class="btn join-item btn-xs {language === val ? 'btn-active' : ''}"
          disabled={busy}
          onclick={() => (language = val)}
        >
          {label}
        </button>
      {/each}
    </div>
  </div>

  <div class="flex flex-wrap items-center justify-between gap-2">
    <span class="text-sm">{t("导出内容", "Package Mode")}</span>
    <div class="join">
      <button
        type="button"
        class="btn join-item btn-xs {!includeEpubs ? 'btn-active' : ''}"
        disabled={busy}
        onclick={() => (includeEpubs = false)}
      >
        {t("仅统计与进度（轻量）", "Stats & Progress (Light)")}
      </button>
      <button
        type="button"
        class="btn join-item btn-xs {includeEpubs ? 'btn-active' : ''}"
        disabled={busy}
        onclick={() => (includeEpubs = true)}
      >
        {t("含 EPUB 书籍（完整）", "Include EPUBs (Full)")}
      </button>
    </div>
  </div>

  <p class="text-xs leading-relaxed text-base-content/60">
    {#if includeEpubs}
      {t(
        "提示：Fushi 会将整个备份包导入到当前激活的语言配置中（建议按语种分开导出）。完整包会把 Fushi 书架中尚未收录的 EPUB 一并导入。",
        "Note: Fushi imports the entire archive into its currently active language profile (exporting per language is recommended). Full mode also imports new EPUBs into Fushi.",
      )}
    {:else}
      {t(
        "提示：Fushi 会将整个备份包导入到当前激活的语言配置中（建议按语种分开导出）。轻量包体积小、导出快，会导入所有书的阅读统计，并同步 Fushi 书架中已有书籍的阅读进度。",
        "Note: Fushi imports the entire archive into its currently active language profile (exporting per language is recommended). Light mode imports statistics for all books and updates bookmarks for books already in Fushi.",
      )}
    {/if}
  </p>

  <div>
    <button
      type="button"
      class="btn btn-neutral btn-sm"
      disabled={busy}
      onclick={runExport}
    >
      {#if busy}
        <span class="loading loading-spinner loading-xs"></span>
        {t("正在导出…", "Exporting…")}
      {:else}
        <Upload class="size-3.5" />
        {t("导出 Fushi 导入包 (.hoshi)", "Export for Fushi (.hoshi)")}
      {/if}
    </button>
  </div>

  {#if summary}
    <div class="alert alert-success py-2.5 text-xs">
      <CheckCircle2 class="size-4 shrink-0" />
      <span>
        {t(
          `导出完成：${summary.exportedBooks} 本在读书籍${summary.archivedBooks > 0 ? `、${summary.archivedBooks} 本历史归档` : ""}${summary.includedEpubs > 0 ? `、含 ${summary.includedEpubs} 个 EPUB` : ""}，共 ${summary.totalSessions} 条阅读记录（${formatSize(summary.archiveBytes)}）。请在 Fushi 打开「第三方导入 → 选择备份文件」导入。`,
          `Exported ${summary.exportedBooks} book(s)${summary.archivedBooks > 0 ? `, ${summary.archivedBooks} archived` : ""}${summary.includedEpubs > 0 ? `, ${summary.includedEpubs} EPUB(s)` : ""}, ${summary.totalSessions} session(s) (${formatSize(summary.archiveBytes)}). Open Fushi → Third-Party Import → Select backup file.`,
        )}
      </span>
    </div>
  {/if}

  {#if error}
    <div class="alert alert-error py-2.5 text-xs">
      <CircleAlert class="size-4 shrink-0" />
      <span class="select-text whitespace-pre-wrap">{uiError(error)}</span>
    </div>
  {/if}
</div>
