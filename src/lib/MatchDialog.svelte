<script lang="ts">
  import { uiError } from "./uiError";
  import { t, uiLabel } from "./i18n.svelte";
  import { Channel, invoke } from "@tauri-apps/api/core";
  import { ask, open } from "@tauri-apps/plugin-dialog";
  import { isWindows } from "./platform";
  import { sasayakiConfig, saveSasayakiConfig } from "./sasayakiConfig.svelte";
  import type { BookInfo, SasayakiMatchData, SasayakiPlayback } from "./types";

  type EngineChoice = "auto" | "nakuru" | "verdandi";
  type TranscriberStatusInfo = {
    status: string;
    resolvedEngine: "nakuru" | "verdandi";
    recommendedEngine: "nakuru" | "verdandi";
    isa: string;
  };
  type Progress =
    | { state: "downloading"; fraction: number }
    | { state: "transcribing"; through: number; duration: number; remaining: number | null }
    | { state: "rechecking"; done: number; total: number; remaining: number | null }
    | { state: "aligning" };
  type Transcript = {
    through: number;
    duration: number;
    audioName?: string | null;
    audioPath?: string | null;
    engine?: string;
  };

  let { onMatched }: { onMatched: () => void } = $props();

  let dialog = $state<HTMLDialogElement>();
  let bookId = $state("");
  let engineChoice = $state<EngineChoice>("auto");
  let statusInfo = $state<TranscriberStatusInfo>({
    status: "",
    resolvedEngine: "nakuru",
    recommendedEngine: "nakuru",
    isa: "",
  });
  let useAudio = $state(false);
  let subtitleFile = $state<string | null>(null);
  let audioFile = $state<string | null>(null);
  let isMatching = $state(false);
  let progress = $state<Progress | null>(null);
  let characterCount = $state(0);
  let matchData = $state<SasayakiMatchData | null>(null);
  let transcript = $state<Transcript | null>(null);
  let matchError = $state("");
  let audioMatchesTranscript = $state(false);
  let audioMatchSeq = 0;

  const canTranscribe = $derived(statusInfo.status === "available");
  const isVerdandi = $derived(statusInfo.resolvedEngine === "verdandi");
  const file = $derived(useAudio ? audioFile : subtitleFile);
  const hasPartialTranscript = $derived(
    transcript !== null &&
      transcript.through > 0 &&
      !(transcript.duration > 0 && transcript.through + 1.5 >= transcript.duration),
  );
  const resumable = $derived(useAudio && hasPartialTranscript && audioMatchesTranscript);
  const transcriptMismatch = $derived(
    useAudio &&
      transcript !== null &&
      transcript.through > 0 &&
      !!audioFile &&
      !audioMatchesTranscript,
  );

  $effect(() => {
    const id = bookId;
    const path = audioFile;
    const engine = engineChoice;
    const hasTranscript = transcript !== null && transcript.through > 0;
    const seq = ++audioMatchSeq;
    if (!id || !path || !hasTranscript) {
      audioMatchesTranscript = false;
      return;
    }
    invoke<boolean>("sasayaki_transcript_matches_audio", { id, path, engine })
      .then((matched) => {
        if (seq === audioMatchSeq) audioMatchesTranscript = matched;
      })
      .catch(() => {
        if (seq === audioMatchSeq) audioMatchesTranscript = false;
      });
  });

  async function refreshStatusAndData() {
    statusInfo = await invoke<TranscriberStatusInfo>("sasayaki_transcriber_status", {
      id: bookId,
      engine: engineChoice,
    });
    await reload();
  }

  export async function show(id: string) {
    bookId = id;
    if (!isMatching) {
      useAudio = false;
      engineChoice = "auto";
      subtitleFile = null;
      matchError = "";
    }
    await refreshStatusAndData();
    if (canTranscribe && !isMatching) {
      const playback = await invoke<SasayakiPlayback | null>("sasayaki_load_playback", { id });
      audioFile = transcript?.audioPath ?? playback?.audioPath ?? null;
    }
    dialog?.showModal();
  }

  async function selectEngine(next: EngineChoice) {
    if (isMatching || next === engineChoice) return;
    engineChoice = next;
    matchError = "";
    await refreshStatusAndData();
    if (canTranscribe && !audioFile) {
      const playback = await invoke<SasayakiPlayback | null>("sasayaki_load_playback", {
        id: bookId,
      });
      audioFile = transcript?.audioPath ?? playback?.audioPath ?? null;
    }
  }

  async function reload() {
    [matchData, transcript, characterCount] = await Promise.all([
      invoke<SasayakiMatchData | null>("sasayaki_load_match", { id: bookId }),
      statusInfo.status === "available"
        ? invoke<Transcript | null>("sasayaki_load_transcript", {
            id: bookId,
            engine: engineChoice,
          })
        : null,
      invoke<BookInfo>("load_book_info", { id: bookId }).then((info) => info.characterCount),
    ]);
  }

  async function pickFile() {
    const extensions = useAudio ? ["mp3", "m4b", "m4a", "mp4"] : ["srt", "txt"];
    const result = await open({
      filters: [{ name: useAudio ? t("音频", "Audio") : t("字幕", "Subtitles"), extensions }],
    });
    if (!result) return;
    if (useAudio) audioFile = result;
    else subtitleFile = result;
  }

  async function start() {
    let forceRestart = false;
    if (transcriptMismatch) {
      const savedName = transcript?.audioName ?? t("另一份音频", "another audio file");
      const confirmed = await ask(
        t(
          `当前已保存的转写进度属于「${savedName}」（或文件大小已变化）。继续使用新选择的音频将会从头重新转写并覆盖旧进度，是否继续？`,
          `Saved transcription progress belongs to "${savedName}" (or the file changed). Starting with the selected audio will restart from 0:00 and replace the saved progress. Continue?`,
        ),
        {
          title: t("音频文件不一致", "Different audio selected"),
          kind: "warning",
          okLabel: t("重新转写", "Restart"),
          cancelLabel: t("取消", "Cancel"),
        },
      );
      if (!confirmed) return;
      forceRestart = true;
    } else if (matchData && !matchData.partial && characterCount > 0) {
      const existingPct =
        (matchData.matches.reduce((sum, m) => sum + m.length, 0) / characterCount) * 100;
      if (existingPct >= 20 && !resumable) {
        const confirmed = await ask(
          t(
            `当前书籍已有 ${existingPct.toFixed(1)}% 的完整匹配结果。重新匹配将在完成后覆盖它（原结果会自动备份为 sasayaki_match.prev.json），是否继续？`,
            `This book already has a ${existingPct.toFixed(1)}% match. Running matching again will replace it once complete (the previous match is automatically backed up to sasayaki_match.prev.json). Continue?`,
          ),
          {
            title: t("覆盖现有匹配？", "Replace existing match?"),
            kind: "warning",
            okLabel: t("继续", "Continue"),
            cancelLabel: t("取消", "Cancel"),
          },
        );
        if (!confirmed) return;
      }
    }

    isMatching = true;
    matchError = "";
    const onProgress = new Channel<Progress>((message) => (progress = message));
    try {
      if (useAudio)
        await invoke("sasayaki_transcribe", {
          id: bookId,
          path: file,
          performance: sasayakiConfig.sasayakiTranscriptionPerformance,
          forceRestart,
          engine: engineChoice,
          onProgress,
        });
      else await invoke("sasayaki_match", { id: bookId, path: file });
      onMatched();
    } catch (e) {
      matchError = String(e);
    } finally {
      isMatching = false;
      progress = null;
    }
    await reload();
  }

  function pause() {
    if (isMatching && useAudio) invoke("sasayaki_pause_transcription");
  }

  async function clearTranscript() {
    if (
      !(await ask(
        t("仅清除当前引擎的转写数据，保留匹配结果。", "Only clears transcription data for the selected engine; match is kept."),
        {
          title: t("清除转写？", "Clear transcription?"),
          kind: "warning",
          okLabel: t("清除", "Clear"),
          cancelLabel: t("取消", "Cancel"),
        },
      ))
    )
      return;
    await invoke("sasayaki_clear_transcript", { id: bookId, engine: engineChoice });
    transcript = null;
    matchError = "";
  }

  function progressLabel(progress: Progress | null): string {
    switch (progress?.state) {
      case "downloading":
        return `${isVerdandi ? t("正在下载 Verdandi 英语模型…", "Downloading Verdandi English model…") : t("正在下载模型…", "Downloading model…")} ${Math.floor(progress.fraction * 100)}%`;
      case "transcribing":
        return `${t("正在转写", "Transcribing")} ${timeString(progress.through)} / ${timeString(progress.duration)}`;
      case "rechecking":
        return `${isVerdandi ? t("正在精修声学缺漏", "Refining acoustic gaps") : t("正在复查缺漏", "Rechecking gaps")} ${progress.done} / ${progress.total}`;
      case "aligning":
        return t("正在对齐…", "Aligning…");
      default:
        return t("正在匹配…", "Matching…");
    }
  }

  function timeString(seconds: number): string {
    const total = Math.round(seconds);
    const minutes = String(Math.floor((total % 3600) / 60)).padStart(2, "0");
    return `${Math.floor(total / 3600)}:${minutes}:${String(total % 60).padStart(2, "0")}`;
  }

  function coverage(data: SasayakiMatchData): string {
    const matched = data.matches.reduce((sum, match) => sum + match.length, 0);
    return `${matched}/${characterCount} (${((matched / characterCount) * 100).toFixed(1)}%)`;
  }

  function fileName(path: string): string {
    return path.split(/[\\/]/).pop() ?? path;
  }

  function engineSummary(): string {
    if (statusInfo.resolvedEngine === "verdandi") {
      const isa = statusInfo.isa ? ` · ${statusInfo.isa}` : "";
      return t(`Verdandi 英语引擎（ZipFA INT8${isa}）`, `Verdandi English Engine (ZipFA INT8${isa})`);
    }
    return t("Nakuru 日语引擎", "Nakuru Japanese Engine");
  }
</script>

<dialog class="modal" bind:this={dialog} onclose={pause}>
  <div class="modal-box">
    <h3 class="mb-4 text-base font-semibold">{t("匹配", "Match")}</h3>
    <div class="flex flex-col gap-4">
      <div class="join w-full">
        <button
          class="btn join-item btn-sm flex-1 {useAudio ? '' : 'btn-active'}"
          disabled={isMatching}
          onclick={() => (useAudio = false)}
        >
          {t("字幕", "Subtitles")}
        </button>
        <button
          class="btn join-item btn-sm flex-1 {useAudio ? 'btn-active' : ''}"
          disabled={(!canTranscribe && engineChoice === "nakuru") || isMatching}
          onclick={() => (useAudio = true)}
        >
          {t("转写", "Transcription")}
        </button>
      </div>

      {#if isWindows && useAudio}
        <div class="flex flex-col gap-1.5">
          <div class="flex items-center justify-between gap-3">
            <span class="text-sm">{t("引擎", "Engine")}</span>
            <div class="join">
              {#each [["auto", t("自动", "Auto")], ["nakuru", t("日语", "JA")], ["verdandi", t("英语", "EN")]] as const as [val, label] (val)}
                <button
                  class="btn join-item btn-sm {engineChoice === val ? 'btn-active' : ''}"
                  disabled={isMatching}
                  onclick={() => selectEngine(val)}
                >
                  {label}
                </button>
              {/each}
            </div>
          </div>
          <span class="text-xs text-base-content/60">
            {t("当前使用：", "Active: ")}{engineSummary()}
          </span>
        </div>
      {/if}

      {#if statusInfo.status === "unsupportedCpu"}
        <span class="text-sm text-base-content/60">
          {t("Nakuru 日语转写需要支持 AVX2 和 FMA 的处理器；英语书籍可切换至 Verdandi 引擎。", "Nakuru Japanese transcription requires AVX2 and FMA; English books can use Verdandi.")}
        </span>
      {/if}

      {#if isWindows && useAudio && canTranscribe}
        <div class="flex items-center justify-between gap-3">
          <span class="text-sm">{t("性能", "Performance")}</span>
          <div class="join">
            {#each ["Low", "Balanced", "Maximum"] as label, index (label)}
              <button
                class="btn join-item btn-sm {sasayakiConfig.sasayakiTranscriptionPerformance === index ? 'btn-active' : ''}"
                disabled={isMatching}
                onclick={() => {
                  sasayakiConfig.sasayakiTranscriptionPerformance = index;
                  saveSasayakiConfig();
                }}
              >
                {uiLabel(label)}
              </button>
            {/each}
          </div>
        </div>
      {/if}

      <div class="flex items-center justify-between gap-3">
        <span class="min-w-0 truncate text-sm">{file ? fileName(file) : t("未选择文件", "No file selected")}</span>
        <button class="btn btn-outline btn-sm" onclick={pickFile} disabled={isMatching}>{t("打开", "Open")}</button>
      </div>

      {#if transcriptMismatch}
        <span class="text-xs text-warning">
          {t(
            `已保存的转写进度来自「${transcript?.audioName ?? "其他音频"}」；当前所选文件不同，开始匹配将从头转写。`,
            `Saved transcription progress is from "${transcript?.audioName ?? "another file"}"; starting with this file will transcribe from scratch.`,
          )}
        </span>
      {/if}

      {#if isMatching}
        <div class="flex items-center gap-3">
          <span class="loading loading-spinner loading-sm"></span>
          <div class="flex flex-col">
            <span class="text-sm tabular-nums">{progressLabel(progress)}</span>
            {#if (progress?.state === "transcribing" || progress?.state === "rechecking") && progress.remaining !== null}
              <span class="text-xs text-base-content/60">
                {progress.remaining < 60
                  ? t("剩余不足 1 分钟", "less than 1 min left")
                  : t(`约剩 ${Math.ceil(progress.remaining / 60)} 分钟`, `about ${Math.ceil(progress.remaining / 60)} min left`)}
              </span>
            {/if}
          </div>
        </div>
        {#if useAudio}
          <button class="btn btn-sm" onclick={pause}>{t("暂停", "Pause")}</button>
        {/if}
      {:else}
        <button class="btn btn-neutral btn-sm" onclick={start} disabled={!file || (useAudio && !canTranscribe)}>
          {resumable ? t("继续", "Resume") : t("匹配", "Match")}
        </button>
      {/if}

      {#if matchError}
        <span class="min-w-0 select-text text-sm wrap-anywhere text-error">{uiError(matchError)}</span>
      {/if}

      {#if matchData || transcript}
        <div class="flex flex-col gap-2 border-t border-base-300 pt-3">
          <span class="text-xs text-base-content/60">{t("当前匹配", "Current Match")}</span>
          {#if matchData && characterCount > 0}
            <div class="flex items-center justify-between gap-2 text-sm">
              <span>{t("覆盖率", "Coverage")}</span>
              <span class="font-semibold tabular-nums">{coverage(matchData)}</span>
            </div>
          {/if}
          {#if transcript && transcript.duration > 0}
            <div class="flex items-center justify-between gap-2 text-sm">
              <span>{t("已转写", "Transcribed")}</span>
              <span class="font-semibold tabular-nums">
                {timeString(transcript.through)} / {timeString(transcript.duration)}
              </span>
            </div>
          {/if}
          {#if transcript}
            <button class="btn btn-ghost btn-sm text-error" onclick={clearTranscript} disabled={isMatching}>
              {t("清除转写", "Clear Transcription")}
            </button>
          {/if}
        </div>
      {/if}
    </div>
    <div class="modal-action">
      <form method="dialog">
        <button class="btn btn-sm">{t("完成", "Done")}</button>
      </form>
    </div>
  </div>
  <form method="dialog" class="modal-backdrop">
    <button>{t("关闭", "close")}</button>
  </form>
</dialog>
