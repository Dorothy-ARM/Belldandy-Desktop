<script module lang="ts">
  import type { ProfileId } from "./profile.svelte";
  import type { MineContent } from "./types";

  export type AudioOption = { name: string; url: string };

  export type AdvancedMineRequest = {
    profile: ProfileId;
    content: MineContent;
    audioOptions: AudioOption[];
    sentence: string;
    prevSentences: string[];
    nextSentences: string[];
    clozeOffset: number | null;
    documentTitle: string | null;
    bookId: string | null;
    sasayakiCue: string | null;
    sasayakiCueText: string | null;
    sasayakiCueOffset: number | null;
    sasayakiAudioFormat?: string;
    slotIndex: number;
    onComplete?: (success: boolean) => void;
  };
</script>

<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import {
    AlertTriangle,
    ArrowLeft,
    ArrowRight,
    Check,
    Headphones,
    Loader2,
    RotateCcw,
    Sparkles,
    Volume2,
    X,
  } from "@lucide/svelte";
  import { onDestroy } from "svelte";
  import { ankiQueue } from "./ankiQueue";
  import { dictConfig } from "./dictConfig.svelte";
  import { t } from "./i18n.svelte";
  import type { AnkiCardFormat, AnkiSettings } from "./types";

  const advancedMineOwner = {};

  let dialog = $state<HTMLDialogElement>();
  let req = $state<AdvancedMineRequest | null>(null);
  let ankiSettings = $state<AnkiSettings | null>(null);

  let slotIndex = $state(0);
  let prevCount = $state(0);
  let nextCount = $state(0);
  let expression = $state("");
  let reading = $state("");
  let initialExpression = "";
  let initialReading = "";
  let initialSelectionText = "";
  let initialMiscInfo = "";
  let sentenceText = $state("");
  let manualBaseSentence = $state<string | null>(null);
  let sentenceManuallyEdited = $state(false);
  let shortSentence = $state("");
  let selectionText = $state("");
  let hint = $state("");
  let miscInfo = $state("");
  let tags = $state("");
  let selectedAudioUrl = $state("");
  let cardType = $state<"wordSentence" | "sentence" | "audio" | "default">("wordSentence");
  let cardTypeEdited = $state(false);
  let submitting = $state(false);
  let errorMsg = $state("");
  let previewAudio: HTMLAudioElement | null = null;
  let openSeq = 0;

  function escapeHtml(text: string): string {
    return text
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function joinContext(
    profile: ProfileId,
    prevs: string[],
    base: string,
    nexts: string[],
  ): { text: string; prefixLen: number } {
    const sep = profile === "en" ? " " : "";
    const left = prevs.filter((s) => s.trim()).join(sep);
    const right = nexts.filter((s) => s.trim()).join(sep);
    const prefix = left ? left + (base ? sep : "") : "";
    const suffix = right ? (base || left ? sep : "") + right : "";
    return { text: `${prefix}${base}${suffix}`, prefixLen: prefix.length };
  }

  const effectiveFormats = $derived.by<AnkiCardFormat[]>(() => {
    if (!ankiSettings || !req) return [];
    const useHachidori = req.profile === "ja" && dictConfig.useHachidori;
    return (useHachidori ? ankiSettings.hachidoriCardFormats : ankiSettings.cardFormats) ?? [];
  });

  const selectedFormat = $derived(effectiveFormats[slotIndex] ?? effectiveFormats[0] ?? null);

  function inferCardType(fmt: AnkiCardFormat | null | undefined): "wordSentence" | "sentence" | "audio" | "default" {
    const fm = fmt?.fieldMappings ?? {};
    if (fm.IsWordAndSentenceCard) return "wordSentence";
    if (fm.IsSentenceCard) return "sentence";
    if (fm.IsAudioCard) return "audio";
    return "default";
  }

  const computedContext = $derived.by(() => {
    if (!req) return { text: "", clozeOffset: null as number | null };
    const prevSlice = prevCount > 0 ? req.prevSentences.slice(req.prevSentences.length - prevCount) : [];
    const nextSlice = nextCount > 0 ? req.nextSentences.slice(0, nextCount) : [];
    const { text, prefixLen } = joinContext(req.profile, prevSlice, req.sentence, nextSlice);
    const offset = req.clozeOffset !== null ? req.clozeOffset + prefixLen : null;
    return { text, clozeOffset: offset };
  });

  const activeSentence = $derived(sentenceManuallyEdited ? sentenceText : computedContext.text);
  const activeClozeOffset = $derived(sentenceManuallyEdited ? null : computedContext.clozeOffset);

  const previewParts = $derived.by(() => {
    const full = activeSentence;
    const matched = req?.content.matched || expression;
    if (!full || !matched) return { prefix: full, body: "", suffix: "" };
    let idx = -1;
    if (
      activeClozeOffset !== null &&
      activeClozeOffset >= 0 &&
      full.slice(activeClozeOffset, activeClozeOffset + matched.length) === matched
    ) {
      idx = activeClozeOffset;
    } else {
      idx = full.indexOf(matched);
    }
    if (idx < 0) return { prefix: full, body: "", suffix: "" };
    return {
      prefix: full.slice(0, idx),
      body: full.slice(idx, idx + matched.length),
      suffix: full.slice(idx + matched.length),
    };
  });

  const formatHasField = (name: string) => {
    const modelName = selectedFormat?.selectedNoteType;
    if (!modelName) return false;
    const noteType = ankiSettings?.availableNoteTypes?.find((n) => n.name === modelName);
    return noteType ? noteType.fields.includes(name) : true;
  };

  const formatMappingValues = $derived(Object.values(selectedFormat?.fieldMappings ?? {}));
  const hasSasayakiSentenceMapping = $derived(
    formatMappingValues.some((v) => v.includes("{sasayaki-audio}")),
  );
  const hasSasayakiCueMapping = $derived(
    formatMappingValues.some((v) => v.includes("{sasayaki-cue-audio}")),
  );
  const hasAnySasayakiAudio = $derived(
    Boolean(req?.sasayakiCue) && (hasSasayakiSentenceMapping || hasSasayakiCueMapping),
  );

  onDestroy(() => {
    if (previewAudio) {
      previewAudio.pause();
      previewAudio = null;
    }
    openSeq++;
    const pending = req?.onComplete;
    req = null;
    pending?.(false);
  });

  export async function open(request: AdvancedMineRequest) {
    if (submitting) {
      request.onComplete?.(false);
      return;
    }
    if (req) {
      const staleCb = req.onComplete;
      req = null;
      staleCb?.(false);
    }
    const seq = ++openSeq;
    req = request;
    slotIndex = request.slotIndex || 0;
    prevCount = 0;
    nextCount = 0;
    expression = request.content.expression || "";
    const ipaReadings = (() => {
      if (request.profile !== "en") return request.content.reading || "";
      try {
        const pitches = JSON.parse(request.content.pitches || "[]") as { transcriptions?: string[] }[];
        const list = [
          ...new Set(pitches.flatMap((p) => p.transcriptions || []).map((s) => s.trim()).filter(Boolean)),
        ];
        return list.join(", ") || request.content.reading || "";
      } catch {
        return request.content.reading || "";
      }
    })();
    reading = ipaReadings;
    initialExpression = expression;
    initialReading = reading;
    sentenceText = request.sentence || "";
    manualBaseSentence = null;
    sentenceManuallyEdited = false;
    shortSentence = "";
    selectionText = request.content.popupSelectionText || "";
    initialSelectionText = selectionText;
    hint = "";
    miscInfo = request.documentTitle || "";
    initialMiscInfo = miscInfo;
    selectedAudioUrl = request.content.audio || request.audioOptions[0]?.url || "";
    cardType = "default";
    cardTypeEdited = false;
    errorMsg = "";
    submitting = false;

    try {
      const cfg = await invoke<AnkiSettings>("anki_get_settings", { profile: request.profile });
      if (seq !== openSeq) return;
      ankiSettings = cfg;
      const fmts =
        request.profile === "ja" && dictConfig.useHachidori
          ? cfg.hachidoriCardFormats
          : cfg.cardFormats;
      const safeIndex = slotIndex < fmts.length ? slotIndex : 0;
      slotIndex = safeIndex;
      const fmt = fmts[safeIndex] ?? fmts[0];
      tags = fmt?.tags ?? "belldandy";
      cardType = inferCardType(fmt);
    } catch {
      if (seq !== openSeq) return;
      ankiSettings = null;
      tags = "belldandy";
      cardType = "default";
    }

    if (seq !== openSeq) return;
    dialog?.showModal();
  }

  function currentContextSlices(pCount = prevCount, nCount = nextCount) {
    if (!req) return { prevSlice: [] as string[], nextSlice: [] as string[] };
    const prevSlice = pCount > 0 ? req.prevSentences.slice(req.prevSentences.length - pCount) : [];
    const nextSlice = nCount > 0 ? req.nextSentences.slice(0, nCount) : [];
    return { prevSlice, nextSlice };
  }

  function handleSentenceInput(value: string) {
    sentenceManuallyEdited = true;
    sentenceText = value;
    if (!req) {
      manualBaseSentence = value;
      return;
    }
    const sep = req.profile === "en" ? " " : "";
    const { prevSlice, nextSlice } = currentContextSlices();
    const left = prevSlice.filter((s) => s.trim()).join(sep);
    const right = nextSlice.filter((s) => s.trim()).join(sep);
    const prefix = left ? `${left}${sep}` : "";
    const suffix = right ? `${sep}${right}` : "";
    if (
      (!prefix || value.startsWith(prefix)) &&
      (!suffix || value.endsWith(suffix)) &&
      value.length >= prefix.length + suffix.length
    ) {
      manualBaseSentence = value.slice(prefix.length, value.length - suffix.length);
    } else if (!left && !right) {
      manualBaseSentence = value;
    } else {
      manualBaseSentence = null;
    }
  }

  function adjustPrev(delta: number) {
    if (!req) return;
    const next = Math.max(0, Math.min(req.prevSentences.length, prevCount + delta));
    if (next === prevCount) return;
    const sep = req.profile === "en" ? " " : "";
    if (sentenceManuallyEdited) {
      if (manualBaseSentence !== null) {
        const { prevSlice, nextSlice } = currentContextSlices(next, nextCount);
        prevCount = next;
        sentenceText = joinContext(req.profile, prevSlice, manualBaseSentence, nextSlice).text;
        return;
      }
      if (delta > 0) {
        const added = req.prevSentences[req.prevSentences.length - next]?.trim();
        if (added) {
          sentenceText = sentenceText ? `${added}${sep}${sentenceText}` : added;
        }
        prevCount = next;
        return;
      }
      const removed = req.prevSentences[req.prevSentences.length - prevCount]?.trim();
      if (removed) {
        if (sentenceText.startsWith(`${removed}${sep}`)) {
          sentenceText = sentenceText.slice(removed.length + sep.length);
        } else if (sentenceText.startsWith(removed)) {
          sentenceText = sentenceText.slice(removed.length);
        }
      }
      prevCount = next;
      return;
    }
    prevCount = next;
    sentenceText = computedContext.text;
  }

  function adjustNext(delta: number) {
    if (!req) return;
    const next = Math.max(0, Math.min(req.nextSentences.length, nextCount + delta));
    if (next === nextCount) return;
    const sep = req.profile === "en" ? " " : "";
    if (sentenceManuallyEdited) {
      if (manualBaseSentence !== null) {
        const { prevSlice, nextSlice } = currentContextSlices(prevCount, next);
        nextCount = next;
        sentenceText = joinContext(req.profile, prevSlice, manualBaseSentence, nextSlice).text;
        return;
      }
      if (delta > 0) {
        const added = req.nextSentences[next - 1]?.trim();
        if (added) {
          sentenceText = sentenceText ? `${sentenceText}${sep}${added}` : added;
        }
        nextCount = next;
        return;
      }
      const removed = req.nextSentences[nextCount - 1]?.trim();
      if (removed) {
        if (sentenceText.endsWith(`${sep}${removed}`)) {
          sentenceText = sentenceText.slice(0, sentenceText.length - removed.length - sep.length);
        } else if (sentenceText.endsWith(removed)) {
          sentenceText = sentenceText.slice(0, sentenceText.length - removed.length);
        }
      }
      nextCount = next;
      return;
    }
    nextCount = next;
    sentenceText = computedContext.text;
  }

  function resetSentenceToAuto() {
    sentenceManuallyEdited = false;
    manualBaseSentence = null;
    sentenceText = computedContext.text;
  }

  function playSelectedAudio() {
    if (!selectedAudioUrl) return;
    if (previewAudio) {
      previewAudio.pause();
      previewAudio = null;
    }
    previewAudio = new Audio(selectedAudioUrl);
    previewAudio.volume = Math.max(0, Math.min(1, ankiSettings?.audioVolume ?? 1));
    previewAudio.play().catch(() => {});
  }

  function close(success = false, force = false) {
    if (submitting && !force) return;
    if (previewAudio) {
      previewAudio.pause();
      previewAudio = null;
    }
    openSeq++;
    const cb = req?.onComplete;
    dialog?.close();
    req = null;
    cb?.(success);
  }

  async function submit() {
    if (!req || submitting) return;
    const currentReq = req;
    const currentSeq = openSeq;
    submitting = true;
    errorMsg = "";
    try {
      const fm = selectedFormat?.fieldMappings ?? {};
      const fieldOverrides: Record<string, string> = {};
      const exprEdited = expression !== initialExpression;
      const readingEdited = reading !== initialReading;
      const selectionEdited = selectionText !== initialSelectionText;
      const miscEdited = miscInfo !== initialMiscInfo;

      // Only override Expression/ExpressionReading when explicitly edited, so compound
      // templates such as "{expression} ({reading})" continue working intact.
      if (exprEdited && formatHasField("Expression")) {
        const exprMap = fm.Expression ?? "";
        if (!exprMap || exprMap === "{expression}") {
          fieldOverrides.Expression = escapeHtml(expression);
        }
      }
      if (readingEdited && formatHasField("ExpressionReading")) {
        fieldOverrides.ExpressionReading = escapeHtml(reading);
      }
      if (selectionEdited && selectionText.trim() && formatHasField("SelectionText")) {
        const selMap = fm.SelectionText ?? "";
        if (!selMap.includes("{popup-selection-text}")) {
          fieldOverrides.SelectionText = selectionText;
        }
      }
      if (formatHasField("Hint") && hint.trim()) {
        fieldOverrides.Hint = escapeHtml(hint.trim());
      }
      if (miscEdited && formatHasField("MiscInfo")) {
        const miscMap = fm.MiscInfo ?? "";
        if (!miscMap || miscMap === "{document-title}") {
          fieldOverrides.MiscInfo = escapeHtml(miscInfo);
        }
      }
      if (currentReq.profile === "en" && formatHasField("ShortSentence") && shortSentence.trim()) {
        fieldOverrides.ShortSentence = escapeHtml(shortSentence.trim());
      }
      if (cardTypeEdited) {
        if (formatHasField("IsWordAndSentenceCard")) {
          fieldOverrides.IsWordAndSentenceCard = cardType === "wordSentence" ? "X" : "";
        }
        if (formatHasField("IsSentenceCard")) {
          fieldOverrides.IsSentenceCard = cardType === "sentence" ? "X" : "";
        }
        if (formatHasField("IsAudioCard")) {
          fieldOverrides.IsAudioCard = cardType === "audio" ? "X" : "";
        }
      }

      const content: MineContent = {
        ...currentReq.content,
        expression,
        reading: currentReq.profile === "ja" ? reading : currentReq.content.reading || reading,
        audio: selectedAudioUrl,
        popupSelectionText: selectionText,
        slotIndex: String(slotIndex),
      };
      if (exprEdited || readingEdited) {
        content.furigana = "";
        content.furiganaPlain = "";
      }
      if (selectionEdited && !selectionText.trim()) {
        content.selectedSense = "";
      }

      // Freeze the complete submission payload synchronously before entering ankiQueue
      const frozenContext = {
        profile: currentReq.profile,
        sentence: activeSentence,
        clozeOffset: activeClozeOffset,
        documentTitle: miscInfo || null,
        bookId: currentReq.bookId,
        sasayakiCue: currentReq.sasayakiCue,
        sasayakiCueText: currentReq.sasayakiCueText,
        sasayakiCueOffset: currentReq.sasayakiCueOffset,
        sasayakiAudioFormat: currentReq.sasayakiAudioFormat ?? "mp3",
        fieldOverrides,
        tagsOverride: tags,
      };
      const frozenSlotIndex = slotIndex;

      const ok = await ankiQueue.enqueue(
        advancedMineOwner,
        () =>
          invoke<boolean>("anki_mine", {
            content,
            context: frozenContext,
            slotIndex: frozenSlotIndex,
          }),
        true,
      );
      if (currentSeq !== openSeq) return;
      if (!ok) {
        errorMsg = t(
          "写入 Anki 失败（请检查是否重复或 AnkiConnect 连接）",
          "Failed to add note (check duplicates or AnkiConnect)",
        );
        return;
      }
      submitting = false;
      close(true, true);
    } catch (err) {
      if (currentSeq === openSeq) {
        errorMsg = String(err);
      }
    } finally {
      if (currentSeq === openSeq) {
        submitting = false;
      }
    }
  }
</script>

<dialog
  class="modal"
  bind:this={dialog}
  oncancel={(e) => {
    e.preventDefault();
    if (!submitting) close(false);
  }}
>
  {#if req}
    <div class="modal-box flex max-h-[90vh] max-w-2xl flex-col gap-4 overflow-hidden p-5">
      <div class="flex items-center justify-between gap-2 border-b border-base-300 pb-3">
        <div class="flex items-center gap-2">
          <Sparkles class="size-4 text-primary" />
          <h3 class="text-base font-semibold">{t("高级制卡", "Advanced Card Creator")}</h3>
          {#if selectedFormat}
            <span class="badge badge-sm badge-ghost">
              {selectedFormat.selectedDeck} · {selectedFormat.selectedNoteType}
            </span>
          {/if}
        </div>
        <button
          class="btn btn-ghost btn-sm btn-square"
          disabled={submitting}
          title={t("关闭", "Close")}
          onclick={() => close(false)}
        >
          <X class="size-4" />
        </button>
      </div>

      <div class="flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto pr-1">
        {#if effectiveFormats.length > 1}
          <div class="flex items-center gap-2">
            <span class="text-xs text-base-content/60">{t("制卡模板", "Format")}</span>
            <div class="join">
              {#each effectiveFormats as fmt, idx (fmt.id)}
                <button
                  class="btn join-item btn-xs {slotIndex === idx ? 'btn-active' : 'btn-ghost'}"
                  disabled={submitting}
                  onclick={() => {
                    slotIndex = idx;
                    tags = fmt.tags;
                    cardType = inferCardType(fmt);
                    cardTypeEdited = false;
                  }}
                >
                  {fmt.name}
                </button>
              {/each}
            </div>
          </div>
        {/if}

        <div class="grid grid-cols-2 gap-3">
          <label class="flex flex-col gap-1">
            <span class="text-xs font-medium text-base-content/70">{t("词头 (Expression)", "Expression")}</span>
            <input class="input input-sm w-full" bind:value={expression} />
          </label>
          <label class="flex flex-col gap-1">
            <span class="text-xs font-medium text-base-content/70">
              {req.profile === "en" ? t("音标 (IPA)", "IPA Reading") : t("读音 (Reading)", "Reading")}
            </span>
            <input class="input input-sm w-full" bind:value={reading} />
          </label>
        </div>

        <div class="flex flex-col gap-2 rounded-lg border border-base-300 bg-base-200/40 p-3">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span class="text-xs font-medium text-base-content/75">
              {t("上下文例句（支持扩展前后句）", "Context Sentence")}
            </span>
            <div class="flex flex-wrap items-center gap-1.5">
              {#if req.bookId !== null || req.prevSentences.length > 0 || req.nextSentences.length > 0}
                <div class="join">
                  <button
                    class="btn join-item btn-xs btn-outline"
                    disabled={prevCount >= req.prevSentences.length}
                    title={req.prevSentences.length === 0
                      ? t("已到本节开头，无前一句可加", "At start of section")
                      : t("向上扩展前一句", "Prepend previous sentence")}
                    onclick={() => adjustPrev(1)}
                  >
                    <ArrowLeft class="size-3" />
                    {t("加前一句", "+ Prev")}
                  </button>
                  {#if prevCount > 0}
                    <button
                      class="btn join-item btn-xs btn-ghost"
                      title={t("移除前一句", "Remove prev")}
                      onclick={() => adjustPrev(-1)}
                    >
                      -{prevCount}
                    </button>
                  {/if}
                </div>
                <div class="join">
                  <button
                    class="btn join-item btn-xs btn-outline"
                    disabled={nextCount >= req.nextSentences.length}
                    title={req.nextSentences.length === 0
                      ? t("已到本节末尾，无后一句可加", "At end of section")
                      : t("向下扩展后一句", "Append next sentence")}
                    onclick={() => adjustNext(1)}
                  >
                    {t("加后一句", "+ Next")}
                    <ArrowRight class="size-3" />
                  </button>
                  {#if nextCount > 0}
                    <button
                      class="btn join-item btn-xs btn-ghost"
                      title={t("移除后一句", "Remove next")}
                      onclick={() => adjustNext(-1)}
                    >
                      -{nextCount}
                    </button>
                  {/if}
                </div>
              {/if}
              {#if sentenceManuallyEdited}
                <button
                  class="btn btn-ghost btn-xs gap-1 text-base-content/60"
                  title={t("恢复自动拼接原句", "Reset to auto context")}
                  onclick={resetSentenceToAuto}
                >
                  <RotateCcw class="size-3" />
                  {t("还原", "Reset")}
                </button>
              {/if}
            </div>
          </div>

          {#if activeSentence}
            <div class="rounded bg-base-100 px-3 py-2 text-sm leading-relaxed select-text">
              {previewParts.prefix}<strong class="text-primary">{previewParts.body}</strong>{previewParts.suffix}
            </div>
          {/if}

          <textarea
            class="textarea textarea-sm w-full leading-relaxed"
            rows="3"
            placeholder={t("输入或编辑例句…", "Edit sentence…")}
            value={activeSentence}
            oninput={(e) => handleSentenceInput(e.currentTarget.value)}
          ></textarea>

          {#if req.sasayakiCue && hasSasayakiSentenceMapping}
            <div class="flex items-center gap-1.5 text-[11px] text-success">
              <Headphones class="size-3.5 shrink-0" />
              <span>
                {prevCount > 0 || nextCount > 0
                  ? t("已关联有声书：将按扩展后的前后句范围截取完整句音", "Audiobook linked: sentence audio expands to cover added context sentences")
                  : t("已关联有声书：将自动附带原声例句音频", "Audiobook linked: original sentence audio will be attached")}
              </span>
            </div>
          {:else if req.sasayakiCue && hasSasayakiCueMapping}
            <div class="flex items-center gap-1.5 text-[11px] text-info">
              <Headphones class="size-3.5 shrink-0" />
              <span>
                {t("当前模板使用单句 cue 音频（{sasayaki-cue-audio}），如需联动前后句音频请映射 {sasayaki-audio}", "Template maps single cue audio ({sasayaki-cue-audio}); map {sasayaki-audio} to expand with context")}
              </span>
            </div>
          {/if}
        </div>

        {#if req.profile === "en" && formatHasField("ShortSentence")}
          <label class="flex flex-col gap-1">
            <span class="text-xs font-medium text-base-content/70">
              {t("精简短句 (ShortSentence，留空则自动截取)", "Short Sentence (leave empty for auto extract)")}
            </span>
            <input
              class="input input-sm w-full"
              bind:value={shortSentence}
              placeholder={t("长难句可选填精简片段…", "Optional concise excerpt…")}
            />
          </label>
        {/if}

        {#if req.audioOptions.length > 0}
          <div class="flex flex-col gap-1">
            <span class="text-xs font-medium text-base-content/70">{t("单词发音音源", "Word Audio Source")}</span>
            <div class="flex items-center gap-2">
              <select class="select select-sm min-w-0 flex-1" bind:value={selectedAudioUrl}>
                <option value="">{t("不附带单词发音", "No word audio")}</option>
                {#each req.audioOptions as opt, idx (opt.url + idx)}
                  <option value={opt.url}>{opt.name}</option>
                {/each}
              </select>
              <button
                class="btn btn-sm btn-square btn-ghost"
                disabled={!selectedAudioUrl}
                title={t("试听发音", "Preview audio")}
                onclick={playSelectedAudio}
              >
                <Volume2 class="size-4" />
              </button>
            </div>
          </div>
        {/if}

        <label class="flex flex-col gap-1">
          <div class="flex items-center justify-between">
            <span class="text-xs font-medium text-base-content/70">
              {t("精简释义 / 选中义项 (SelectionText)", "Selected Sense / Definition (SelectionText)")}
            </span>
            {#if selectionText}
              <button class="btn btn-ghost btn-xs text-base-content/60" onclick={() => (selectionText = "")}>
                {t("清空（改用回退/主释义）", "Clear (use fallback / main definition)")}
              </button>
            {/if}
          </div>
          <textarea
            class="textarea textarea-sm w-full font-mono text-xs"
            rows="2"
            bind:value={selectionText}
            placeholder={t("弹窗点击 1/2/3/4 义项或划词会自动带入；留空则使用配置的回退或主词典释义", "Auto-filled from picked sense or popup selection; leave empty for fallback/main definition")}
          ></textarea>
        </label>

        <div class="grid grid-cols-3 gap-3">
          <label class="flex flex-col gap-1">
            <span class="text-xs font-medium text-base-content/70">{t("提示 (Hint)", "Hint")}</span>
            <input class="input input-sm w-full" bind:value={hint} placeholder={t("可选笔记提示", "Optional hint")} />
          </label>
          <label class="flex flex-col gap-1">
            <span class="text-xs font-medium text-base-content/70">{t("出处 (MiscInfo)", "Source (MiscInfo)")}</span>
            <input class="input input-sm w-full" bind:value={miscInfo} />
          </label>
          <label class="flex flex-col gap-1">
            <span class="text-xs font-medium text-base-content/70">{t("标签 (Tags)", "Tags")}</span>
            <input class="input input-sm w-full" bind:value={tags} />
          </label>
        </div>

        {#if formatHasField("IsWordAndSentenceCard")}
          <div class="flex flex-col gap-1.5">
            <div class="flex items-center gap-2">
              <span class="text-xs text-base-content/60">{t("卡片类型", "Card Mode")}</span>
              <div class="join">
                {#each [
                  ["wordSentence", t("词+句卡", "Word + Sentence")],
                  ["sentence", t("纯句卡", "Sentence")],
                  ["audio", t("纯听卡", "Audio")],
                  ["default", t("单词卡", "Word Only")],
                ] as const as [mode, label] (mode)}
                  <button
                    class="btn join-item btn-xs {cardType === mode ? 'btn-active' : 'btn-ghost'}"
                    onclick={() => {
                      cardType = mode;
                      cardTypeEdited = true;
                    }}
                  >
                    {label}
                  </button>
                {/each}
              </div>
            </div>
            {#if cardType === "audio" && !selectedAudioUrl && !hasAnySasayakiAudio}
              <div class="flex items-center gap-1.5 text-[11px] text-warning">
                <AlertTriangle class="size-3.5 shrink-0" />
                <span>{t("当前未选中单词发音且无原声句音，纯听卡正面可能无音频。", "No word or sentence audio selected; audio-card front may be silent.")}</span>
              </div>
            {/if}
          </div>
        {/if}

        {#if errorMsg}
          <div class="rounded bg-error/10 px-3 py-2 text-xs text-error">{errorMsg}</div>
        {/if}
      </div>

      <div class="flex items-center justify-end gap-2 border-t border-base-300 pt-3">
        <button class="btn btn-sm btn-ghost" disabled={submitting} onclick={() => close(false)}>
          {t("取消", "Cancel")}
        </button>
        <button class="btn btn-sm btn-primary gap-1.5" disabled={submitting} onclick={submit}>
          {#if submitting}
            <Loader2 class="size-4 animate-spin" />
          {:else}
            <Check class="size-4" />
          {/if}
          {t("写入 Anki", "Add to Anki")}
        </button>
      </div>
    </div>
  {/if}
  <form method="dialog" class="modal-backdrop">
    <button disabled={submitting} onclick={() => close(false)}>{t("关闭", "close")}</button>
  </form>
</dialog>
