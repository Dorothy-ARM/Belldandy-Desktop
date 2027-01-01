<script lang="ts">
  import { untrack } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { BookOpen, ClipboardPaste, Clock, Search, Trash2, X } from "@lucide/svelte";
  import Popup from "./Popup.svelte";
  import PageHeader from "./PageHeader.svelte";
  import AdvancedMineDialog, { type AudioOption } from "./AdvancedMineDialog.svelte";
  import {
    clearLookupHistory,
    lookupHistory,
    recordLookupHistory,
    removeLookupHistory,
  } from "./lookupHistory.svelte";
  import { dictConfig, frequencySortDictionary, frequencySortOrder, saveDictConfig } from "./dictConfig.svelte";
  import { t } from "./i18n.svelte";
  import { type ProfileId, activeProfile, switchProfile } from "./profile.svelte";
  import { hotkeyConfig, keyboardHotkey, readerHotkeys } from "./hotkeyConfig.svelte";
  import { convertToKana, convertToKanaIME } from "./kana";
  import { readerConfig } from "./readerConfig.svelte";
  import { calculatePopupLayout, type PopupPlacement } from "./popupLayout";
  import { cursorExitHider } from "./popupHover";
  import type {
    FontInfo,
    KanjiResponse,
    LookupEntry,
    LookupResponse,
    MineContent,
    PopupAnkiConfig,
    SelectionRect,
  } from "./types";

  type PopupInstance = {
    id: string;
    entries: LookupEntry[];
    styles: Record<string, string>;
    placement: PopupPlacement;
    sentence: string;
    clozeOffset: number | null;
  };

  let { active }: { active: boolean } = $props();

  let query = $state("");
  let searchText = $state("");
  let resultProfile = $state<ProfileId>("ja");
  let entries = $state.raw<LookupEntry[]>([]);
  let styles = $state.raw<Record<string, string>>({});
  let popups = $state<PopupInstance[]>([]);
  let popupAnki = $state<PopupAnkiConfig | null>(null);
  let importedFonts = $state<FontInfo[]>([]);
  let clozeOffset = $state<number | null>(null);
  let paneEl = $state<HTMLDivElement | null>(null);
  let paneView = $state<Popup>();
  let popupViews = $state<Popup[]>([]);
  let advancedMine = $state<AdvancedMineDialog>();
  let showHistory = $state(false);
  let lookupSeq = 0;
  let composing = false;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  const hider = cursorExitHider(closePopups);

  const profileHistory = $derived(
    lookupHistory.items.filter((item) => item.profile === activeProfile.id),
  );

  function formatHistoryTime(ts: number): string {
    const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
    if (diffSec < 60) return t("刚刚", "Just now");
    if (diffSec < 3600) return t(`${Math.floor(diffSec / 60)} 分钟前`, `${Math.floor(diffSec / 60)}m ago`);
    const d = new Date(ts);
    const now = new Date();
    const hhmm = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
    if (d.toDateString() === now.toDateString()) return t(`今天 ${hhmm}`, `Today ${hhmm}`);
    return `${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")} ${hhmm}`;
  }

  function lookup(text: string): Promise<LookupResponse> {
    return invoke<LookupResponse>("lookup", {
      text,
      maxResults: dictConfig.maxResults,
      scanLength: activeProfile.id === "en" ? Math.max(dictConfig.scanLength, 48) : dictConfig.scanLength,
      frequencySortOrder: frequencySortOrder(activeProfile.id),
      frequencySortDictionary: frequencySortDictionary(activeProfile.id),
    });
  }

  function placePopup(rect: SelectionRect): PopupPlacement {
    return calculatePopupLayout(
      rect,
      { width: window.innerWidth, height: window.innerHeight },
      readerConfig.popupWidth,
      readerConfig.popupHeight,
      false,
    );
  }

  function resetResults() {
    searchText = "";
    entries = [];
    styles = {};
  }

  function closePopups(keep = 0) {
    lookupSeq++;
    if (popups.length > keep) {
      popups = popups.slice(0, keep);
    }
  }

  function cancelDebounce() {
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
  }

  async function runLookup(targetText = query) {
    cancelDebounce();
    closePopups();
    clozeOffset = null;
    const profile = activeProfile.id;
    const trimmed = targetText.trim();
    const seq = lookupSeq;
    if (!trimmed) {
      resetResults();
      return;
    }
    const [response, anki] = await Promise.all([
      lookup(trimmed),
      invoke<PopupAnkiConfig>("anki_config", { profile }),
    ]);
    if (seq !== lookupSeq) return;
    showHistory = false;
    popupAnki = anki;
    resultProfile = profile;
    searchText = trimmed;
    entries = response.entries;
    styles = response.styles;
    if (response.entries.length > 0) {
      recordLookupHistory(profile, trimmed, response.entries[0], "dictionary");
    }
  }

  function scheduleLookup(targetText: string, immediate = false) {
    cancelDebounce();
    lookupSeq++;
    if (!targetText.trim()) {
      clearResults();
      return;
    }
    if (immediate) {
      runLookup(targetText);
      return;
    }
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      runLookup(targetText);
    }, 160);
  }

  function clearResults() {
    cancelDebounce();
    closePopups();
    resetResults();
  }

  async function paneRedirect(text: string): Promise<LookupResponse> {
    if (activeProfile.id !== resultProfile) {
      return { entries: [], styles: {} };
    }
    closePopups();
    const response = await lookup(text);
    if (activeProfile.id !== resultProfile) {
      return { entries: [], styles: {} };
    }
    if (response.entries.length) {
      clozeOffset = searchText.endsWith(text) ? searchText.length - text.length : null;
    }
    return response;
  }

  function redirectKanji(character: string): Promise<KanjiResponse | null> {
    return invoke<KanjiResponse | null>("lookup_kanji", { character });
  }

  async function openPopup(
    index: number,
    text: string,
    sentence: string | null,
    offset: number | null,
    rect: SelectionRect | null,
  ): Promise<number | null> {
    hider.cancel();
    const profile = activeProfile.id;
    if (profile !== resultProfile) return null;
    const seq = ++lookupSeq;
    const [response, anki] = await Promise.all([
      lookup(text),
      invoke<PopupAnkiConfig>("anki_config", { profile }),
    ]);
    if (seq !== lookupSeq || !response.entries.length) return null;
    popupAnki = anki;
    const base = index < 0 ? paneEl?.getBoundingClientRect() : null;
    const parent = index < 0
      ? { left: base?.left ?? 0, top: base?.top ?? 0, width: base?.width ?? 0 }
      : {
          left: popups[index].placement.left,
          top: popups[index].placement.top,
          width: popups[index].placement.width,
        };
    const screenRect = rect
      ? { x: parent.left + rect.x, y: parent.top + rect.y, width: rect.width, height: rect.height }
      : { x: parent.left, y: parent.top, width: parent.width, height: 0 };
    popups = [
      ...popups.slice(0, index + 1),
      {
        id: popups[index + 1]?.id ?? crypto.randomUUID(),
        entries: response.entries,
        styles: response.styles,
        placement: placePopup(screenRect),
        sentence: sentence ?? (index < 0 ? searchText : popups[index].sentence),
        clozeOffset: sentence !== null ? offset : index < 0 ? clozeOffset : popups[index].clozeOffset,
      },
    ];
    return [...response.entries[0].matched].length;
  }

  function prepareMine(
    content: MineContent,
    profile: ProfileId,
    sentence: string,
    offset: number | null,
  ) {
    const request = {
      content,
      context: {
        profile,
        sentence,
        clozeOffset: offset,
        documentTitle: null,
        bookId: null,
      },
      slotIndex: Number(content.slotIndex) || 0,
    };
    return () => invoke<boolean>("anki_mine", request);
  }

  function openAdvancedMine(
    content: MineContent,
    audioOptions: AudioOption[],
    profile: ProfileId,
    sentence: string,
    offset: number | null,
  ): Promise<boolean> {
    return new Promise((resolve) => {
      if (!advancedMine) {
        resolve(false);
        return;
      }
      advancedMine.open({
        profile,
        content,
        audioOptions,
        sentence,
        prevSentences: [],
        nextSentences: [],
        clozeOffset: offset,
        documentTitle: null,
        bookId: null,
        sasayakiCue: null,
        sasayakiCueText: null,
        sasayakiCueOffset: null,
        slotIndex: Number(content.slotIndex) || 0,
        onComplete: resolve,
      });
    });
  }

  function checkDuplicates(fields: Record<string, string>, profile: ProfileId): Promise<boolean[]> {
    return invoke<boolean[]>("anki_check_duplicates", { fields, profile });
  }

  function showNotes(fields: Record<string, string>, profile: ProfileId) {
    invoke("anki_show_notes", { fields, profile, slotIndex: Number(fields.slotIndex) || 0 });
  }

  $effect(() => {
    if (!active || !dictConfig.clipboardMonitor) return;
    let stopped = false;
    (async () => {
      let since: number | null = null;
      while (!stopped) {
        const [count, text]: [number, string | null] = await invoke("clipboard_text", { since });
        if (stopped) return;
        since = count;
        if (text?.trim()) {
          query = text.trim();
          scheduleLookup(query, true);
        }
        await new Promise((resolve) => setTimeout(resolve, 300));
      }
    })();
    return () => {
      stopped = true;
    };
  });

  const popupHotkeys = $derived(
    readerHotkeys.filter((binding) => binding.section === "Popup").map(({ key }) => hotkeyConfig[key]).filter(Boolean),
  );

  function onPopupHotkey(key: string, repeat = false) {
    if (!searchText || showHistory) return;
    const view = popups.length ? popupViews[popups.length - 1] : paneView;
    if (key === hotkeyConfig.previousEntry || key === hotkeyConfig.nextEntry) {
      view?.entryAction(key === hotkeyConfig.previousEntry ? "previous" : "next");
      return;
    }
    if (repeat) return;
    if (key === hotkeyConfig.mineEntry1) view?.entryAction("mine", 0);
    else if (key === hotkeyConfig.mineEntry2) view?.entryAction("mine", 1);
    else if (key === hotkeyConfig.mineEntry3) view?.entryAction("mine", 2);
    else if (key === hotkeyConfig.playEntryAudio) view?.entryAction("audio");
  }

  function onKey(e: KeyboardEvent) {
    if (e.defaultPrevented || e.isComposing || document.querySelector("dialog[open]")) return;
    const target = e.target as HTMLElement;
    if (target.closest("input, textarea, select, [contenteditable]")) return;
    const key = keyboardHotkey(e, popupHotkeys);
    const control = target.closest("button, a, [role='button'], summary");
    if (!popupHotkeys.includes(key) || (control && [" ", "Enter", "Tab"].includes(e.key))) return;
    e.preventDefault();
    onPopupHotkey(key, e.repeat);
  }

  $effect(() => {
    if (!active) return;
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  $effect(() => {
    const profile = activeProfile.id;
    if (!active) {
      cancelDebounce();
      lookupSeq++;
      return;
    }
    untrack(() => {
      cancelDebounce();
      lookupSeq++;
      const trimmed = query.trim();
      if (trimmed && profile !== resultProfile) {
        runLookup(trimmed);
      }
    });
  });

  $effect(() => () => cancelDebounce());

  invoke<FontInfo[]>("list_fonts").then((fonts) => (importedFonts = fonts));
</script>

<div class="flex h-full flex-col bg-base-100">
  <PageHeader title={t("词典", "Dictionary")}>
    <div class="join shrink-0">
      <button
        class="btn join-item btn-sm px-2.5 {activeProfile.id === 'ja' ? 'btn-active' : ''}"
        onclick={() => switchProfile("ja")}
      >
        日本語
      </button>
      <button
        class="btn join-item btn-sm px-2.5 {activeProfile.id === 'en' ? 'btn-active' : ''}"
        onclick={() => switchProfile("en")}
      >
        English
      </button>
    </div>
    <label class="input input-sm min-w-0 flex-1">
      <Search class="size-4 text-base-content/50" />
      <input
        type="search"
        lang={activeProfile.id}
        placeholder={activeProfile.id === "en" ? t("输入英文单词或词组…", "Look up English word or phrase…") : t("输入日语词汇…", "Look up Japanese word…")}
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        value={query}
        oncompositionstart={() => {
          composing = true;
          cancelDebounce();
          lookupSeq++;
        }}
        oncompositionend={(e) => {
          composing = false;
          query = e.currentTarget.value;
          scheduleLookup(query, false);
        }}
        oninput={(e) => {
          const input = e.currentTarget;
          if (activeProfile.id === "ja" && dictConfig.convertRomajiToKana && e instanceof InputEvent && !e.isComposing) {
            const { kanaString, newSelectionStart } = convertToKanaIME(input.value, input.selectionStart!);
            input.value = kanaString;
            input.setSelectionRange(newSelectionStart, newSelectionStart);
          }
          query = input.value;
          if (!composing && !(e instanceof InputEvent && e.isComposing)) {
            scheduleLookup(query, false);
          }
        }}
        onfocus={() => {
          if (activeProfile.id === "ja" && dictConfig.autoSwitchJapaneseIME) invoke("set_japanese_ime", { enable: true });
        }}
        onblur={() => {
          if (dictConfig.autoSwitchJapaneseIME) invoke("set_japanese_ime", { enable: false });
        }}
        onkeydown={(e) => {
          if (e.key !== "Enter" || e.isComposing || composing || e.keyCode === 229) return;
          e.preventDefault();
          if (activeProfile.id === "ja" && dictConfig.convertRomajiToKana) query = convertToKana(query);
          e.currentTarget.blur();
          scheduleLookup(query, true);
        }}
      />
    </label>
    <button
      class="btn btn-sm btn-square {showHistory ? 'btn-neutral btn-active' : 'btn-ghost'}"
      title={t("查词历史", "Lookup History")}
      onclick={() => {
        showHistory = !showHistory;
        if (showHistory) {
          cancelDebounce();
          lookupSeq++;
          popups = [];
        }
      }}
    >
      <Clock class="size-4" />
    </button>
    <button
      class="btn btn-sm btn-square {dictConfig.clipboardMonitor ? 'btn-neutral btn-active' : 'btn-ghost'}"
      title={t("剪贴板监听", "Clipboard Monitor")}
      onclick={() => {
        dictConfig.clipboardMonitor = !dictConfig.clipboardMonitor;
        saveDictConfig();
      }}
    >
      <ClipboardPaste class="size-4" />
    </button>
  </PageHeader>

  <div class="relative min-h-0 flex-1" bind:this={paneEl}>
    {#if !searchText || showHistory}
      <div class="absolute inset-0 z-10 flex flex-col overflow-y-auto bg-base-100 px-5 py-4">
        <div class="mx-auto flex w-full max-w-3xl flex-col gap-3">
          <div class="flex items-center justify-between">
            <div class="flex items-center gap-2 text-xs font-medium tracking-wide text-base-content/60 uppercase">
              <Clock class="size-3.5" />
              <span>
                {activeProfile.id === "en"
                  ? t("英语查词历史", "English Lookup History")
                  : t("日语查词历史", "Japanese Lookup History")}
              </span>
              {#if profileHistory.length > 0}
                <span class="badge badge-xs badge-ghost tabular-nums">{profileHistory.length}</span>
              {/if}
            </div>
            {#if profileHistory.length > 0}
              <button
                class="btn btn-ghost btn-xs gap-1 text-base-content/60 hover:text-error"
                onclick={() => clearLookupHistory(activeProfile.id)}
              >
                <Trash2 class="size-3.5" />
                {t("清空", "Clear")}
              </button>
            {/if}
          </div>

          {#if profileHistory.length === 0}
            <div class="flex flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-base-300 py-14 text-base-content/45">
              <Search class="size-7 opacity-60" />
              <p class="text-sm">{t("暂无查词记录，在上方输入词汇或在阅读时划词即可自动记录", "No lookups yet. Type a word above or look up words while reading.")}</p>
            </div>
          {:else}
            <div class="card overflow-hidden border border-base-300 bg-base-100">
              <ul class="divide-y divide-base-200">
                {#each profileHistory as item (item.id)}
                  <li class="group flex items-center gap-3 px-3.5 py-2.5 transition-colors hover:bg-base-200/60">
                    <button
                      class="flex min-w-0 flex-1 items-baseline gap-2.5 text-left"
                      onclick={() => {
                        query = item.query;
                        showHistory = false;
                        scheduleLookup(item.query, true);
                      }}
                    >
                      <span class="truncate text-base font-medium text-base-content">{item.expression}</span>
                      {#if item.reading}
                        <span class="truncate text-xs text-base-content/60">{item.reading}</span>
                      {/if}
                      {#if item.query !== item.expression}
                        <span class="hidden truncate text-xs text-base-content/45 sm:inline">({item.query})</span>
                      {/if}
                    </button>
                    <span class="inline-flex shrink-0 items-center gap-1 rounded bg-base-200 px-1.5 py-0.5 text-[10px] text-base-content/60">
                      {#if item.source === "reader"}
                        <BookOpen class="size-2.5" />
                        {t("阅读", "Book")}
                      {:else}
                        <Search class="size-2.5" />
                        {t("词典", "Dict")}
                      {/if}
                    </span>
                    <span class="w-20 shrink-0 text-right text-[11px] text-base-content/45 tabular-nums">
                      {formatHistoryTime(item.timestamp)}
                    </span>
                    <button
                      class="btn btn-ghost btn-xs btn-square opacity-0 transition-opacity group-hover:opacity-100"
                      title={t("删除记录", "Remove")}
                      onclick={() => removeLookupHistory(item.id)}
                    >
                      <X class="size-3.5" />
                    </button>
                  </li>
                {/each}
              </ul>
            </div>
          {/if}
        </div>
      </div>
    {/if}
    <div class="h-full w-full" class:invisible={!searchText || showHistory}>
      <Popup
        contentLanguage={resultProfile}
        bind:this={paneView}
        {entries}
        {styles}
        fonts={importedFonts}
        anki={popupAnki}
        dict={dictConfig}
        scale={readerConfig.popupScale}
        actionBar={false}
        scanModifier={hotkeyConfig.scanModifier}
        scanDelay={hotkeyConfig.scanDelay}
        clickLookup={hotkeyConfig.clickLookup}
        readerHotkeys={popupHotkeys}
        onReaderHotkey={onPopupHotkey}
        disableTransparency
        fill
        hasChild={popups.length > 0}
        {searchText}
        searchTextSize={dictConfig.searchTextSize}
        onRedirect={paneRedirect}
        onKanjiRedirect={redirectKanji}
        onSelected={(text, sentence, offset, rect) => openPopup(-1, text, sentence, offset, rect)}
        onPress={() => closePopups()}
        onClose={clearResults}
        onHover={() => hider.hover(-1)}
        onMine={(content, profile) => prepareMine(content, profile, searchText, clozeOffset)}
        onAdvancedMine={(content, audioOptions, profile) => openAdvancedMine(content, audioOptions, profile, searchText, clozeOffset)}
        onDuplicateCheck={checkDuplicates}
        onShowNotes={showNotes}
      />
    </div>
  </div>
</div>

{#each popups as popup, i (popup.id)}
  <Popup
      contentLanguage={resultProfile}
    bind:this={popupViews[i]}
    entries={popup.entries}
    styles={popup.styles}
    fonts={importedFonts}
    anki={popupAnki}
    dict={dictConfig}
    scale={readerConfig.popupScale}
    actionBar={readerConfig.popupActionBar}
    scanModifier={hotkeyConfig.scanModifier}
    scanDelay={hotkeyConfig.scanDelay}
    clickLookup={hotkeyConfig.clickLookup}
    readerHotkeys={popupHotkeys}
    onReaderHotkey={onPopupHotkey}
    disableTransparency={readerConfig.popupDisableTransparency}
    hasChild={i < popups.length - 1}
    placement={popup.placement}
    zIndex={30 + i}
    onRedirect={lookup}
    onKanjiRedirect={redirectKanji}
    onSelected={(text, sentence, offset, rect) => openPopup(i, text, sentence, offset, rect)}
    onPress={() => closePopups(i + 1)}
    onClose={() => closePopups(i)}
    onHover={(over) => hider.hover(over ? i : -1)}
    onMine={(content, profile) => prepareMine(content, profile, popup.sentence, popup.clozeOffset)}
    onAdvancedMine={(content, audioOptions, profile) => openAdvancedMine(content, audioOptions, profile, popup.sentence, popup.clozeOffset)}
    onDuplicateCheck={checkDuplicates}
    onShowNotes={showNotes}
  />
{/each}

<AdvancedMineDialog bind:this={advancedMine} />
