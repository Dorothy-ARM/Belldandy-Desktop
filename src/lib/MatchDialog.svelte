<script lang="ts">
  import { uiError } from "./uiError";
  import { t, uiLabel } from "./i18n.svelte";
  import { Channel, invoke } from "@tauri-apps/api/core";
  import { ask, open } from "@tauri-apps/plugin-dialog";
  import { isWindows } from "./platform";
  import { sasayakiConfig, saveSasayakiConfig } from "./sasayakiConfig.svelte";
  import type { BookInfo, SasayakiMatchData, SasayakiPlayback } from "./types";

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
  };

  let { onMatched }: { onMatched: () => void } = $props();

  let dialog = $state<HTMLDialogElement>();
  let bookId = $state("");
  let transcriberStatus = $state("");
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

  const canTranscribe = $derived(transcriberStatus === "available");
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
    const hasTranscript = transcript !== null && transcript.through > 0;
    const seq = ++audioMatchSeq;
    if (!id || !path || !hasTranscript) {
      audioMatchesTranscript = false;
      return;
    }
    invoke<boolean>("sasayaki_transcript_matches_audio", { id, path })
      .then((matched) => {
        if (seq === audioMatchSeq) audioMatchesTranscript = matched;
      })
      .catch(() => {
        if (seq === audioMatchSeq) audioMatchesTranscript = false;
      });
  });

  export async function show(id: string) {
    bookId = id;
    if (!isMatching) {
      useAudio = false;
      subtitleFile = null;
      matchError = "";
    }
    transcriberStatus = await invoke<string>("sasayaki_transcriber_status");
    await reload();
    if (canTranscribe && !isMatching) {
      const playback = await invoke<SasayakiPlayback | null>("sasayaki_load_playback", { id });
      audioFile = transcript?.audioPath ?? playback?.audioPath ?? null;
    }
    dialog?.showModal();
  }

  async function reload() {
    [matchData, transcript, characterCount] = await Promise.all([
      invoke<SasayakiMatchData | null>("sasayaki_load_match", { id: bookId }),
      canTranscribe ? invoke<Transcript | null>("sasayaki_load_transcript", { id: bookId }) : null,
      invoke<BookInfo>("load_book_info", { id: bookId }).then((info) => info.characterCount),
    ]);
  }

  async function pickFile() {
    const extensions = useAudio ? ["mp3", "m4b", "m4a", "mp4"] : ["srt", "txt"];
    const result = await open({ filters: [{ name: useAudio ? t("音频", "Audio") : t("字幕", "Subtitles"), extensions }] });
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
      !(await ask(t("仅清除转写数据，保留匹配结果。", "Only clears transcription data, match is kept."), {
        title: t("清除转写？", "Clear transcription?"),
        kind: "warning",
        okLabel: t("清除", "Clear"),
        cancelLabel: t("取消", "Cancel"),
      }))
    )
      return;
    await invoke("sasayaki_clear_transcript", { id: bookId });
    transcript = null;
    matchError = "";
  }

  function progressLabel(progress: Progress | null): string {
    switch (progress?.state) {
      case "downloading":
        return `${t("正在下载模型…", "Downloading model…")} ${Math.floor(progress.fraction * 100)}%`;
      case "transcribing":
        return `${t("正在转写", "Transcribing")} ${timeString(progress.through)} / ${timeString(progress.duration)}`;
      case "rechecking":
        return `${t("正在复查缺漏", "Rechecking gaps")} ${progress.done} / ${progress.total}`;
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
          disabled={!canTranscribe || isMatching}
          onclick={() => (useAudio = true)}
        >
          {t("转写", "Transcription")}
        </button>
      </div>

      {#if transcriberStatus === "unsupportedCpu"}
        <span class="text-sm text-base-content/60">{t("转写需要支持 AVX2 和 FMA 的处理器。", "Transcription requires a CPU with AVX2 and FMA.")}</span>
      {/if}

      {#if isWindows && useAudio}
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
                {progress.remaining < 60 ? t("剩余不足 1 分钟", "less than 1 min left") : t(`约剩 ${Math.ceil(progress.remaining / 60)} 分钟`, `about ${Math.ceil(progress.remaining / 60)} min left`)}
              </span>
            {/if}
          </div>
        </div>
        {#if useAudio}
          <button class="btn btn-sm" onclick={pause}>{t("暂停", "Pause")}</button>
        {/if}
      {:else}
        <button class="btn btn-neutral btn-sm" onclick={start} disabled={!file}>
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
