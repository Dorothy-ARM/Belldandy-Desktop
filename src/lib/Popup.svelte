<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { CheckMenuItem, Menu } from "@tauri-apps/api/menu";
  import { Pause, Play, RotateCcw, StepForward } from "@lucide/svelte";
  import type {
    FontInfo,
    KanjiResponse,
    LookupEntry,
    LookupResponse,
    MineContent,
    PopupAnkiConfig,
    SelectionRect,
  } from "./types";
  import type { DictConfig } from "./dictConfig.svelte";
  import { hotkeyConfig, type ClickLookup } from "./hotkeyConfig.svelte";
  import type { PopupPlacement } from "./popupLayout";
  import { schemeUrl } from "./scheme";
  import { t, uiConfig } from "./i18n.svelte";
  import type { ProfileId } from "./profile.svelte";
  import { chromeTheme } from "./theme.svelte";
  import { ankiQueue } from "./ankiQueue";

  let {
    entries,
    contentLanguage,
    styles,
    fonts,
    anki,
    dict,
    scale,
    actionBar,
    scanModifier,
    scanDelay,
    clickLookup,
    disableTransparency,
    fill = false,
    hasChild,
    placement,
    zIndex,
    searchText = "",
    searchTextSize = 22,
    sasayaki = null,
    readerHotkeys = [],
    onReaderHotkey,
    onRedirect,
    onKanjiRedirect,
    onSelected,
    onPress,
    onClose,
    onHover,
    onMine,
    onAdvancedMine,
    onDuplicateCheck,
    onShowNotes,
  }: {
    entries: LookupEntry[];
    contentLanguage: ProfileId;
    styles: Record<string, string>;
    fonts: FontInfo[];
    anki: PopupAnkiConfig | null;
    dict: DictConfig;
    scale: number;
    actionBar: boolean;
    scanModifier: string;
    scanDelay: number;
    clickLookup: ClickLookup;
    disableTransparency: boolean;
    fill?: boolean;
    hasChild: boolean;
    placement?: PopupPlacement;
    zIndex?: number;
    searchText?: string;
    searchTextSize?: number;
    sasayaki?: {
      playing: boolean;
      onReplay: () => void;
      onToggle: () => void;
      onResume: () => void;
    } | null;
    readerHotkeys?: string[];
    onReaderHotkey?: (key: string, repeat: boolean) => void;
    onRedirect: (query: string) => Promise<LookupResponse>;
    onKanjiRedirect: (character: string) => Promise<KanjiResponse | null>;
    onPress: () => void;
    onClose: () => void;
    onHover: (over: boolean) => void;
    onSelected: (
      text: string,
      sentence: string | null,
      clozeOffset: number | null,
      rect: SelectionRect | null,
    ) => Promise<number | null>;
    onMine: (content: MineContent, profile: ProfileId) => () => Promise<boolean>;
    onAdvancedMine?: (
      content: MineContent,
      audioOptions: { name: string; url: string }[],
      profile: ProfileId,
    ) => Promise<boolean>;
    onDuplicateCheck: (fields: Record<string, string>, profile: ProfileId) => Promise<boolean[]>;
    onShowNotes: (fields: Record<string, string>, profile: ProfileId) => void;
  } = $props();

  let iframeEl: HTMLIFrameElement;
  let channelReady = $state(false);
  let showGeneration = 0;
  const ankiOwner = {};

  function send(msg: unknown) {
    iframeEl?.contentWindow?.postMessage(msg, "*");
  }

  export function entryAction(action: "mine" | "audio" | "previous" | "next", slotIndex = 0) {
    send({ hoshi: "entry-action", action, slotIndex });
  }

  function popupConfig() {
    return {
      scale,
      actionBar,
      showClose: !fill,
      scanModifier,
      scanDelay,
      clickLookup,
      contentLanguage,
      locale: uiConfig.locale,
      labels: {
        back: t("后退", "Back"),
        forward: t("前进", "Forward"),
        close: t("关闭", "Close"),
        average: t("平均", "Average"),
        audio: t("音频", "Audio"),
        local: t("本地", "Local"),
        play: t("播放发音（右键选择音源）", "Play audio (right-click for sources)"),
        audioError: t("无法播放发音", "Could not play audio"),
        mine: t("添加到 Anki", "Add to Anki"),
        advancedMine: t("高级制卡（加前后句与编辑字段）", "Advanced Mine (prev/next sentence & edit)"),
        duplicate: t("Anki 中已有此笔记", "Note already in Anki"),
        checkError: t("Anki 查重失败", "Anki duplicate check failed"),
        note: t("在 Anki 中查看笔记", "View note in Anki"),
        select: t("选择此义项，写入 Anki 的 SelectionText", "Select this sense for Anki SelectionText"),
        selected: t("已选此义项，再次点击取消", "Sense selected. Click again to deselect"),
        directory: t("义项速跳目录", "Jump to a sense"),
        filter: t("按编号或内容筛选义项", "Filter senses by number or text"),
        noMatches: t("没有匹配的义项", "No matching senses"),
        noEntries: t("未找到匹配的词条", "No matching entries"),
        onReading: t("音读", "On’yomi"),
        kunReading: t("训读", "Kun’yomi"),
      },
      readerHotkeys: [...readerHotkeys],
      entryScrollModifier: hotkeyConfig.entryScrollModifier,
      fonts: fonts.map((font) => ({
        name: font.name,
        url: schemeUrl("book", `__hoshi/Fonts/${encodeURIComponent(font.fileName)}`),
      })),
    };
  }

  async function showAudioMenu(entryIndex: number, names: string[], selected: number) {
    const items = await Promise.all(
      names.map((text, index) =>
        CheckMenuItem.new({
          text,
          checked: index === selected,
          action: () => send({ hoshi: "play-audio", entryIndex, sourceIndex: index }),
        }),
      ),
    );
    const menu = await Menu.new({ items });
    menuOpen = true;
    try {
      await menu.popup();
    } finally {
      menuOpen = false;
    }
  }

  let menuOpen = false;

  function onMessage(e: MessageEvent) {
    if (!iframeEl || e.source !== iframeEl.contentWindow) return;
    const m = e.data;
    switch (m?.hoshi) {
      case "reader-hotkey":
        onReaderHotkey?.(m.key, m.repeat);
        break;
      case "popup-ready":
        channelReady = true;
        send({ hoshi: "ack" });
        break;
      case "popup-redirect": {
        const gen = showGeneration;
        onRedirect(m.query)
          .then((r) => {
            if (gen !== showGeneration) {
              send({ hoshi: "redirect-result", id: m.id, count: 0, entries: [], styles: {}, stale: true });
              return;
            }
            send({
              hoshi: "redirect-result",
              id: m.id,
              count: r.entries.length,
              entries: r.entries,
              styles: r.styles,
            });
          })
          .catch(() =>
            send({ hoshi: "redirect-result", id: m.id, count: 0, entries: [], styles: {}, error: true }),
          );
        break;
      }
      case "audio-menu":
        showAudioMenu(m.entryIndex, m.names, m.selected);
        break;
      case "popup-kanji": {
        const gen = showGeneration;
        onKanjiRedirect(m.character)
          .then((result) =>
            send({ hoshi: "kanji-result", id: m.id, result: gen === showGeneration ? result : null }),
          )
          .catch(() => send({ hoshi: "kanji-result", id: m.id, result: null }));
        break;
      }
      case "popup-selected": {
        const frame = iframeEl.getBoundingClientRect();
        const container = iframeEl.parentElement!.getBoundingClientRect();
        const rect = m.rect && {
          ...m.rect,
          x: m.rect.x + frame.left - container.left,
          y: m.rect.y + frame.top - container.top,
        };
        onSelected(m.text, m.sentence, m.clozeOffset, rect).then((count) => {
          if (count) send({ hoshi: "highlight", count });
        });
        break;
      }
      case "mine": {
        // Freeze the entry's language and sentence before waiting behind other cards.
        const profile = m.content.profile ?? contentLanguage;
        if (profile !== "ja" && profile !== "en") return;
        const mine = onMine(m.content, profile);
        ankiQueue.enqueue(ankiOwner, mine, true).then(
          (result) => send({ hoshi: "mine-result", id: m.id, result }),
          (error) => send({ hoshi: "mine-result", id: m.id, error: String(error) }),
        );
        break;
      }
      case "mine-advanced": {
        const profile = m.content?.profile ?? contentLanguage;
        if ((profile !== "ja" && profile !== "en") || !onAdvancedMine) {
          send({ hoshi: "mine-advanced-result", id: m.id, result: false });
          return;
        }
        onAdvancedMine(m.content, m.audioOptions || [], profile).then(
          (result) => send({ hoshi: "mine-advanced-result", id: m.id, result }),
          () => send({ hoshi: "mine-advanced-result", id: m.id, result: false }),
        );
        break;
      }
      case "dupecheck-reset":
        ankiQueue.cancelChecks(ankiOwner);
        break;
      case "dupecheck": {
        const profile = contentLanguage;
        ankiQueue.enqueue(ankiOwner, () => onDuplicateCheck(m.fields, profile)).then(
          (result) => send({ hoshi: "dupecheck-result", id: m.id, result }),
          (error) => send({ hoshi: "dupecheck-result", id: m.id, error: String(error) }),
        );
        break;
      }
      case "dupecheck-batch": {
        const profile = contentLanguage;
        ankiQueue
          .enqueue(ankiOwner, () =>
            invoke<boolean[][]>("anki_check_duplicates_batch", {
              entries: m.entries,
              profile,
            }),
          )
          .then(
            (result) => send({ hoshi: "dupecheck-batch-result", id: m.id, result }),
            (error) => send({ hoshi: "dupecheck-batch-result", id: m.id, error: String(error) }),
          );
        break;
      }
      case "show-notes":
        onShowNotes(m.fields, contentLanguage);
        break;
      case "open-link":
        invoke("open_external", { url: m.url });
        break;
      case "popup-press":
        onPress();
        break;
      case "popup-close":
        onClose();
        break;
    }
  }

  $effect(() => {
    window.addEventListener("message", onMessage);
    return () => {
      window.removeEventListener("message", onMessage);
      ankiQueue.cancelChecks(ankiOwner);
    };
  });

  $effect(() => {
    if (!channelReady) return;
    send({ hoshi: "popup-config", popup: popupConfig() });
  });

  let lastShown: LookupEntry[] | null = null;
  $effect(() => {
    if (!channelReady || entries === lastShown || (!entries.length && !fill)) return;
    lastShown = entries;
    showGeneration++;
    send({
      hoshi: "show",
      entries: $state.snapshot(entries),
      styles: $state.snapshot(styles),
      anki: anki ? $state.snapshot(anki) : null,
      dict: $state.snapshot(dict),
      popup: popupConfig(),
    });
  });

  $effect(() => {
    if (!hasChild) send({ hoshi: "clear-selection" });
  });

  $effect(() => {
    if (!channelReady || !fill) return;
    send({ hoshi: "search-text", text: searchText, size: searchTextSize });
  });
</script>

<div
  data-theme={chromeTheme(false)}
  role="presentation"
  onmouseenter={() => onHover(true)}
  onmouseleave={() => menuOpen || onHover(false)}
  class={fill
    ? "flex h-full w-full flex-col overflow-hidden"
    : `fixed flex flex-col overflow-hidden rounded-lg border border-base-content/30 shadow-md ${disableTransparency ? "bg-base-100" : "bg-base-100/45 backdrop-blur-2xl backdrop-saturate-150"}`}
  style={fill
    ? ""
    : `left:${placement?.left}px; top:${placement?.top}px; width:${placement?.width}px; height:${placement?.height}px; z-index:${zIndex}`}
>
  {#if sasayaki}
    <div class="flex shrink-0 items-center justify-center gap-5 border-b border-base-content/20 py-1.5 text-base-content/60">
      <button class="btn btn-ghost btn-xs btn-square" title={t("重播当前句", "Replay cue")} onclick={sasayaki.onReplay}>
        <RotateCcw class="size-4" />
      </button>
      <button class="btn btn-ghost btn-xs btn-square" title={sasayaki.playing ? t("暂停", "Pause") : t("播放", "Play")} onclick={sasayaki.onToggle}>
        {#if sasayaki.playing}
          <Pause class="size-4" fill="currentColor" />
        {:else}
          <Play class="size-4" fill="currentColor" />
        {/if}
      </button>
      <button class="btn btn-ghost btn-xs btn-square" title={t("继续播放", "Resume playback")} onclick={sasayaki.onResume}>
        <StepForward class="size-4" />
      </button>
    </div>
  {/if}
  <iframe
    bind:this={iframeEl}
    src="/popup/popup.html"
    title={t("词典弹窗", "Dictionary popup")}
    class:invisible={!channelReady}
    class="min-h-0 w-full flex-1 border-0 bg-transparent"
  ></iframe>
</div>
