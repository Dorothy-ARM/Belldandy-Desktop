<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { save } from "@tauri-apps/plugin-dialog";
  import { Download, RefreshCw } from "@lucide/svelte";
  import { t } from "./i18n.svelte";
  import { statsConfig } from "./statsConfig.svelte";
  import { formatNumber } from "./statsModel.svelte";

  type ReportSources = {
    belldandyBooks: number;
    ankiDbPath: string | null;
    fushiDbPath: string | null;
    ankiConnected: boolean;
    fushiConnected: boolean;
  };

  type ReportSummary = {
    startDate: string;
    endDate: string;
    totalDays: number;
    totalHours: number;
    dailyAvgMin: number;
    recent4wAvgMin: number;
    peakWeekAvgMin: number;
    ankiHours: number;
    readingHours: number;
    audiobookHours: number;
    videoHours: number;
    gameHours: number;
    totalChars: number;
    avgSpeedCph: number;
    totalMined: number;
    studiedMined: number;
    dailyAvgMined: number;
    recent4wAvgMined: number;
    activeMiningDays: number;
  };

  type WeeklyTimePoint = {
    weekStart: string;
    days: number;
    anki: number;
    reading: number;
    audiobook: number;
    video: number;
    game: number;
    total: number;
  };

  type CumulativeTimePoint = {
    date: string;
    anki: number;
    reading: number;
    audiobook: number;
    video: number;
    game: number;
    total: number;
  };

  type WeeklyMiningPoint = {
    weekStart: string;
    days: number;
    ja: number;
    en: number;
    total: number;
  };

  type ReadingSpeedPoint = {
    weekStart: string;
    chars: number;
    hours: number;
    speedCph: number;
  };

  type MiningSourceStat = {
    name: string;
    language: string;
    mined: number;
    studied: number;
    studiedPct: number;
  };

  type BookReportItem = {
    title: string;
    language: string;
    hours: number;
    chars: number;
    speedCph: number;
    origin: string;
    mediaKind: string;
  };

  type LearningReport = {
    language: string;
    dayStartHour: number;
    resetMinutes: number;
    sources: ReportSources;
    summary: ReportSummary;
    weeklyTime: WeeklyTimePoint[];
    cumulativeTime: CumulativeTimePoint[];
    weeklyMining: WeeklyMiningPoint[];
    readingSpeed: ReadingSpeedPoint[];
    miningSources: MiningSourceStat[];
    topBooks: BookReportItem[];
  };

  type ExportReportResult = {
    path: string;
    opened: boolean;
  };

  type SeriesDef = {
    key: string;
    label: string;
    color: string;
  };

  type HoverTooltip = {
    x: number;
    y: number;
    title: string;
    rows: Array<{ label: string; value: string; color?: string }>;
  };

  let { language = "all" }: { language: "all" | "ja" | "en" } = $props();

  let includeAnki = $state(true);
  let includeFushi = $state(true);
  // "sync" inherits the minute-exact reset time from Daily Stats; users can still override to 00:00 / 04:00 / 05:00.
  let resetMode = $state<"sync" | "0" | "240" | "300">("sync");
  let splitAudiobook = $state(false);
  let hiddenSeries = $state<Record<string, boolean>>({});
  let loading = $state(false);
  let exporting = $state(false);
  let error = $state<string | null>(null);
  let exportNotice = $state<string | null>(null);
  let report = $state<LearningReport | null>(null);
  let tooltip = $state<HoverTooltip | null>(null);

  let loadSeq = 0;

  const effectiveResetMinutes = $derived(
    resetMode === "sync"
      ? Math.max(0, Math.min(1439, Math.round(statsConfig.statisticsResetTime * 60)))
      : Number(resetMode),
  );

  function formatResetLabel(minutes: number): string {
    const clamped = Math.max(0, Math.min(1439, Math.round(minutes)));
    return `${String(Math.floor(clamped / 60)).padStart(2, "0")}:${String(clamped % 60).padStart(2, "0")}`;
  }

  const allTimeSeries = $derived.by<SeriesDef[]>(() => {
    const isEn = (report?.language ?? language) === "en";
    if (splitAudiobook) {
      return [
        { key: "anki", label: t("背单词", "Anki"), color: "#4da3ff" },
        { key: "video", label: t("看番", "Video"), color: "#f59e56" },
        { key: "readingOnly", label: isEn ? t("无音频英文书", "Non-audio Books") : t("无音频轻小说", "Non-audio Novels"), color: "#76d18a" },
        { key: "audiobook", label: isEn ? t("绑定音频英文书", "Audio-linked Books") : t("绑定音频轻小说", "Audio-linked Novels"), color: "#b088f9" },
        { key: "game", label: "Galgame", color: "#f472b6" },
      ];
    }
    return [
      { key: "anki", label: t("背单词", "Anki"), color: "#4da3ff" },
      { key: "video", label: t("看番", "Video"), color: "#f59e56" },
      { key: "reading", label: isEn ? t("英文阅读（含听读）", "Reading (incl. Audio)") : t("读轻小说（含听读）", "Reading (incl. Audio)"), color: "#76d18a" },
      { key: "game", label: "Galgame", color: "#f472b6" },
    ];
  });

  const activeTimeSeries = $derived(allTimeSeries.filter((s) => !hiddenSeries[s.key]));

  function toggleSeries(key: string) {
    const currentlyHidden = Boolean(hiddenSeries[key]);
    if (!currentlyHidden && activeTimeSeries.length <= 1) return;
    hiddenSeries = { ...hiddenSeries, [key]: !currentlyHidden };
  }

  const miningSeries: SeriesDef[] = [
    { key: "ja", label: t("日语 Lapis", "JA Lapis"), color: "#4da3ff" },
    { key: "en", label: t("英语 Mining", "EN Mining"), color: "#76d18a" },
  ];

  async function loadReport() {
    const seq = ++loadSeq;
    loading = true;
    error = null;
    try {
      const data = await invoke<LearningReport>("build_learning_report", {
        language,
        resetMinutes: effectiveResetMinutes,
        includeAnki,
        includeFushi,
        ankiDbPath: statsConfig.ankiDbPath || null,
        fushiDbPath: statsConfig.fushiDbPath || null,
      });
      if (seq === loadSeq) {
        report = data;
      }
    } catch (e) {
      if (seq === loadSeq) {
        report = null;
        error = String(e);
      }
    } finally {
      if (seq === loadSeq) {
        loading = false;
      }
    }
  }

  $effect(() => {
    language;
    includeAnki;
    includeFushi;
    effectiveResetMinutes;
    statsConfig.fushiDbPath;
    statsConfig.ankiDbPath;
    loadReport();
  });

  async function exportHtml() {
    const snapshot = report;
    if (!snapshot || loading || exporting) return;
    exporting = true;
    exportNotice = null;
    try {
      const today = new Date().toISOString().slice(0, 10);
      const outputPath = await save({
        title: t("导出学习趋势 HTML 报告", "Export Learning Trend HTML Report"),
        defaultPath: `belldandy-learning-report-${snapshot.language}-${today}.html`,
        filters: [{ name: "HTML", extensions: ["html"] }],
      });
      if (!outputPath) return;
      const res = await invoke<ExportReportResult>("export_learning_report_html", {
        report: snapshot,
        outputPath,
        openAfter: true,
      });
      exportNotice = res.opened
        ? t("已导出并在浏览器打开", "Exported and opened in browser")
        : t(`已导出到 ${res.path}（未能自动打开浏览器）`, `Saved to ${res.path} (could not open browser)`);
      setTimeout(() => {
        exportNotice = null;
      }, 6000);
    } catch (e) {
      error = String(e);
    } finally {
      exporting = false;
    }
  }

  function smoothPath(pts: Array<[number, number]>): string {
    if (pts.length < 2) return "";
    let d = `M${pts[0][0].toFixed(1)},${pts[0][1].toFixed(1)}`;
    for (let i = 0; i < pts.length - 1; i++) {
      const [x0, y0] = pts[i];
      const [x1, y1] = pts[i + 1];
      const cx = (x0 + x1) / 2;
      d += ` C${cx.toFixed(1)},${y0.toFixed(1)} ${cx.toFixed(1)},${y1.toFixed(1)} ${x1.toFixed(1)},${y1.toFixed(1)}`;
    }
    return d;
  }

  type StackedGeometry = {
    width: number;
    height: number;
    ml: number;
    mr: number;
    mt: number;
    mb: number;
    cw: number;
    ch: number;
    maxY: number;
    ticks: Array<{ y: number; label: string }>;
    areas: Array<{ key: string; color: string; path: string }>;
    singleBars: Array<{ x: number; y: number; h: number; color: string }>;
    totalLine: string;
    xLabels: Array<{ x: number; label: string }>;
    hitZones: Array<{ index: number; x: number; w: number; cx: number }>;
  };

  function enrichTimeRows<T extends { reading: number; audiobook: number }>(
    rows: T[],
    decimals: number,
  ): Array<T & { readingOnly: number }> {
    const factor = 10 ** decimals;
    const roundN = (v: number) => Math.round(v * factor) / factor;
    return rows.map((r) => ({
      ...r,
      readingOnly: roundN(Math.max(0, r.reading - r.audiobook)),
    }));
  }

  function buildStackedGeometry(
    rows: Array<Record<string, unknown>>,
    series: SeriesDef[],
    xKey: string,
    height: number,
    decimals = 1,
  ): StackedGeometry {
    const width = 920;
    const ml = 48;
    const mr = 20;
    const mt = 16;
    const mb = 30;
    const cw = width - ml - mr;
    const ch = height - mt - mb;
    const factor = 10 ** decimals;
    const totals = rows.map((r) =>
      Math.round(series.reduce((sum, s) => sum + Number(r[s.key] ?? 0), 0) * factor) / factor,
    );
    const maxY = Math.max(1, ...totals) * 1.12;
    const xAt = (i: number) =>
      rows.length <= 1 ? ml + cw / 2 : ml + (i / (rows.length - 1)) * cw;
    const yAt = (v: number) => mt + ch - (v / maxY) * ch;

    const ticks: Array<{ y: number; label: string }> = [];
    for (let i = 0; i <= 4; i++) {
      const val = (maxY * i) / 4;
      ticks.push({ y: yAt(val), label: String(Math.round(val)) });
    }

    const areas: Array<{ key: string; color: string; path: string }> = [];
    const singleBars: Array<{ x: number; y: number; h: number; color: string }> = [];
    let totalLine = "";

    if (rows.length === 1) {
      let acc = 0;
      const cx = xAt(0);
      for (const s of series) {
        const v = Number(rows[0][s.key] ?? 0);
        if (v > 0) {
          const yTop = yAt(acc + v);
          const yBot = yAt(acc);
          singleBars.push({
            x: cx - 26,
            y: yTop,
            h: Math.max(2, yBot - yTop),
            color: s.color,
          });
        }
        acc += v;
      }
    } else if (rows.length > 1) {
      let prevTop = rows.map(() => 0);
      for (const s of series) {
        const top = rows.map((r, i) => prevTop[i] + Number(r[s.key] ?? 0));
        const hasAny = top.some((v, i) => v > prevTop[i]);
        if (hasAny) {
          const upper: Array<[number, number]> = top.map((v, i) => [xAt(i), yAt(v)]);
          const lower: Array<[number, number]> = prevTop
            .map((v, i) => [xAt(i), yAt(v)] as [number, number])
            .reverse();
          const path =
            smoothPath(upper) +
            ` L${lower[0][0].toFixed(1)},${lower[0][1].toFixed(1)} ` +
            smoothPath(lower).replace(/^M[^ ]+/, "") +
            " Z";
          areas.push({ key: s.key, color: s.color, path });
        }
        prevTop = top;
      }
      totalLine = smoothPath(totals.map((v, i) => [xAt(i), yAt(v)]));
    }

    const xLabels: Array<{ x: number; label: string }> = [];
    const step = Math.max(1, Math.ceil(rows.length / 8));
    rows.forEach((r, i) => {
      if (i % step === 0 || i === rows.length - 1) {
        xLabels.push({ x: xAt(i), label: String(r[xKey] ?? "").slice(0, 7) });
      }
    });

    const hitW = Math.max(8, cw / Math.max(rows.length, 1));
    const hitZones = rows.map((_, i) => ({
      index: i,
      x: xAt(i) - hitW / 2,
      w: hitW,
      cx: xAt(i),
    }));

    return {
      width,
      height,
      ml,
      mr,
      mt,
      mb,
      cw,
      ch,
      maxY,
      ticks,
      areas,
      singleBars,
      totalLine,
      xLabels,
      hitZones,
    };
  }

  const weeklyTimeRows = $derived(report ? enrichTimeRows(report.weeklyTime, 1) : []);
  const cumulativeTimeRows = $derived(report ? enrichTimeRows(report.cumulativeTime, 2) : []);

  const weeklyTimeGeo = $derived(
    report
      ? buildStackedGeometry(
          weeklyTimeRows as unknown as Array<Record<string, unknown>>,
          activeTimeSeries,
          "weekStart",
          270,
          1,
        )
      : null,
  );

  const cumulativeTimeGeo = $derived(
    report
      ? buildStackedGeometry(
          cumulativeTimeRows as unknown as Array<Record<string, unknown>>,
          activeTimeSeries,
          "date",
          240,
          2,
        )
      : null,
  );

  const weeklyMiningGeo = $derived(
    report
      ? buildStackedGeometry(
          report.weeklyMining as unknown as Array<Record<string, unknown>>,
          miningSeries,
          "weekStart",
          215,
          1,
        )
      : null,
  );

  const speedGeo = $derived.by(() => {
    const rows = report?.readingSpeed ?? [];
    const width = 920;
    const height = 205;
    const ml = 52;
    const mr = 20;
    const mt = 16;
    const mb = 30;
    const cw = width - ml - mr;
    const ch = height - mt - mb;
    const maxY = Math.max(1000, ...rows.map((r) => r.speedCph)) * 1.15;
    const times = rows.map((r) => Date.parse(r.weekStart));
    const minT = times.length ? Math.min(...times) : 0;
    const maxT = times.length ? Math.max(...times) : 0;
    const xAt = (i: number) =>
      rows.length <= 1 || maxT <= minT
        ? ml + cw / 2
        : ml + ((times[i] - minT) / (maxT - minT)) * cw;
    const yAt = (v: number) => mt + ch - (v / maxY) * ch;
    const ticks = Array.from({ length: 5 }, (_, i) => {
      const val = (maxY * i) / 4;
      return { y: yAt(val), label: formatNumber(Math.round(val)) };
    });
    const pts: Array<[number, number]> = rows.map((r, i) => [xAt(i), yAt(r.speedCph)]);
    const line = smoothPath(pts);
    const step = Math.max(1, Math.ceil(rows.length / 8));
    const xLabels: Array<{ x: number; label: string }> = [];
    rows.forEach((r, i) => {
      if (i % step === 0 || i === rows.length - 1) {
        xLabels.push({ x: xAt(i), label: r.weekStart.slice(0, 7) });
      }
    });
    return { width, height, ml, mr, mt, mb, cw, ch, ticks, pts, line, xLabels, rows };
  });

  function clampTooltipPos(e: MouseEvent, rowCount: number): { x: number; y: number } {
    const estH = 44 + rowCount * 22;
    const estW = 240;
    const x =
      e.clientX + 14 + estW > window.innerWidth
        ? Math.max(12, e.clientX - estW - 14)
        : Math.max(12, e.clientX + 14);
    const y = Math.max(12, Math.min(window.innerHeight - estH - 12, e.clientY - 24));
    return { x, y };
  }

  function showStackedTooltip(
    e: MouseEvent,
    row: Record<string, unknown>,
    series: SeriesDef[],
    titleKey: string,
    unit: string,
    decimals = 1,
  ) {
    const factor = 10 ** decimals;
    const rows: Array<{ label: string; value: string; color?: string }> = series
      .filter((s) => Number(row[s.key] ?? 0) > 0)
      .map((s) => ({
        label: s.label,
        value: `${row[s.key]} ${unit}`,
        color: s.color,
      }));
    const visibleTotal =
      Math.round(series.reduce((sum, s) => sum + Number(row[s.key] ?? 0), 0) * factor) / factor;
    rows.push({
      label: t("总计", "Total"),
      value: `${visibleTotal} ${unit}`,
    });
    const days = Number(row.days ?? 0);
    const baseTitle = String(row[titleKey] ?? "");
    const title = days > 0 && days < 7 ? `${baseTitle} (${days} ${t("天", "d")})` : baseTitle;
    const pos = clampTooltipPos(e, rows.length);
    tooltip = {
      x: pos.x,
      y: pos.y,
      title,
      rows,
    };
  }

  function showSpeedTooltip(e: MouseEvent, row: ReadingSpeedPoint) {
    const rows = [
      {
        label: t("阅读速度", "Speed"),
        value: `${formatNumber(row.speedCph)} ${t("字/时", "ch/h")}`,
        color: "#10b981",
      },
      {
        label: t("字数", "Characters"),
        value: `${formatNumber(row.chars)} (${row.hours} h)`,
      },
    ];
    const pos = clampTooltipPos(e, rows.length);
    tooltip = {
      x: pos.x,
      y: pos.y,
      title: row.weekStart,
      rows,
    };
  }

  function hideTooltip() {
    tooltip = null;
  }
</script>

<div class="flex flex-col gap-5">
  <!-- Control & Data Source Bar -->
  <div class="card border border-base-300 bg-base-100 p-3.5">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div class="flex flex-wrap items-center gap-2 text-xs">
        <span class="badge badge-outline gap-1.5">
          <span class="size-2 rounded-full bg-success"></span>
          Belldandy ({report?.sources.belldandyBooks ?? 0} {t("本", "books")})
        </span>
        <label
          class="label cursor-pointer gap-1.5 rounded-full border border-base-300 px-2.5 py-0.5"
          title={report?.sources.ankiDbPath ?? t("未检测到 Anki 数据库", "Anki DB not detected")}
        >
          <input
            type="checkbox"
            class="checkbox checkbox-xs"
            bind:checked={includeAnki}
          />
          <span
            class="size-2 rounded-full {report?.sources.ankiConnected
              ? 'bg-info'
              : 'bg-base-content/25'}"
          ></span>
          <span>Anki</span>
        </label>
        <label
          class="label cursor-pointer gap-1.5 rounded-full border border-base-300 px-2.5 py-0.5"
          title={report?.sources.fushiDbPath ?? t("未检测到 Fushi 数据库", "Fushi DB not detected")}
        >
          <input
            type="checkbox"
            class="checkbox checkbox-xs"
            bind:checked={includeFushi}
          />
          <span
            class="size-2 rounded-full {report?.sources.fushiConnected
              ? 'bg-secondary'
              : 'bg-base-content/25'}"
          ></span>
          <span>Fushi {t("历史", "Archive")}</span>
        </label>
        <label class="flex items-center gap-1.5 pl-1 text-base-content/70">
          <span>{t("日切", "Day start")}</span>
          <select
            class="select select-xs select-bordered w-28"
            bind:value={resetMode}
          >
            <option value="sync">{t("跟随设置", "Sync")} ({formatResetLabel(Math.round(statsConfig.statisticsResetTime * 60))})</option>
            <option value="0">00:00</option>
            <option value="240">04:00</option>
            <option value="300">05:00</option>
          </select>
        </label>
        {#if (report?.summary.audiobookHours ?? 0) > 0}
          <label
            class="label cursor-pointer gap-1.5 rounded-full border border-base-300 px-2.5 py-0.5"
            title={t("默认合并全部轻小说阅读；勾选后按“是否已绑定音频书籍”拆看（书籍维度，非逐条播放状态）", "All book reading is unified by default; check to split by audio-linked books (book-level, not per-session playback)")}
          >
            <input
              type="checkbox"
              class="checkbox checkbox-xs"
              bind:checked={splitAudiobook}
            />
            <span>{t("按音频书籍拆看", "Split Audio-linked")}</span>
          </label>
        {/if}
      </div>

      <div class="flex items-center gap-2">
        {#if exportNotice}
          <span class="text-xs text-success">{exportNotice}</span>
        {/if}
        <button
          class="btn btn-ghost btn-xs gap-1"
          disabled={loading}
          onclick={loadReport}
        >
          <RefreshCw class="size-3.5 {loading ? 'animate-spin' : ''}" />
          {t("刷新", "Refresh")}
        </button>
        <button
          class="btn btn-primary btn-xs gap-1.5"
          disabled={!report || loading || exporting}
          onclick={exportHtml}
        >
          <Download class="size-3.5" />
          {t("导出独立 HTML 报告", "Export HTML Report")}
        </button>
      </div>
    </div>
  </div>

  {#if error}
    <div class="alert alert-error text-sm">
      <span>{error}</span>
    </div>
  {/if}

  {#if loading && !report}
    <div class="flex items-center justify-center py-16">
      <span class="loading loading-spinner loading-md"></span>
    </div>
  {:else if report}
    {@const s = report.summary}
    {#if s.totalDays === 0}
      <div class="card border border-base-300 bg-base-100 p-10 text-center text-sm text-base-content/60">
        {t("当前筛选条件下暂无学习记录。", "No learning history found for this filter.")}
      </div>
    {:else}
      <!-- Headline KPI Summary -->
      <section class="card border border-base-300 bg-base-100 p-4">
        <div class="flex flex-wrap items-baseline justify-between gap-2">
          <div>
            <h2 class="text-lg font-bold">
              {report.language === "ja"
                ? t("日语学习时间与挖矿趋势", "Japanese Learning Trend")
                : report.language === "en"
                  ? t("英语学习时间与挖矿趋势", "English Learning Trend")
                  : t("双语学习时间与挖矿趋势", "All-Time Learning Trend")}
            </h2>
            <p class="mt-0.5 text-xs text-base-content/60">
              {s.startDate} — {s.endDate} · {t("共", "")} {s.totalDays} {t("天", "days")} ·
              {t("日切", "Reset")} {formatResetLabel(report.resetMinutes)}
              {#if (report.weeklyTime.at(-1)?.days ?? 7) < 7}
                · {t(`末周 ${report.weeklyTime.at(-1)?.days} 天`, `last week ${report.weeklyTime.at(-1)?.days}d`)}
              {/if}
            </p>
          </div>
          <div class="flex flex-wrap items-center gap-2 text-xs text-base-content/75">
            {#each allTimeSeries as item (item.key)}
              {@const hidden = Boolean(hiddenSeries[item.key])}
              <button
                type="button"
                aria-pressed={!hidden}
                class="flex cursor-pointer items-center gap-1.5 rounded px-1.5 py-0.5 transition-opacity hover:bg-base-200 {hidden ? 'line-through opacity-40' : ''}"
                onclick={() => toggleSeries(item.key)}
              >
                <span class="inline-block size-2.5 rounded-xs" style="background:{item.color}"></span>
                {item.label}
              </button>
            {/each}
            <span class="flex items-center gap-1.5 px-1">
              <span class="inline-block h-0.5 w-3 bg-base-content"></span>
              {t("总计", "Total")}
            </span>
          </div>
        </div>

        <div class="mt-4 grid grid-cols-2 gap-3 sm:grid-cols-4">
          <div class="rounded-lg bg-base-200/70 px-3 py-2.5">
            <div class="text-xs text-base-content/60">{t("全期日均", "All-Time Daily Avg")}</div>
            <div class="mt-0.5 text-xl font-bold tabular-nums">
              {s.dailyAvgMin} <span class="text-xs font-normal text-base-content/60">{t("分钟/天", "min/d")}</span>
            </div>
          </div>
          <div class="rounded-lg bg-base-200/70 px-3 py-2.5">
            <div class="text-xs text-base-content/60">{t("最近 4 周", "Last 4 Weeks")}</div>
            <div class="mt-0.5 text-xl font-bold tabular-nums">
              {s.recent4wAvgMin} <span class="text-xs font-normal text-base-content/60">{t("分钟/天", "min/d")}</span>
            </div>
          </div>
          <div class="rounded-lg bg-base-200/70 px-3 py-2.5">
            <div class="text-xs text-base-content/60">{t("峰值周", "Peak Week")}</div>
            <div class="mt-0.5 text-xl font-bold tabular-nums">
              {s.peakWeekAvgMin} <span class="text-xs font-normal text-base-content/60">{t("分钟/天", "min/d")}</span>
            </div>
          </div>
          <div class="rounded-lg bg-base-200/70 px-3 py-2.5">
            <div class="text-xs text-base-content/60">{t("累计总时长", "Total Hours")}</div>
            <div class="mt-0.5 text-xl font-bold tabular-nums">
              {s.totalHours} <span class="text-xs font-normal text-base-content/60">{t("小时", "h")}</span>
            </div>
          </div>
        </div>

        <div class="mt-3 flex flex-wrap gap-x-5 gap-y-1 text-xs text-base-content/75 tabular-nums">
          <span>{t("背单词累计", "Anki")}: <b class="text-base-content">{s.ankiHours} h</b></span>
          <span>
            {report.language === "en" ? t("英文阅读累计", "Reading") : t("读轻小说累计", "Reading")}:
            <b class="text-base-content">{s.readingHours} h</b>
            {#if s.audiobookHours > 0}
              <span class="text-base-content/55">({t("其中绑定音频书籍", "audio-linked books")} {s.audiobookHours} h)</span>
            {/if}
          </span>
          {#if s.videoHours > 0}
            <span>{t("看番累计", "Video")}: <b class="text-base-content">{s.videoHours} h</b></span>
          {/if}
          {#if s.gameHours > 0}
            <span>Galgame: <b class="text-base-content">{s.gameHours} h</b></span>
          {/if}
          {#if s.totalChars > 0}
            <span>{t("累计阅读", "Read")}: <b class="text-base-content">{formatNumber(s.totalChars)} {t("字", "ch")}</b></span>
            <span>{t("平均速度", "Avg Speed")}: <b class="text-base-content">{formatNumber(s.avgSpeedCph)} {t("字/时", "ch/h")}</b></span>
          {/if}
        </div>
      </section>

      <!-- Chart 1: Weekly Daily Average Time -->
      {#if weeklyTimeGeo && report.weeklyTime.length > 0}
        <section class="flex flex-col gap-2">
          <h3 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
            {t("每周日均时间（分钟/天）", "Weekly Daily Average (min/day)")}
          </h3>
          <div class="card border border-base-300 bg-base-100 p-3">
            <svg
              viewBox="0 0 {weeklyTimeGeo.width} {weeklyTimeGeo.height}"
              class="h-auto w-full overflow-visible"
              role="img"
              aria-label="Weekly daily average study time"
            >
              {#each weeklyTimeGeo.ticks as tick (tick.y)}
                <line
                  x1={weeklyTimeGeo.ml}
                  y1={tick.y}
                  x2={weeklyTimeGeo.width - weeklyTimeGeo.mr}
                  y2={tick.y}
                  class="stroke-base-300"
                  stroke-width="1"
                />
                <text
                  x={weeklyTimeGeo.ml - 8}
                  y={tick.y + 4}
                  text-anchor="end"
                  class="fill-base-content/55 text-[11px] tabular-nums"
                >
                  {tick.label}
                </text>
              {/each}
              {#each weeklyTimeGeo.singleBars as bar, idx (idx)}
                <rect x={bar.x} y={bar.y} width="52" height={bar.h} fill={bar.color} fill-opacity="0.78" rx="3" />
              {/each}
              {#each weeklyTimeGeo.areas as area (area.key)}
                <path d={area.path} fill={area.color} fill-opacity="0.74" />
              {/each}
              {#if weeklyTimeGeo.totalLine}
                <path
                  d={weeklyTimeGeo.totalLine}
                  fill="none"
                  class="stroke-base-content"
                  stroke-width="1.8"
                />
              {/if}
              {#each weeklyTimeGeo.xLabels as lbl (lbl.x)}
                <text
                  x={lbl.x}
                  y={weeklyTimeGeo.height - 8}
                  text-anchor="middle"
                  class="fill-base-content/55 text-[11px]"
                >
                  {lbl.label}
                </text>
              {/each}
              {#each weeklyTimeGeo.hitZones as z (z.index)}
                <rect
                  x={z.x}
                  y={weeklyTimeGeo.mt}
                  width={z.w}
                  height={weeklyTimeGeo.ch}
                  fill="transparent"
                  role="presentation"
                  onmousemove={(e) =>
                    showStackedTooltip(
                      e,
                      weeklyTimeRows[z.index] as unknown as Record<string, unknown>,
                      activeTimeSeries,
                      "weekStart",
                      t("分钟/天", "min/d"),
                      1,
                    )}
                  onmouseleave={hideTooltip}
                />
              {/each}
            </svg>
          </div>
        </section>
      {/if}

      <!-- Chart 2: Cumulative Learning Hours -->
      {#if cumulativeTimeGeo && report.cumulativeTime.length > 0}
        <section class="flex flex-col gap-2">
          <div class="flex items-baseline justify-between">
            <h3 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
              {t("累计学习时间（小时）", "Cumulative Study Time (hours)")}
            </h3>
            <span class="text-xs text-base-content/60 tabular-nums">
              {t("截至", "Through")} {s.endDate} · {s.totalHours} h
            </span>
          </div>
          <div class="card border border-base-300 bg-base-100 p-3">
            <svg
              viewBox="0 0 {cumulativeTimeGeo.width} {cumulativeTimeGeo.height}"
              class="h-auto w-full overflow-visible"
              role="img"
              aria-label="Cumulative study hours"
            >
              {#each cumulativeTimeGeo.ticks as tick (tick.y)}
                <line
                  x1={cumulativeTimeGeo.ml}
                  y1={tick.y}
                  x2={cumulativeTimeGeo.width - cumulativeTimeGeo.mr}
                  y2={tick.y}
                  class="stroke-base-300"
                  stroke-width="1"
                />
                <text
                  x={cumulativeTimeGeo.ml - 8}
                  y={tick.y + 4}
                  text-anchor="end"
                  class="fill-base-content/55 text-[11px] tabular-nums"
                >
                  {tick.label}
                </text>
              {/each}
              {#each cumulativeTimeGeo.singleBars as bar, idx (idx)}
                <rect x={bar.x} y={bar.y} width="52" height={bar.h} fill={bar.color} fill-opacity="0.78" rx="3" />
              {/each}
              {#each cumulativeTimeGeo.areas as area (area.key)}
                <path d={area.path} fill={area.color} fill-opacity="0.74" />
              {/each}
              {#if cumulativeTimeGeo.totalLine}
                <path
                  d={cumulativeTimeGeo.totalLine}
                  fill="none"
                  class="stroke-base-content"
                  stroke-width="1.8"
                />
              {/if}
              {#each cumulativeTimeGeo.xLabels as lbl (lbl.x)}
                <text
                  x={lbl.x}
                  y={cumulativeTimeGeo.height - 8}
                  text-anchor="middle"
                  class="fill-base-content/55 text-[11px]"
                >
                  {lbl.label}
                </text>
              {/each}
              {#each cumulativeTimeGeo.hitZones as z (z.index)}
                <rect
                  x={z.x}
                  y={cumulativeTimeGeo.mt}
                  width={z.w}
                  height={cumulativeTimeGeo.ch}
                  fill="transparent"
                  role="presentation"
                  onmousemove={(e) =>
                    showStackedTooltip(
                      e,
                      cumulativeTimeRows[z.index] as unknown as Record<string, unknown>,
                      activeTimeSeries,
                      "date",
                      t("小时", "h"),
                      2,
                    )}
                  onmouseleave={hideTooltip}
                />
              {/each}
            </svg>
          </div>
        </section>
      {/if}

      <!-- Chart 3: Reading Speed Trend -->
      {#if speedGeo.rows.length > 0}
        <section class="flex flex-col gap-2">
          <div class="flex items-baseline justify-between">
            <h3 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
              {t("阅读速度趋势（字/小时）", "Reading Speed Trend (chars/hour)")}
            </h3>
            <span class="text-xs text-base-content/60 tabular-nums">
              {t("全期均速", "Overall Avg")}: {formatNumber(s.avgSpeedCph)} {t("字/时", "ch/h")}
            </span>
          </div>
          <div class="card border border-base-300 bg-base-100 p-3">
            <svg
              viewBox="0 0 {speedGeo.width} {speedGeo.height}"
              class="h-auto w-full overflow-visible"
              role="img"
              aria-label="Reading speed trend"
            >
              {#each speedGeo.ticks as tick (tick.y)}
                <line
                  x1={speedGeo.ml}
                  y1={tick.y}
                  x2={speedGeo.width - speedGeo.mr}
                  y2={tick.y}
                  class="stroke-base-300"
                  stroke-width="1"
                />
                <text
                  x={speedGeo.ml - 8}
                  y={tick.y + 4}
                  text-anchor="end"
                  class="fill-base-content/55 text-[11px] tabular-nums"
                >
                  {tick.label}
                </text>
              {/each}
              {#if speedGeo.line}
                <path d={speedGeo.line} fill="none" stroke="#10b981" stroke-width="2.2" />
              {/if}
              {#each speedGeo.pts as [cx, cy], idx (idx)}
                <circle
                  {cx}
                  {cy}
                  r="4"
                  fill="#10b981"
                  class="cursor-pointer"
                  role="presentation"
                  onmousemove={(e) => showSpeedTooltip(e, speedGeo.rows[idx])}
                  onmouseleave={hideTooltip}
                />
              {/each}
              {#each speedGeo.xLabels as lbl (lbl.x)}
                <text
                  x={lbl.x}
                  y={speedGeo.height - 8}
                  text-anchor="middle"
                  class="fill-base-content/55 text-[11px]"
                >
                  {lbl.label}
                </text>
              {/each}
            </svg>
          </div>
        </section>
      {/if}

      <!-- Chart 4: Weekly Mining Trend -->
      {#if s.totalMined > 0 && weeklyMiningGeo}
        <section class="flex flex-col gap-2">
          <div class="flex flex-wrap items-baseline justify-between gap-2">
            <h3 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
              {t("每周日均单词挖掘趋势（Lapis / English Mining）", "Weekly Daily Mining Trend")}
            </h3>
            <div class="flex flex-wrap gap-4 text-xs text-base-content/75 tabular-nums">
              <span>{t("累计挖掘", "Mined")}: <b class="text-base-content">{formatNumber(s.totalMined)}</b></span>
              <span>{t("已学", "Studied")}: <b class="text-base-content">{formatNumber(s.studiedMined)}</b></span>
              <span>{t("全期日均", "Avg")}: <b class="text-base-content">{s.dailyAvgMined} {t("条/天", "/d")}</b></span>
              <span>{t("近 4 周", "4w")}: <b class="text-base-content">{s.recent4wAvgMined} {t("条/天", "/d")}</b></span>
            </div>
          </div>
          <div class="card border border-base-300 bg-base-100 p-3">
            <svg
              viewBox="0 0 {weeklyMiningGeo.width} {weeklyMiningGeo.height}"
              class="h-auto w-full overflow-visible"
              role="img"
              aria-label="Weekly daily mined cards"
            >
              {#each weeklyMiningGeo.ticks as tick (tick.y)}
                <line
                  x1={weeklyMiningGeo.ml}
                  y1={tick.y}
                  x2={weeklyMiningGeo.width - weeklyMiningGeo.mr}
                  y2={tick.y}
                  class="stroke-base-300"
                  stroke-width="1"
                />
                <text
                  x={weeklyMiningGeo.ml - 8}
                  y={tick.y + 4}
                  text-anchor="end"
                  class="fill-base-content/55 text-[11px] tabular-nums"
                >
                  {tick.label}
                </text>
              {/each}
              {#each weeklyMiningGeo.singleBars as bar, idx (idx)}
                <rect x={bar.x} y={bar.y} width="52" height={bar.h} fill={bar.color} fill-opacity="0.78" rx="3" />
              {/each}
              {#each weeklyMiningGeo.areas as area (area.key)}
                <path d={area.path} fill={area.color} fill-opacity="0.74" />
              {/each}
              {#if weeklyMiningGeo.totalLine}
                <path
                  d={weeklyMiningGeo.totalLine}
                  fill="none"
                  class="stroke-base-content"
                  stroke-width="1.6"
                />
              {/if}
              {#each weeklyMiningGeo.xLabels as lbl (lbl.x)}
                <text
                  x={lbl.x}
                  y={weeklyMiningGeo.height - 8}
                  text-anchor="middle"
                  class="fill-base-content/55 text-[11px]"
                >
                  {lbl.label}
                </text>
              {/each}
              {#each weeklyMiningGeo.hitZones as z (z.index)}
                <rect
                  x={z.x}
                  y={weeklyMiningGeo.mt}
                  width={z.w}
                  height={weeklyMiningGeo.ch}
                  fill="transparent"
                  role="presentation"
                  onmousemove={(e) =>
                    showStackedTooltip(
                      e,
                      report!.weeklyMining[z.index] as unknown as Record<string, unknown>,
                      miningSeries,
                      "weekStart",
                      t("条/天", "/d"),
                    )}
                  onmouseleave={hideTooltip}
                />
              {/each}
            </svg>
          </div>
        </section>
      {/if}

      <!-- Bottom Grid: Mining Sources & Top Books -->
      <div class="grid gap-5 @5xl:grid-cols-2">
        {#if report.miningSources.length > 0}
          <section class="flex flex-col gap-2">
            <h3 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
              {t("挖矿词源与学习完成度 (Top 25)", "Mining Sources & Completion (Top 25)")}
            </h3>
            <div class="card overflow-hidden border border-base-300 bg-base-100">
              <div class="max-h-96 overflow-y-auto">
                <table class="table table-xs">
                  <thead class="sticky top-0 bg-base-100">
                    <tr>
                      <th>{t("来源作品", "Source")}</th>
                      <th class="w-24 text-right">{t("已学/已挖", "Studied")}</th>
                      <th class="w-24">{t("进度", "Progress")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#each report.miningSources as item (item.name + item.language)}
                      <tr>
                        <td class="max-w-[200px] truncate" title={item.name}>
                          <span class="badge badge-ghost badge-xs mr-1.5">
                            {item.language === "ja" ? "日" : "英"}
                          </span>
                          {item.name}
                        </td>
                        <td class="text-right tabular-nums">
                          {item.studied} / {item.mined}
                        </td>
                        <td>
                          <div class="flex items-center gap-1.5">
                            <progress
                              class="progress progress-primary h-2 w-14"
                              value={item.studiedPct}
                              max="100"
                            ></progress>
                            <span class="w-9 text-right text-[11px] text-base-content/60 tabular-nums">
                              {Math.round(item.studiedPct)}%
                            </span>
                          </div>
                        </td>
                      </tr>
                    {/each}
                  </tbody>
                </table>
              </div>
            </div>
          </section>
        {/if}

        {#if report.topBooks.length > 0}
          <section class="flex flex-col gap-2">
            <h3 class="text-xs font-medium tracking-wide text-base-content/60 uppercase">
              {t("书籍阅读明细 (Top 25)", "Top Books (Top 25)")}
            </h3>
            <div class="card overflow-hidden border border-base-300 bg-base-100">
              <div class="max-h-96 overflow-y-auto">
                <table class="table table-xs">
                  <thead class="sticky top-0 bg-base-100">
                    <tr>
                      <th>{t("书名", "Book")}</th>
                      <th class="text-right">{t("时长", "Hours")}</th>
                      <th class="text-right">{t("字数", "Chars")}</th>
                      <th class="text-right">{t("均速", "Speed")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#each report.topBooks as book, idx (book.title + "\0" + book.language + "\0" + book.origin + "\0" + idx)}
                      <tr>
                        <td class="max-w-[210px] truncate" title={book.title}>
                          <span class="badge badge-ghost badge-xs mr-1.5">{book.origin}</span>
                          {book.title}
                        </td>
                        <td class="text-right tabular-nums">{book.hours} h</td>
                        <td class="text-right tabular-nums">{formatNumber(book.chars)}</td>
                        <td class="text-right tabular-nums">
                          {book.speedCph > 0 ? formatNumber(book.speedCph) : "—"}
                        </td>
                      </tr>
                    {/each}
                  </tbody>
                </table>
              </div>
            </div>
          </section>
        {/if}
      </div>
    {/if}
  {/if}
</div>

{#if tooltip}
  <div
    class="pointer-events-none fixed z-50 rounded-lg bg-neutral px-3 py-2 text-xs text-neutral-content shadow-lg"
    style="left: {tooltip.x}px; top: {tooltip.y}px;"
  >
    <div class="mb-1 font-semibold">{tooltip.title}</div>
    {#each tooltip.rows as row (row.label)}
      <div class="flex items-center justify-between gap-4 tabular-nums">
        <span class="flex items-center gap-1.5">
          {#if row.color}
            <span class="inline-block size-2 rounded-xs" style="background:{row.color}"></span>
          {/if}
          {row.label}
        </span>
        <span class="font-semibold">{row.value}</span>
      </div>
    {/each}
  </div>
{/if}
