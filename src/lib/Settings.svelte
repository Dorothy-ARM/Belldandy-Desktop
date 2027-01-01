<script module lang="ts">
  export const settingsTabs = [
    ["appearance", "外观与排版", "Appearance"],
    ["dictionaries", "词典", "Dictionaries"],
    ["anki", "Anki 制卡", "Anki"],
    ["audio", "音频", "Audio"],
    ["syncing", "云同步", "Syncing"],
    ["input", "输入与快捷键", "Input"],
    ["sasayaki", "有声书", "Sasayaki"],
    ["presence", "Discord", "Discord"],
    ["backup", "备份与恢复", "Backup"],
    ["about", "关于", "About"],
  ] as const;
  export type SettingsTab = (typeof settingsTabs)[number][0];
</script>

<script lang="ts">
  import { uiError } from "./uiError";
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { ask, message, open, save } from "@tauri-apps/plugin-dialog";
  import {
    ALargeSmall,
    ArrowDown,
    ArrowUp,
    ArrowUpDown,
    BookA,
    ChevronDown,
    ChevronRight,
    CircleAlert,
    CirclePlus,
    DiamondPlus,
    Menu,
    Plus,
    SquarePlus,
    Trash2,
  } from "@lucide/svelte";
  import type {
    AnkiCardFormat,
    AnkiSettings,
    GoogleDriveSyncStatus,
    OAuthConfigInfo,
    SyncFlow,
    SyncTransfer,
  } from "./types";
  import { t, uiConfig, uiLabel } from "./i18n.svelte";
  import { activeProfile, switchProfile } from "./profile.svelte";
  import BookCover from "./BookCover.svelte";
  import { schemeUrl } from "./scheme";
  import {
    dictConfig,
    dictionaryUpdate,
    dictionaryUpdateIntervals,
    frequencySortDictionary,
    frequencySortOrder,
    loadCollapsedDictionaries,
    saveCollapsedDictionaries,
    saveDictConfig,
    setHachidori,
    updateDictionaries,
    type CollapseMode,
    type FrequencySortOrder,
  } from "./dictConfig.svelte";
  import { dropdownFlip } from "./dropdownFlip";
  import {
    hotkeyConfig,
    hotkeyLabel,
    keyboardHotkey,
    mouseButtonTokens,
    clickLookupTokens,
    normalizeHotkey,
    readerHotkeys,
    saveHotkeyConfig,
  } from "./hotkeyConfig.svelte";
  import { Sortable } from "./sortable.svelte";
  import { sasayakiConfig, saveSasayakiConfig } from "./sasayakiConfig.svelte";
  import { discordConfig, saveDiscordConfig } from "./discordConfig.svelte";
  import { attachPrompt, configureSync, syncConfig, saveSyncConfig, syncProviders } from "./syncConfig.svelte";
  import Appearance from "./Appearance.svelte";
  import About from "./About.svelte";
  import FushiExportSection from "./FushiExportSection.svelte";
  import { defaultFonts } from "./readerConfig.svelte";
  import SasayakiSettings from "./SasayakiSettings.svelte";
  import SettingSlider from "./SettingSlider.svelte";
  import SettingStepper from "./SettingStepper.svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingRow from "./SettingRow.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import PageHeader from "./PageHeader.svelte";

  let {
    tab,
    onReload,
  }: {
    tab: SettingsTab;
    onReload: () => Promise<void>;
  } = $props();

  const tabEntry = $derived(settingsTabs.find(([id]) => id === tab)!);
  const tabLabel = $derived(t(tabEntry[1], tabEntry[2]));

  let syncAuthenticated = $state(false);
  let syncConnecting = $state(false);
  let oauthConfig = $state<OAuthConfigInfo>({
    clientId: "",
    hasClientSecret: false,
    hasBuiltin: false,
    isCustom: false,
  });
  let oauthClientIdDraft = $state("");
  let oauthClientSecretDraft = $state("");
  let oauthSaving = $state(false);
  let oauthSavedHint = $state<(() => string) | null>(null);
  let driveStatus = $state<GoogleDriveSyncStatus>({
    lastSync: null,
    isSyncing: false,
    errorMessage: null,
    queue: [],
    progress: null,
    attachPending: false,
    missingBooks: 0,
  });
  const failedBooks = $derived(driveStatus.queue.filter((item) => item.error).length);
  const isChecking = $derived(driveStatus.isSyncing && driveStatus.progress === null);
  const flows = $derived.by(() => {
    const result: { label: string; flow: SyncFlow }[] = [];
    if (driveStatus.progress?.upload) result.push({ label: t("正在上传", "Uploading"), flow: driveStatus.progress.upload });
    if (driveStatus.progress?.download) result.push({ label: t("正在下载", "Downloading"), flow: driveStatus.progress.download });
    return result;
  });

  function byteAmount(done: number, total: number) {
    if (total >= 1e6) return `${(done / 1e6).toFixed(1)} ${t("/", "of")} ${(total / 1e6).toFixed(1)} MB`;
    return `${Math.round(done / 1e3)} ${t("/", "of")} ${Math.max(1, Math.round(total / 1e3))} KB`;
  }

  function byteSize(bytes: number) {
    return bytes >= 1e6 ? `${(bytes / 1e6).toFixed(1)} MB` : `${Math.max(1, Math.round(bytes / 1e3))} KB`;
  }

  function byteSpeed(bytes: number) {
    return bytes >= 1e6 ? `${(bytes / 1e6).toFixed(1)} MB/s` : `${Math.round(bytes / 1e3)} KB/s`;
  }

  function timeLeft(seconds: number) {
    return seconds < 60 ? t("剩余不足 1 分钟", "less than 1 min left") : t(`约剩 ${Math.ceil(seconds / 60)} 分钟`, `about ${Math.ceil(seconds / 60)} min left`);
  }

  function transferText(transfer: SyncTransfer) {
    if (transfer.state === "interrupted") return t("连接已中断", "Connection lost");
    return byteAmount(transfer.done, transfer.total);
  }

  const queueSections = $derived.by(() => {
    const current = driveStatus.progress?.current ?? [];
    const failed = driveStatus.queue.filter((item) => item.error);
    const inProgress = driveStatus.queue.filter(
      (item) => !item.error && (item.transfer || current.includes(item.key)),
    );
    const upNext = driveStatus.queue.filter((item) => !item.error && !inProgress.includes(item));
    return [
      { label: t("同步中", "Syncing"), items: inProgress, more: 0 },
      { label: t("等待中", "Waiting"), items: upNext.slice(0, 5), more: Math.max(upNext.length - 5, 0) },
      { label: t("失败", "Failed"), items: failed, more: 0 },
    ].filter((section) => section.items.length > 0);
  });

  const lastSyncFormat = $derived(new Intl.DateTimeFormat(uiConfig.locale, {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "numeric",
  }));

  async function refreshSyncStatus() {
    syncAuthenticated = await invoke<boolean>("sync_authenticated");
    const cfg = await invoke<OAuthConfigInfo>("sync_oauth_config_get");
    oauthConfig = cfg;
    if (!oauthClientIdDraft && cfg.clientId) {
      oauthClientIdDraft = cfg.clientId;
    }
  }

  async function saveOAuthConfig() {
    oauthSaving = true;
    oauthSavedHint = null;
    try {
      oauthConfig = await invoke<OAuthConfigInfo>("sync_oauth_config_save", {
        clientId: oauthClientIdDraft,
        clientSecret: oauthClientSecretDraft,
      });
      oauthClientSecretDraft = "";
      syncAuthenticated = await invoke<boolean>("sync_authenticated");
      oauthSavedHint = () => t("已保存到系统凭据库，现在可以点击连接 Google Drive", "Saved to keyring. You can now connect Google Drive.");
    } catch (e) {
      await message(uiError(e), { title: t("凭据错误", "Error"), kind: "error" });
    } finally {
      oauthSaving = false;
    }
  }

  async function clearOAuthConfig() {
    try {
      oauthConfig = await invoke<OAuthConfigInfo>("sync_oauth_config_clear");
      oauthClientIdDraft = oauthConfig.clientId;
      oauthClientSecretDraft = "";
      syncAuthenticated = await invoke<boolean>("sync_authenticated");
      oauthSavedHint = () => t("已清除自定义凭据", "Custom credentials cleared.");
    } catch (e) {
      await message(uiError(e), { title: t("凭据错误", "Error"), kind: "error" });
    }
  }

  refreshSyncStatus();

  $effect(() => {
    invoke<GoogleDriveSyncStatus>("gdrive_sync_state").then((status) => (driveStatus = status));
    const unlisten = listen<GoogleDriveSyncStatus>("sync://status", ({ payload }) => {
      driveStatus = payload;
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  });

  async function changeEnableSync() {
    saveSyncConfig();
    await configureSync();
    invoke(syncConfig.enableSync ? "gdrive_sync_start" : "gdrive_sync_stop");
  }

  async function connectGoogleDrive() {
    syncConnecting = true;
    try {
      await invoke("sync_connect");
      await refreshSyncStatus();
    } catch (e) {
      await message(uiError(e), { title: t("错误", "Error"), kind: "error" });
    } finally {
      syncConnecting = false;
    }
  }

  async function clearSyncCache() {
    if (!(await ask(t("将清除缓存的文件夹 ID 和书籍封面。", "This will clear cached folder ids and book covers."), {
      title: t("清除缓存？", "Clear Cache?"),
      kind: "warning",
      okLabel: t("清除", "Clear"),
      cancelLabel: t("取消", "Cancel"),
    }))) return;
    try {
      await invoke("sync_clear_cache");
    } catch (e) {
      await message(uiError(e), { title: t("错误", "Error"), kind: "error" });
    }
  }

  async function downloadAllBooks() {
    if (!(await ask(t(`将从 Google Drive 下载 ${driveStatus.missingBooks} 本书。`, `This will download ${driveStatus.missingBooks} book(s) from Google Drive.`), {
      title: t("下载全部书籍？", "Download All Books?"),
      okLabel: t("下载", "Download"),
      cancelLabel: t("取消", "Cancel"),
    }))) return;
    invoke("gdrive_download_all");
  }

  async function signOutSync() {
    if (!(await ask(t("退出登录将清除授权令牌、缓存的文件夹 ID 和书籍封面。", "Signing out will clear authorization tokens, cached folder ids and book covers."), {
      title: t("退出登录？", "Sign out?"),
      kind: "warning",
      okLabel: t("确认", "Confirm"),
      cancelLabel: t("取消", "Cancel"),
    }))) return;
    try {
      await invoke("sync_disconnect");
    } catch (e) {
      await message(uiError(e), { title: t("错误", "Error"), kind: "error" });
    }
    await refreshSyncStatus();
  }

  type BindingKey = "scanModifier" | "entryScrollModifier" | (typeof readerHotkeys)[number]["key"];
  let bindingKey = $state<BindingKey | null>(null);
  let bindingError = $state<(() => string) | null>(null);

  function startBinding(key: BindingKey, button: HTMLButtonElement) {
    button.focus();
    bindingKey = key;
    bindingError = null;
  }

  function onBindKeydown(e: KeyboardEvent) {
    if (!bindingKey) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.repeat || e.isComposing) return;
    const navigation = bindingKey === "previousEntry" || bindingKey === "nextEntry";
    const modifier = ["Shift", "Control", "Alt", "Meta"].includes(e.key);
    if (navigation && modifier) return;
    if (bindingKey === "entryScrollModifier" && !modifier && e.key !== "Escape") {
      bindingError = () => t("请按下修饰键。", "Press a modifier key.");
      return;
    }
    if (!navigation && bindingKey !== "scanModifier" && bindingKey !== "entryScrollModifier" && (e.ctrlKey || e.altKey || e.metaKey || modifier)) {
      bindingError = () => t("此操作不能使用修饰键。", "Modifier keys are not allowed for this action.");
      return;
    }
    const key = e.key === "Escape" ? "" : navigation ? keyboardHotkey(e) : normalizeHotkey(e.key);
    if (navigation && (e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "f") {
      bindingError = () => t("该快捷键已预留给搜索。", "Reserved for search.");
      return;
    }
    if (key === "F11") {
      bindingError = () => t("该快捷键已预留给全屏。", "Reserved for fullscreen.");
      return;
    }
    const conflict = [
      { key: "scanModifier" as const, label: "Scan Modifier" },
      { key: "entryScrollModifier" as const, label: "Entry Scroll Modifier" },
      ...readerHotkeys,
    ]
      .find((binding) => key && binding.key !== bindingKey && hotkeyConfig[binding.key] === key);
    if (conflict) {
      bindingError = () => t(`已用于“${uiLabel(conflict.label)}”。`, `Already used by ${conflict.label}.`);
      return;
    }
    hotkeyConfig[bindingKey] = key;
    saveHotkeyConfig();
    bindingKey = null;
    bindingError = null;
  }

  function onBindMouse(e: MouseEvent) {
    if (!bindingKey || bindingKey === "entryScrollModifier" || e.button === 0) return;
    const key = mouseButtonTokens[e.button];
    if (!key) return;
    e.preventDefault();
    e.stopPropagation();
    const usedByClickLookup = key === clickLookupTokens[hotkeyConfig.clickLookup];
    if (usedByClickLookup && bindingKey !== "scanModifier") {
      bindingError = () => t("此按键已用于点击查词。", "Already used by Scan on Click.");
      return;
    }
    const conflict = [{ key: "scanModifier" as const, label: "Scan Modifier" }, ...readerHotkeys].find(
      (binding) => binding.key !== bindingKey && hotkeyConfig[binding.key] === key,
    );
    if (conflict) {
      bindingError = () => t(`已用于“${uiLabel(conflict.label)}”。`, `Already used by ${conflict.label}.`);
      return;
    }
    if (usedByClickLookup) hotkeyConfig.clickLookup = "off";
    hotkeyConfig[bindingKey] = key;
    saveHotkeyConfig();
    bindingKey = null;
    bindingError = null;
  }

  function onClickLookupChange() {
    if (hotkeyConfig.scanModifier === clickLookupTokens[hotkeyConfig.clickLookup]) hotkeyConfig.scanModifier = "Shift";
    saveHotkeyConfig();
  }

  type DictionaryType = "term" | "frequency" | "pitch" | "kanji";
  type DictionaryCategory = "none" | "monolingual" | "bilingual" | "exclude";

  type DictionaryInfo = {
    title: string;
    revision: string;
    fileName: string;
    isEnabled: boolean;
    order: number;
    category: DictionaryCategory;
    isUpdatable: boolean;
  };

  type DictionaryLists = {
    term: DictionaryInfo[];
    frequency: DictionaryInfo[];
    pitch: DictionaryInfo[];
    kanji: DictionaryInfo[];
  };

  type ImportSummary = {
    imported: string[];
    failed: string[];
  };

  let selected = $state<DictionaryType>("term");
  let dictionaries = $state<DictionaryLists>({ term: [], frequency: [], pitch: [], kanji: [] });
  let importing = $state(false);
  let error = $state<string | (() => string)>("");
  let hasStrokeOrderFont = $state(false);
  let cssFonts = $state<string[]>([]);
  let cssEditor = $state<HTMLTextAreaElement>();
  let downloadingStrokeOrderFont = $state(false);
  let hachidoriDictionaries = $state<DictionaryLists | null>(null);
  let connectingHachidori = $state(false);
  const effectiveHachidori = $derived(activeProfile.id === "ja" && dictConfig.useHachidori);
  const shownDictionaries = $derived(
    effectiveHachidori
      ? (hachidoriDictionaries ?? { term: [], frequency: [], pitch: [], kanji: [] })
      : dictionaries,
  );
  const termTitles = $derived(shownDictionaries.term.map((dict) => dict.title));
  const frequencyTitles = $derived(
    shownDictionaries.frequency.filter((dict) => dict.isEnabled).map((dict) => dict.title),
  );
  const usesFrequencyDictionary = $derived(
    frequencySortOrder(activeProfile.id) === "Ascending" || frequencySortOrder(activeProfile.id) === "Descending",
  );

  $effect(() => {
    if (tab && effectiveHachidori) refreshHachidori();
  });

  $effect(() => {
    const unlisten = listen("hachidori://changed", () => {
      if (effectiveHachidori) refreshHachidori();
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  });

  $effect(() => {
    const profile = activeProfile.id;
    refresh();
    loadAnki();
    loadCollapsedDictionaries(profile);
  });

  $effect(() => {
    if (tab === "dictionaries") {
      invoke<{ name: string }[]>("list_fonts").then((fonts) => {
        cssFonts = [...defaultFonts, ...fonts.map((font) => font.name)];
        hasStrokeOrderFont = fonts.some((font) => font.name === "KanjiStrokeOrders_v4.005");
      });
    }
  });

  async function downloadStrokeOrderFont() {
    if (!(await ask(t("将下载并自动导入汉字笔顺字体（17 MB）。", "This will download and automatically import the kanji stroke order font (17 MB)"), {
      title: t("下载字体", "Download Font"),
      okLabel: t("下载", "Download"),
      cancelLabel: t("取消", "Cancel"),
    }))) return;
    downloadingStrokeOrderFont = true;
    error = "";
    try {
      await invoke("download_stroke_order_font");
      hasStrokeOrderFont = true;
      cssFonts = [...cssFonts, "KanjiStrokeOrders_v4.005"];
    } catch {
      error = () => t("笔顺字体下载失败", "Failed to download the stroke order font");
    } finally {
      downloadingStrokeOrderFont = false;
    }
  }

  function insertCSS(text: string) {
    const editor = cssEditor!;
    editor.setRangeText(text, editor.selectionStart, editor.selectionEnd, "end");
    dictConfig.customCSS = editor.value;
    saveDictConfig();
    editor.focus();
  }

  async function refreshHachidori() {
    connectingHachidori = true;
    hachidoriDictionaries = await invoke("list_hachidori_dictionaries");
    connectingHachidori = false;
  }

  async function changeUseHachidori() {
    saveDictConfig();
    await setHachidori();
    if (ankiReachable) await refreshAnkiData(ankiGeneration, true);
  }

  async function connectHachidori() {
    await setHachidori();
    await refreshHachidori();
  }

  function setFrequencySortOrder(order: FrequencySortOrder) {
    if (activeProfile.id === "en") dictConfig.enFrequencySortOrder = order;
    else dictConfig.frequencySortOrder = order;
  }

  function setFrequencySortDictionary(title: string) {
    if (activeProfile.id === "en") dictConfig.enFrequencySortDictionary = title;
    else if (effectiveHachidori) dictConfig.hachidoriFrequencySortDictionary = title;
    else dictConfig.frequencySortDictionary = title;
  }

  function changeFrequencySortOrder() {
    if (usesFrequencyDictionary && !frequencyTitles.includes(frequencySortDictionary(activeProfile.id))) {
      setFrequencySortDictionary(frequencyTitles[0] ?? "");
    }
    saveDictConfig();
  }

  let anki = $state<AnkiSettings | null>(null);
  let ankiUrl = $state("");
  let ankiApiKey = $state("");
  let connecting = $state(false);
  let ankiReachable = $state(false);
  let ankiError = $state<string | (() => string)>("");
  let backupBusy = $state<BackupFolder | null>(null);
  let backupError = $state("");
  let audioNameInput = $state("");
  let audioUrlInput = $state("");
  const localAudioName = $derived(anki?.localAudioPath?.split(/[\\/]/).pop() || t("数据库", "database"));
  const localAudioUrl = "local-audio://get/?term={term}&reading={reading}";
  const localAudioAddonUrl = "http://127.0.0.1:5050/?term={term}&reading={reading}";
  const localAudioType = $derived(
    anki?.audioSources.some((source) => source.url === localAudioAddonUrl) ? "anki"
      : anki?.audioSources.some((source) => source.url === localAudioUrl) ? "database"
      : "none",
  );

  const maxFormats = 3;

  const handlebars: { name: string; advanced?: boolean }[] = [
    { name: "{expression}" },
    { name: "{reading}" },
    { name: "{ipa}" },
    { name: "{furigana}", advanced: true },
    { name: "{furigana-plain}" },
    { name: "{audio}" },
    { name: "{glossary}" },
    { name: "{glossary-brief}", advanced: true },
    { name: "{glossary-no-dictionary}", advanced: true },
    { name: "{glossary-first}" },
    { name: "{glossary-first-brief}", advanced: true },
    { name: "{glossary-first-no-dictionary}", advanced: true },
    { name: "{monolingual-definition}", advanced: true },
    { name: "{monolingual-definition-brief}", advanced: true },
    { name: "{monolingual-definition-no-dictionary}", advanced: true },
    { name: "{bilingual-definition}", advanced: true },
    { name: "{bilingual-definition-brief}", advanced: true },
    { name: "{bilingual-definition-no-dictionary}", advanced: true },
    { name: "{monolingual-definition-fallback}", advanced: true },
    { name: "{monolingual-definition-fallback-brief}", advanced: true },
    { name: "{monolingual-definition-fallback-no-dictionary}", advanced: true },
    { name: "{bilingual-definition-fallback}", advanced: true },
    { name: "{bilingual-definition-fallback-brief}", advanced: true },
    { name: "{bilingual-definition-fallback-no-dictionary}", advanced: true },
    { name: "{selected-glossary}" },
    { name: "{selected-glossary-brief}", advanced: true },
    { name: "{selected-glossary-no-dictionary}", advanced: true },
    { name: "{selected-sense}" },
    { name: "{popup-selection-text}" },
    { name: "{sentence}" },
    { name: "{short-sentence}" },
    { name: "{cloze-prefix}", advanced: true },
    { name: "{cloze-body}", advanced: true },
    { name: "{cloze-suffix}", advanced: true },
    { name: "{frequencies}" },
    { name: "{frequency-harmonic-rank}" },
    { name: "{pitch-accent-positions}" },
    { name: "{pitch-accent-categories}" },
    { name: "{pitch-accent-graphs}" },
    { name: "{pitch-accent-graphs-first}", advanced: true },
    { name: "{document-title}" },
    { name: "{book-cover}" },
    { name: "{sasayaki-cue}" },
    { name: "{sasayaki-cue-audio}" },
    { name: "{sasayaki-cue-prefix}", advanced: true },
    { name: "{sasayaki-cue-body}", advanced: true },
    { name: "{sasayaki-cue-suffix}", advanced: true },
    { name: "{sasayaki-audio}" },
  ];

  const fallbackOptions = [
    "{glossary-first}",
    "{monolingual-definition}",
    "{bilingual-definition}",
    "{monolingual-definition-fallback}",
    "{bilingual-definition-fallback}",
  ];

  const availableHandlebars = $derived.by(() => {
    const showAll = anki?.showAllHandlebars ?? false;
    const options = handlebars.filter((h) => showAll || !h.advanced).map((h) => h.name);
    for (const title of termTitles) {
      options.push(`{single-glossary-${title}}`);
      if (showAll) {
        options.push(`{single-glossary-${title}-brief}`);
        options.push(`{single-glossary-${title}-no-dictionary}`);
      }
    }
    return options;
  });

  const labels: Record<DictionaryType, string> = $derived({
    term: t("词条", "Term"),
    frequency: t("词频", "Frequency"),
    pitch: t("音调", "Pitch"),
    kanji: t("汉字", "Kanji"),
  });

  const visible = $derived(shownDictionaries[selected]);

  const updatableTitles = $derived.by(() => {
    const titles: string[] = [];
    for (const kind of Object.keys(labels) as DictionaryType[]) {
      for (const dict of dictionaries[kind]) {
        if (dict.isUpdatable && !titles.includes(dict.title)) titles.push(dict.title);
      }
    }
    return titles;
  });

  const updateMessage = $derived(
    `${t("将检查并安装以下词典的更新：", "This will check for and install updates for these dictionaries:")}\n${updatableTitles.join("\n")}`,
  );

  const lastUpdate = $derived(
    dictConfig.lastDictionaryUpdate === null
      ? t("从未更新", "Never")
      : new Date(dictConfig.lastDictionaryUpdate).toLocaleString(uiConfig.locale),
  );

  function updateStatus(status: string) {
    return status
      .replace(/^Checking /, t("正在检查 ", "Checking "))
      .replace(/^Downloading /, t("正在下载 ", "Downloading "))
      .replace(/^Importing /, t("正在导入 ", "Importing "));
  }

  async function runUpdate() {
    error = "";
    try {
      const summary = await updateDictionaries();
      if (summary?.failed.length) error = summary.failed.join("\n");
    } catch (err) {
      error = String(err);
    }
    await refresh();
  }

  async function refresh() {
    dictionaries = await invoke<DictionaryLists>("list_dictionaries");
  }

  type BackupFolder = "Books" | "Dictionaries";

  function backupFileName(folder: BackupFolder) {
    const date = new Date();
    const pad = (value: number) => String(value).padStart(2, "0");
    return `${folder}_${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}_${pad(date.getHours())}-${pad(date.getMinutes())}-${pad(date.getSeconds())}.hoshi`;
  }

  async function backupStorage(folder: BackupFolder) {
    const destination = await save({
      defaultPath: backupFileName(folder),
      filters: [{ name: t("Hoshi 备份", "Hoshi Backup"), extensions: ["hoshi"] }],
    });
    if (!destination) return;
    backupBusy = folder;
    backupError = "";
    try {
      await invoke("backup_folder", { folder, destination });
    } catch (error) {
      backupError = String(error);
    } finally {
      backupBusy = null;
    }
  }

  async function restoreStorage(folder: BackupFolder) {
    const selected = await open({
      multiple: false,
      filters: [{ name: t("Hoshi 备份", "Hoshi Backup"), extensions: ["hoshi"] }],
    });
    if (!selected) return;
    backupBusy = folder;
    backupError = "";
    try {
      await invoke("restore_folder", { folder, path: selected });
      if (folder === "Books") {
        invoke("gdrive_sync_start");
        await onReload();
      } else {
        await refresh();
        await loadCollapsedDictionaries();
      }
    } catch (error) {
      if (folder === "Books") {
        syncConfig.enableSync = false;
        saveSyncConfig();
        await configureSync();
        invoke("gdrive_sync_start");
      }
      backupError = String(error);
    } finally {
      backupBusy = null;
    }
  }

  let ankiGeneration = 0;

  async function loadAnki() {
    const generation = ++ankiGeneration;
    const profile = activeProfile.id;
    anki = null;
    ankiReachable = false;
    ankiError = "";
    selectedFormatId = null;
    connecting = false;
    const loaded = await invoke<AnkiSettings>("anki_get_settings", { profile });
    if (generation !== ankiGeneration || loaded.profile !== activeProfile.id) return;
    anki = loaded;
    ankiUrl = loaded.url ?? "";
    ankiApiKey = loaded.apiKey ?? "";
    if (!loaded.disabled) await refreshAnkiData(generation, true);
  }

  async function refreshAnkiData(generation: number, useCached = false) {
    if (generation !== ankiGeneration || !anki || anki.profile !== activeProfile.id) return;
    const profile = anki.profile;
    try {
      const reachable = (useCached && await invoke<boolean>("anki_reachable")) ||
        await invoke<boolean>("anki_ping");
      if (generation !== ankiGeneration || profile !== activeProfile.id) return;
      ankiReachable = reachable;
      if (!reachable) {
        if (connecting) ankiError = () => t("无法连接到 AnkiConnect", "Could not connect to AnkiConnect");
        return;
      }
      const updated = await invoke<AnkiSettings>("anki_fetch", { profile });
      if (generation !== ankiGeneration || updated.profile !== activeProfile.id) return;
      anki = updated;
      ankiError = "";
    } catch (err) {
      if (generation !== ankiGeneration) return;
      ankiReachable = false;
      ankiError = String(err);
    }
  }

  async function saveAnki() {
    if (!anki || anki.profile !== activeProfile.id) return;
    anki.url = ankiUrl.trim() || null;
    anki.apiKey = ankiApiKey.trim() || null;
    await invoke("anki_save_settings", { config: $state.snapshot(anki) });
  }

  async function changeAnkiDisabled() {
    const generation = ankiGeneration;
    await saveAnki();
    await refreshAnkiData(generation);
  }

  async function connectAnki() {
    if (!anki) return;
    const generation = ankiGeneration;
    connecting = true;
    ankiError = "";
    try {
      await saveAnki();
      await refreshAnkiData(generation);
    } catch (err) {
      if (generation === ankiGeneration) ankiError = String(err);
    } finally {
      if (generation === ankiGeneration) connecting = false;
    }
  }

  async function saveAndAutofill(formatId: string) {
    if (!anki || anki.profile !== activeProfile.id) return;
    const generation = ankiGeneration;
    const profile = anki.profile;
    await saveAnki();
    const updated = await invoke<AnkiSettings>("anki_autofill_fields", { formatId, profile });
    if (generation === ankiGeneration && updated.profile === activeProfile.id) anki = updated;
  }

  function noteTypeFields(format: AnkiCardFormat): string[] {
    return (
      anki?.availableNoteTypes.find((n) => n.name === format.selectedNoteType)?.fields ?? []
    );
  }

  let selectedFormatId = $state<string | null>(null);
  const cardFormats = $derived(
    (effectiveHachidori ? anki?.hachidoriCardFormats : anki?.cardFormats) ?? [],
  );
  const activeFormat = $derived(
    cardFormats.find((f) => f.id === selectedFormatId) ?? cardFormats[0] ?? null,
  );

  const duplicateBehaviorLabels = $derived({
    prevent: t("阻止添加", "Prevent"),
    add: t("仍然添加", "Add"),
    overwrite: t("覆盖", "Overwrite"),
  } as const);

  const duplicateScopeLabels = $derived({
    collection: t("整个集合", "Collection"),
    deck: t("牌组", "Deck"),
    deckroot: t("顶层牌组", "Deck Root"),
  } as const);

  const formatIcons = [
    "plus-square",
    "plus-square-small",
    "plus-circle",
    "plus-circle-small",
    "plus-diamond",
    "plus-diamond-small",
  ];

  function formatName(name: string) {
    return name === "Default" ? t("默认", "Default") : name;
  }

  async function addCardFormat() {
    if (!anki) return;
    const id = crypto.randomUUID();
    cardFormats.push({
      id,
      name: `${t("制卡方案", "Format")} ${cardFormats.length + 1}`,
      selectedDeck:
        anki.availableDecks.find((d) => d.toLowerCase() !== "default") ??
        anki.availableDecks[0] ??
        null,
      selectedNoteType: anki.availableNoteTypes[0]?.name ?? null,
      fieldMappings: {},
      tags: "hoshi",
      icon: "plus-square",
    });
    selectedFormatId = id;
    await saveAndAutofill(id);
  }

  async function deleteCardFormat(format: AnkiCardFormat) {
    if (!anki) return;
    const name = format.name ? `"${formatName(format.name)}"` : t("此制卡方案", "this card format");
    if (!(await ask(t(`删除${name}？`, `Delete ${name}?`), { kind: "warning", okLabel: t("删除", "Delete"), cancelLabel: t("取消", "Cancel") }))) return;
    const index = cardFormats.findIndex((f) => f.id === format.id);
    if (index < 0) return;
    cardFormats.splice(index, 1);
    if (selectedFormatId === format.id) selectedFormatId = null;
    saveAnki();
  }

  async function modelChanged(format: AnkiCardFormat) {
    format.fieldMappings = {};
    await saveAndAutofill(format.id);
  }

  function setMapping(format: AnkiCardFormat, field: string, value: string) {
    const trimmed = value.trim();
    if (trimmed) format.fieldMappings[field] = value;
    else delete format.fieldMappings[field];
    saveAnki();
  }

  function pickHandlebar(
    format: AnkiCardFormat,
    field: string,
    value: string,
    e: MouseEvent & { currentTarget: HTMLElement },
  ) {
    setMapping(format, field, value);
    (document.activeElement as HTMLElement | null)?.blur();
  }

  type FallbackKey = "selectedGlossaryFallback" | "popupSelectionTextFallback";

  function pickFallback(key: FallbackKey, value: string) {
    if (!anki) return;
    anki[key] = value;
    saveAnki();
    (document.activeElement as HTMLElement | null)?.blur();
  }

  const categoryLabels: Record<DictionaryCategory, string> = $derived({
    none: t("无", "None"),
    monolingual: t("单语", "Monolingual"),
    bilingual: t("双语", "Bilingual"),
    exclude: t("排除", "Exclude"),
  });
  const dictionaryCategories = $derived(Object.keys(categoryLabels) as DictionaryCategory[]);

  async function setDictionaryCategory(dict: DictionaryInfo, category: DictionaryCategory) {
    if (dict.category === category) return;
    dict.category = category;
    await invoke("set_dictionary_category", {
      fileName: dict.fileName,
      title: dict.title,
      category,
    });
  }

  let collapsedDialog = $state<HTMLDialogElement | null>(null);
  let categorizeDialog = $state<HTMLDialogElement | null>(null);
  let updateDialog = $state<HTMLDialogElement | null>(null);
  let transfersDialog = $state<HTMLDialogElement | null>(null);

  function addAudioSource() {
    if (!anki) return;
    const url = audioUrlInput.trim();
    const name = audioNameInput.trim();
    if (!url || !name || anki.audioSources.some((s) => s.url === url)) return;
    anki.audioSources.push({ name, url, isEnabled: true });
    audioNameInput = "";
    audioUrlInput = "";
    saveAnki();
  }

  const collapseModes: CollapseMode[] = ["Expand All", "Collapse All", "Custom"];

  function toggleCollapsedDictionary(title: string) {
    const list = dictConfig.collapsedDictionaries;
    const at = list.indexOf(title);
    if (at >= 0) list.splice(at, 1);
    else list.push(title);
    saveDictConfig();
    saveCollapsedDictionaries(activeProfile.id);
  }

  function deleteAudioSource(url: string) {
    if (!anki) return;
    anki.audioSources = anki.audioSources.filter((s) => s.url !== url);
    saveAnki();
  }

  async function changeLocalAudioType(type: string) {
    const config = anki!;
    const index = config.audioSources.findIndex((source) => source.url === localAudioUrl || source.url === localAudioAddonUrl);
    const isEnabled = config.audioSources[index]?.isEnabled ?? true;
    config.audioSources = config.audioSources.filter((source) => source.url !== localAudioUrl && source.url !== localAudioAddonUrl);
    config.enableLocalAudio = type !== "none";
    if (config.enableLocalAudio) {
      config.audioSources.splice(Math.max(index, 0), 0, {
        name: "Local",
        url: type === "anki" ? localAudioAddonUrl : localAudioUrl,
        isEnabled,
      });
    }
    await saveAnki();
  }

  async function selectLocalAudio() {
    if (!anki) return;
    const generation = ankiGeneration;
    const result = await open({
      filters: [{ name: t("音频数据库", "Audio Database"), extensions: ["db"] }],
    });
    if (!result || generation !== ankiGeneration) return;
    anki.localAudioPath = result;
    await changeLocalAudioType("database");
  }

  async function removeLocalAudio() {
    if (!anki) return;
    anki.localAudioPath = null;
    anki.enableLocalAudio = false;
    anki.audioSources = anki.audioSources.filter((s) => s.url !== localAudioUrl);
    await saveAnki();
  }

  const audioSort = new Sortable({ list: () => anki?.audioSources ?? [], commit: saveAnki });

  $effect(() => {
    const timer = setInterval(async () => {
      if (tab !== "anki" || !anki || anki.disabled || ankiReachable) return;
      await refreshAnkiData(ankiGeneration);
    }, 15000);
    return () => clearInterval(timer);
  });

  async function importZip() {
    const paths = await open({
      multiple: true,
      filters: [{ name: t("Yomitan 词典", "Yomitan Dictionary"), extensions: ["zip"] }],
    });
    if (!paths) return;
    importing = true;
    error = "";
    try {
      const summary = await invoke<ImportSummary>("import_dictionaries", { paths });
      await refresh();
      if (summary.failed.length) error = summary.failed.join("\n");
    } catch (err) {
      error = String(err);
    } finally {
      importing = false;
    }
  }

  async function setEnabled(dict: DictionaryInfo, enabled: boolean) {
    dict.isEnabled = enabled;
    await invoke("set_dictionary_enabled", {
      kind: selected,
      fileName: dict.fileName,
      enabled,
    });
    await refresh();
  }

  async function deleteDictionary(dict: DictionaryInfo) {
    if (!(await ask(t(`删除词典“${dict.title}”？`, `Delete "${dict.title}"?`), { kind: "warning", okLabel: t("删除", "Delete"), cancelLabel: t("取消", "Cancel") }))) return;
    await invoke("delete_dictionary", { kind: selected, fileName: dict.fileName });
    await loadCollapsedDictionaries();
    await refresh();
  }

  async function commitDictOrder() {
    await invoke("reorder_dictionaries", {
      kind: selected,
      fileNames: dictionaries[selected].map((d) => d.fileName),
    });
    await refresh();
  }

  const dictSort = new Sortable({ list: () => dictionaries[selected], commit: commitDictOrder });

  refresh();
</script>

{#snippet cssMenu(Icon: typeof BookA, label: string, items: string[], snippet: (item: string) => string)}
  <div class="dropdown" use:dropdownFlip>
    <div tabindex="0" role="button" class="btn btn-ghost btn-sm gap-1.5 font-normal">
      <Icon class="size-4" />
      {label}
      <ChevronDown class="size-3.5 text-base-content/50" />
    </div>
    <ul tabindex="-1" class="dropdown-content menu z-30 my-1 max-h-72 w-56 flex-nowrap overflow-x-hidden overflow-y-auto overscroll-contain rounded-box border border-base-300 bg-base-100 p-1 shadow-lg">
      {#each items as item (item)}
        <li><button class="block truncate" onclick={() => insertCSS(snippet(item))}>{item}</button></li>
      {/each}
    </ul>
  </div>
{/snippet}

{#snippet fallbackField(label: string, key: FallbackKey)}
  {#if anki}
    <div class="grid gap-1.5">
      <span class="text-sm font-medium">{label} {t("后备值", "Fallback")}</span>
      <div class="join w-full">
        <input
          class="input join-item w-full"
          bind:value={anki[key]}
          onchange={saveAnki}
          placeholder={t("无", "None")}
        />
        <div class="dropdown dropdown-end" use:dropdownFlip>
          <div
            tabindex="0"
            role="button"
            class="btn join-item btn-square"
          >
            <ChevronDown class="size-4" />
          </div>
          <ul
            tabindex="-1"
            class="dropdown-content menu z-30 my-1 w-72 rounded-box border border-base-300 bg-base-100 p-1 shadow-lg"
          >
            <li>
              <button onclick={() => pickFallback(key, "")}>{t("无", "None")}</button>
            </li>
            <div class="divider my-0"></div>
            {#each fallbackOptions as option (option)}
              <li>
                <button
                  class="font-mono text-xs"
                  onclick={() => pickFallback(key, option)}
                >
                  {option}
                </button>
              </li>
            {/each}
          </ul>
        </div>
      </div>
    </div>
  {/if}
{/snippet}

<svelte:window
  onkeydowncapture={onBindKeydown}
  onmousedowncapture={onBindMouse}
  oncontextmenucapture={(e) => bindingKey && e.preventDefault()}
/>

<div class="flex h-full flex-col bg-base-100">
  <PageHeader title={tabLabel} />

  <main class="min-h-0 flex-1 overflow-y-auto">
    <div class="mx-auto flex max-w-2xl flex-col gap-6 p-6">
      {#if tab === "appearance"}
        <Appearance />
      {:else if tab === "about"}
        <About />
      {:else if tab === "dictionaries"}
        <div class="card border border-base-300 bg-base-100">
          <div class="card-body flex-row items-center justify-between gap-3 py-3">
            <div>
              <p class="text-sm font-medium">{t("词典配置（各语言独立启用和排序）", "Language Profile")}</p>
              <p class="text-xs text-base-content/60">
                {activeProfile.id === "en"
                  ? t("正在配置英语词典和查词引擎", "Configuring English dictionaries & lookup")
                  : t("正在配置日语词典和查词引擎", "Configuring Japanese dictionaries & lookup")}
              </p>
            </div>
            <div class="join">
              <button
                class="btn join-item btn-sm {activeProfile.id === 'ja' ? 'btn-active' : ''}"
                onclick={() => switchProfile("ja")}
              >
                日本語
              </button>
              <button
                class="btn join-item btn-sm {activeProfile.id === 'en' ? 'btn-active' : ''}"
                onclick={() => switchProfile("en")}
              >
                English
              </button>
            </div>
          </div>
        </div>
        <div class="card border border-base-300 bg-base-100">
          <div class="card-body gap-4">
            <div class="flex items-center justify-between">
              <h2 class="card-title text-base">{t("词典", "Dictionaries")}</h2>
              {#if !effectiveHachidori}
                <button
                  class="btn btn-neutral btn-sm btn-square"
                  title={t("导入词典", "Import dictionaries")} onclick={importZip}
                  disabled={importing}
                >
                  <Plus class="size-4" />
                </button>
              {/if}
            </div>

            {#if activeProfile.id === "ja"}
              <div class="flex items-center justify-between gap-4">
                <span class="text-sm">
                  {t("使用", "Use")}
                  <button
                    class="link"
                    onclick={() => invoke("open_external", { url: "https://github.com/bee-san/hachidori-anki" })}
                  >{t("Hachidori 中继", "Hachidori Relay")}</button>
                </span>
                <input
                  type="checkbox"
                  class="toggle toggle-primary toggle-sm"
                  bind:checked={dictConfig.useHachidori}
                  onchange={changeUseHachidori}
                />
              </div>
              {#if effectiveHachidori}
                <div class="grid gap-1.5">
                  <div class="flex items-center justify-between gap-3">
                    <label class="text-sm font-medium" for="hachidori-address">{t("地址", "Address")}</label>
                    <span class="text-xs text-base-content/60">
                      {connectingHachidori ? t("正在连接", "Connecting") : hachidoriDictionaries ? t("已连接", "Connected") : t("未连接", "Not connected")}
                    </span>
                  </div>
                  <div class="join w-full">
                    <input
                      id="hachidori-address"
                      type="text"
                      class="input join-item w-full"
                      placeholder="127.0.0.1"
                      bind:value={dictConfig.hachidoriAddress}
                      onchange={saveDictConfig}
                    />
                    <button class="btn join-item" onclick={connectHachidori} disabled={connectingHachidori}>
                      {t("连接", "Connect")}
                    </button>
                  </div>
                </div>
              {/if}
            {/if}

            {#if shownDictionaries.kanji.length > 0}
              <button
                class="btn btn-outline btn-sm self-start"
                disabled={downloadingStrokeOrderFont || hasStrokeOrderFont}
                onclick={downloadStrokeOrderFont}
              >
                {#if downloadingStrokeOrderFont}
                  <span class="loading loading-xs loading-spinner"></span>
                  {t("正在下载笔顺字体", "Downloading Stroke Order Font")}
                {:else}
                  {t("下载笔顺字体", "Download Stroke Order Font")}
                {/if}
              </button>
            {/if}

            <div class="tabs tabs-border">
              {#each Object.keys(labels) as key (key)}
                <button
                  class="tab {selected === key ? 'tab-active text-primary' : ''}"
                  onclick={() => (selected = key as DictionaryType)}
                >
                  {labels[key as DictionaryType]}
                </button>
              {/each}
            </div>

            {#if visible.length === 0}
              <div class="h-10 rounded-box border border-base-300"></div>
            {:else if effectiveHachidori}
              <ul class="list rounded-box border border-base-300 text-base-content/50">
                {#each visible as dict (dict.fileName)}
                  <li class="list-row items-center">
                    <input
                      type="checkbox"
                      class="toggle toggle-primary toggle-sm"
                      checked={dict.isEnabled}
                      disabled
                    />
                    <div class="min-w-0">
                      <p class="truncate text-sm font-medium">{dict.title}</p>
                      <p class="truncate text-xs">{dict.revision}</p>
                    </div>
                  </li>
                {/each}
              </ul>
            {:else}
              <ul class="list rounded-box border border-base-300" use:dictSort.container>
                {#each visible as dict, index (dict.fileName)}
                  <li
                    class="list-row items-center {dictSort.index === index ? 'opacity-50' : ''}"
                  >
                    <input
                      type="checkbox"
                      class="toggle toggle-primary toggle-sm"
                      checked={dict.isEnabled}
                      onchange={(e) => setEnabled(dict, e.currentTarget.checked)}
                    />
                    <div class="min-w-0">
                      <p class="truncate text-sm font-medium">{dict.title}</p>
                      <p class="truncate text-xs text-base-content/60">
                        {dict.revision || dict.fileName}
                      </p>
                    </div>
                    <button
                      class="btn btn-ghost btn-sm btn-square text-base-content/60 hover:text-error"
                      title={t("删除词典", "Delete dictionary")} onclick={() => deleteDictionary(dict)}
                    >
                      <Trash2 class="size-4" />
                    </button>
                    <span
                      role="button"
                      tabindex="-1"
                      class="cursor-grab touch-none text-base-content/40"
                      onpointerdown={(e) => dictSort.start(index, e)}
                    >
                      <Menu class="size-4" />
                    </span>
                  </li>
                {/each}
              </ul>
            {/if}

            {#if effectiveHachidori && hachidoriDictionaries}
              <p class="text-xs text-base-content/60">{t("可在 Hachidori 中管理词典。", "You can configure your dictionaries in Hachidori.")}</p>
            {/if}

            {#if error}
              <div class="alert alert-error">
                <CircleAlert class="size-4" />
                <pre class="select-text whitespace-pre-wrap font-sans text-sm">{typeof error === "function" ? error() : uiError(error)}</pre>
              </div>
            {/if}
          </div>
        </div>

        {#if updatableTitles.length > 0 && !effectiveHachidori}
          <SettingsSection title={t("更新", "Updates")}>
            <SettingToggle
              label={t("自动更新", "Update Automatically")}
              bind:checked={dictConfig.autoUpdateDictionaries}
              onchange={saveDictConfig}
            />
            {#if dictConfig.autoUpdateDictionaries}
              <SettingRow label={t("更新频率", "Interval")}>
                <select
                  class="select select-sm w-36"
                  bind:value={dictConfig.dictionaryUpdateInterval}
                  onchange={saveDictConfig}
                >
                  {#each dictionaryUpdateIntervals as interval (interval)}
                    <option value={interval}>{uiLabel(interval)}</option>
                  {/each}
                </select>
              </SettingRow>
            {/if}
            <SettingRow label={t("上次更新", "Last Update")}>
              <span class="text-sm text-base-content/60">{lastUpdate}</span>
            </SettingRow>
            <button
              class="btn btn-sm"
              onclick={() => updateDialog?.showModal()}
              disabled={dictionaryUpdate.running}
            >
              {#if dictionaryUpdate.running}
                <span class="loading loading-xs loading-spinner"></span>
                {updateStatus(dictionaryUpdate.status)}
              {:else}
                {t("更新", "Update")}
              {/if}
            </button>
          </SettingsSection>
        {/if}

        <SettingsSection title={t("查词", "Lookup")}>
          <SettingToggle
            label={t("扫描非日语文本", "Scan Non-Japanese Text")}
            bind:checked={dictConfig.scanNonJapaneseText}
            onchange={saveDictConfig}
          />
          <SettingStepper
            label={t("最多显示条数", "Max Results")}
            bind:value={dictConfig.maxResults}
            min={1}
            max={50}
            onchange={saveDictConfig}
          />
          <SettingStepper
            label={t("扫描长度", "Scan Length")}
            bind:value={dictConfig.scanLength}
            min={1}
            max={64}
            onchange={saveDictConfig}
          />
          <SettingRow label={t("词频排序", "Frequency Sorting")}>
            <select
              class="select select-sm w-36"
              bind:value={() => frequencySortOrder(activeProfile.id), setFrequencySortOrder}
              onchange={changeFrequencySortOrder}
            >
              {#each ["Auto", "Ascending", "Descending", "Disabled"] as order (order)}
                <option value={order}>{uiLabel(order)}</option>
              {/each}
            </select>
          </SettingRow>
          {#if usesFrequencyDictionary && frequencyTitles.length > 0}
            <SettingRow label={t("词频词典", "Frequency Dictionary")}>
              <select
                class="select select-sm max-w-64"
                bind:value={() => frequencySortDictionary(activeProfile.id), setFrequencySortDictionary}
                onchange={saveDictConfig}
              >
                {#each frequencyTitles as title (title)}
                  <option value={title}>{title}</option>
                {/each}
              </select>
            </SettingRow>
          {/if}
        </SettingsSection>

        <SettingsSection title={t("词典搜索", "Dictionary Search")}>
          <SettingStepper
            label={t("搜索文字大小", "Search Text Font Size")}
            bind:value={dictConfig.searchTextSize}
            min={12}
            max={48}
            onchange={saveDictConfig}
          />
          <SettingToggle
            label={t("自动切换到日语输入法", "Automatically Switch to Japanese IME")}
            bind:checked={dictConfig.autoSwitchJapaneseIME}
            onchange={() => {
              if (dictConfig.autoSwitchJapaneseIME) dictConfig.convertRomajiToKana = false;
              saveDictConfig();
            }}
          />
          <SettingToggle
            label={t("将罗马字转换为假名", "Convert Romaji to Kana")}
            bind:checked={dictConfig.convertRomajiToKana}
            onchange={() => {
              if (dictConfig.convertRomajiToKana) dictConfig.autoSwitchJapaneseIME = false;
              saveDictConfig();
            }}
          />
        </SettingsSection>

        <SettingsSection title={t("折叠词典", "Collapse Dictionaries")}>
          <SettingRow label={t("模式", "Mode")}>
            <select
              class="select select-sm w-36"
              bind:value={dictConfig.collapseMode}
              onchange={saveDictConfig}
            >
              {#each collapseModes as mode (mode)}
                <option value={mode}>{uiLabel(mode)}</option>
              {/each}
            </select>
          </SettingRow>
          {#if dictConfig.collapseMode !== "Expand All"}
            <SettingToggle
              label={t("展开第一本词典", "Expand First Dictionary")}
              bind:checked={dictConfig.expandFirstDictionary}
              onchange={saveDictConfig}
            />
          {/if}
          {#if dictConfig.collapseMode === "Custom"}
            <button
              class="btn btn-ghost btn-sm -mx-2 justify-between px-2 text-sm font-normal"
              onclick={() => collapsedDialog?.showModal()}
            >
              {t("配置", "Configure")}
              <ChevronRight class="size-4 text-base-content/60" />
            </button>
          {/if}
        </SettingsSection>

        <SettingsSection title={t("显示方式", "Behaviour")}>
          <SettingToggle
            label={t("双栏布局", "Two-Column Layout")}
            bind:checked={dictConfig.twoColumnLayout}
            onchange={saveDictConfig}
          />
          <SettingToggle
            label={t("紧凑释义", "Compact Glossaries")}
            bind:checked={dictConfig.compactGlossaries}
            onchange={saveDictConfig}
          />
          <SettingToggle
            label={t("显示词条标签", "Show Expression Tags")}
            bind:checked={dictConfig.showExpressionTags}
            onchange={saveDictConfig}
          />
          <SettingToggle
            label={t("使用调和平均词频", "Harmonic Frequency")}
            bind:checked={dictConfig.harmonicFrequency}
            onchange={saveDictConfig}
          />
          <SettingToggle
            label={t("合并重复音调", "Deduplicate Pitch Accents")}
            bind:checked={dictConfig.deduplicatePitchAccents}
            onchange={saveDictConfig}
          />
          <SettingToggle
            label={t("紧凑音调", "Compact Pitch Accents")}
            bind:checked={dictConfig.compactPitchAccents}
            onchange={saveDictConfig}
          />
        </SettingsSection>

        <div class="card border border-base-300 bg-base-100">
          <div class="card-body gap-4">
            <div class="flex items-center justify-between">
              <h2 class="card-title text-base">{t("自定义 CSS", "Custom CSS")}</h2>
              <button
                class="btn btn-ghost btn-sm text-error"
                onclick={() => {
                  dictConfig.customCSS = "";
                  saveDictConfig();
                }}
              >
                {t("重置", "Reset")}
              </button>
            </div>
            <div class="rounded-field border border-base-300">
              <div class="flex gap-1 border-b border-base-300 p-1">
                {@render cssMenu(ALargeSmall, t("字体", "Font"), cssFonts, (font) => `font-family: "${font}" !important;`)}
                {#if termTitles.length > 0}
                  {@render cssMenu(BookA, t("选择器", "Selector"), termTitles, (title) => `[data-dictionary="${title}"] {\n    \n}\n`)}
                {/if}
              </div>
              <textarea
                bind:this={cssEditor}
                class="textarea h-40 w-full border-0 bg-transparent font-mono text-xs"
                spellcheck="false"
                bind:value={dictConfig.customCSS}
                onchange={saveDictConfig}
              ></textarea>
            </div>
          </div>
        </div>
      {:else if tab === "audio" && anki}
        <SettingsSection title={t("音频源", "Sources")}>
          <ul class="list rounded-box border border-base-300" use:audioSort.container>
            {#each anki.audioSources as source, index (source.url)}
              <li
                class="list-row items-center {audioSort.index === index ? 'opacity-50' : ''}"
              >
                <input
                  type="checkbox"
                  class="toggle toggle-primary toggle-sm"
                  bind:checked={source.isEnabled}
                  onchange={saveAnki}
                />
                <div class="min-w-0">
                  <p class="truncate text-sm font-medium">{source.url === localAudioAddonUrl || source.url === localAudioUrl ? t("本地", "Local") : source.name}</p>
                  {#if source.url !== localAudioUrl}
                    <p class="truncate text-xs text-base-content/60">{source.url}</p>
                  {/if}
                </div>
                <button
                  class="btn btn-ghost btn-sm btn-square text-base-content/60 hover:text-error"
                  title={t("删除音频源", "Delete audio source")} onclick={() => deleteAudioSource(source.url)}
                  disabled={source.url === localAudioUrl || source.url === localAudioAddonUrl}
                >
                  <Trash2 class="size-4" />
                </button>
                <span
                  role="button"
                  tabindex="-1"
                  class="cursor-grab touch-none text-base-content/40"
                  onpointerdown={(e) => audioSort.start(index, e)}
                >
                  <Menu class="size-4" />
                </span>
              </li>
            {/each}
          </ul>

          <div class="flex items-center gap-2">
            <input class="input w-40" bind:value={audioNameInput} placeholder={t("名称", "Name")} />
            <input class="input flex-1" bind:value={audioUrlInput} placeholder="URL" />
            <button
              class="btn btn-outline btn-square"
              title={t("添加音频源", "Add audio source")} onclick={addAudioSource}
              disabled={!audioNameInput.trim() || !audioUrlInput.trim()}
            >
              <Plus class="size-4" />
            </button>
          </div>

          <div class="flex flex-col gap-2 border-t border-base-300 pt-3">
            <SettingRow label={t("本地音频", "Local Audio")}>
              <select
                class="select select-sm w-40"
                value={localAudioType}
                onchange={(e) => changeLocalAudioType(e.currentTarget.value)}
              >
                <option value="none">{t("无", "None")}</option>
                <option value="anki">{t("Anki 插件", "Anki Addon")}</option>
                <option value="database">{t("数据库", "Database")}</option>
              </select>
            </SettingRow>
            {#if localAudioType === "database"}
              <div class="flex items-center gap-2">
                <button class="btn btn-outline btn-sm" onclick={selectLocalAudio}>{t("选择数据库", "Select Database")}</button>
                {#if anki.localAudioPath}
                  <button class="btn btn-outline btn-error btn-sm" onclick={removeLocalAudio}>
                    {t("移除", "Remove")} {localAudioName}
                  </button>
                {/if}
              </div>
              {#if anki.localAudioPath}
                <p class="truncate text-xs text-base-content/60">{anki.localAudioPath}</p>
              {/if}
            {/if}
          </div>
        </SettingsSection>

        <div class="card border border-base-300 bg-base-100">
          <div class="card-body gap-4">
            <SettingToggle
              label={t("查词时自动播放", "Auto-play on Lookup")}
              bind:checked={anki.audioEnableAutoplay}
              onchange={saveAnki}
            />
            <SettingSlider
              label={t("音量", "Volume")}
              bind:value={anki.audioVolume}
              display={`${Math.round(anki.audioVolume * 100)}%`}
              min={0}
              max={1}
              step={0.01}
              onchange={saveAnki}
            />
          </div>
        </div>
      {:else if tab === "syncing"}
        <SettingsSection title={t("Google Drive 云同步", "Syncing")}>
          <SettingToggle
            label={t("启用云同步", "Enable")}
            bind:checked={syncConfig.enableSync}
            onchange={changeEnableSync}
          />
          <SettingRow label={t("同步服务", "Provider")}>
            <select class="select select-sm w-36" bind:value={syncConfig.syncProvider} onchange={saveSyncConfig}>
              {#each syncProviders as provider (provider.id)}
                <option value={provider.id}>{provider.label}</option>
              {/each}
            </select>
          </SettingRow>
          <p class="text-xs text-base-content/60">
            {t("请使用与手机端 Belldandy 同一 Google Cloud 项目下的桌面应用 OAuth 凭据。Google Drive 可双向同步书籍、进度、高亮、书架和阅读统计。", "Sync your library between Belldandy and Hoshi Reader devices.")}
          </p>
        </SettingsSection>

        <div class="card border border-base-300 bg-base-100">
          <div class="card-body gap-3">
            <div class="flex items-center justify-between gap-2">
              <h3 class="text-sm font-medium">{t("Google Cloud OAuth 凭据", "Google Cloud OAuth Credentials")}</h3>
              <span class="text-xs text-base-content/60">
                {oauthConfig.isCustom
                  ? t("已配置自定义凭据", "Custom configured")
                  : oauthConfig.hasBuiltin
                    ? t("使用内置凭据", "Built-in")
                    : t("未配置", "Not configured")}
              </span>
            </div>
            <label class="flex flex-col gap-1">
              <span class="text-xs text-base-content/60">{t("桌面客户端 ID (Client ID)", "Desktop Client ID")}</span>
              <input
                type="text"
                class="input input-sm w-full font-mono text-xs"
                placeholder="1234567890-xxxx.apps.googleusercontent.com"
                bind:value={oauthClientIdDraft}
              />
            </label>
            <label class="flex flex-col gap-1">
              <span class="text-xs text-base-content/60">
                {t("客户端密钥 (Client Secret)", "Client Secret")} {oauthConfig.hasClientSecret ? t("（已保存，留空则保持不变）", "(saved; leave blank to keep)") : ""}
              </span>
              <input
                type="password"
                class="input input-sm w-full font-mono text-xs"
                placeholder="GOCSPX-..."
                bind:value={oauthClientSecretDraft}
              />
            </label>
            <div class="flex items-center gap-2">
              <button
                class="btn btn-primary btn-sm"
                disabled={oauthSaving || !oauthClientIdDraft.trim()}
                onclick={saveOAuthConfig}
              >
                {oauthSaving ? t("保存中…", "Saving…") : t("保存凭据", "Save Credentials")}
              </button>
              {#if oauthConfig.isCustom}
                <button class="btn btn-ghost btn-sm" onclick={clearOAuthConfig}>
                  {t("清除", "Clear")}
                </button>
              {/if}
            </div>
            {#if oauthSavedHint}
              <p class="text-xs text-success">{oauthSavedHint()}</p>
            {/if}
          </div>
        </div>

        {#if syncConfig.enableSync}
          <div class="card border border-base-300 bg-base-100">
            <div class="card-body gap-3">
              <SettingRow label={t("连接状态", "Status")}>
                <span class="text-sm text-base-content/60">
                  {syncAuthenticated
                    ? (driveStatus.attachPending ? t("需要选择书库合并方式", "Choice needed") : t("已连接", "Connected"))
                    : t("未连接", "Not connected")}
                </span>
              </SettingRow>
              {#if syncAuthenticated}
                <div class="flex items-center gap-2">
                  <button class="btn btn-outline btn-error btn-sm" onclick={clearSyncCache}>
                    {t("清除缓存", "Clear Cache")}
                  </button>
                  <button class="btn btn-outline btn-error btn-sm" onclick={signOutSync}>
                    {t("退出登录", "Sign out")}
                  </button>
                </div>
              {:else}
                <div class="flex items-center gap-2">
                  <button
                    class="btn btn-outline btn-sm"
                    onclick={connectGoogleDrive}
                    disabled={syncConnecting}
                  >
                    {t("连接 Google Drive", "Connect Google Drive")}
                  </button>
                  {#if syncConnecting}
                    <span class="loading loading-spinner loading-xs"></span>
                  {/if}
                </div>
              {/if}
            </div>
          </div>

          {#if syncAuthenticated}
            <div class="card border border-base-300 bg-base-100">
              <div class="card-body gap-3">
                {#if driveStatus.lastSync !== null}
                  <SettingRow label={t("上次同步", "Last Sync")}>
                    <span class="text-sm text-base-content/60">
                      {lastSyncFormat.format(new Date(driveStatus.lastSync))}
                    </span>
                  </SettingRow>
                {/if}
                {#if driveStatus.progress || driveStatus.queue.length > 0}
                  <button
                    class="btn btn-ghost btn-sm -mx-2 h-auto min-h-8 flex-col items-stretch gap-1 px-2 py-1.5 text-sm font-normal"
                    onclick={() => transfersDialog?.showModal()}
                  >
                    <span class="flex items-center justify-between">
                      {t("同步队列", "Queue")}
                      <span class="flex items-center gap-1">
                        {#if driveStatus.progress}
                          <span class="tabular-nums text-base-content/60">
                            {driveStatus.progress.done} / {driveStatus.progress.total}
                          </span>
                        {:else if failedBooks > 0}
                          <span class="text-error">{t(`${failedBooks} 本同步失败`, `${failedBooks} failed`)}</span>
                        {:else}
                          <span class="tabular-nums text-base-content/60">{driveStatus.queue.length}</span>
                        {/if}
                        <ChevronRight class="size-4 text-base-content/60" />
                      </span>
                    </span>
                    {#if driveStatus.progress && flows.length === 0}
                      <progress
                        class="progress w-full"
                        value={driveStatus.progress.done}
                        max={driveStatus.progress.total}
                      ></progress>
                    {/if}
                    {#each flows as { label, flow } (label)}
                      <span class="flex flex-col gap-1 text-xs text-base-content/60">
                        <span class="flex items-center justify-between">
                          {label}
                          <span class="tabular-nums">{byteSpeed(flow.speed)}</span>
                        </span>
                        <progress class="progress w-full" value={flow.done} max={flow.total}></progress>
                        <span class="flex items-center justify-between tabular-nums">
                          {byteAmount(flow.done, flow.total)}
                          <span>{flow.remaining === null ? "" : timeLeft(flow.remaining)}</span>
                        </span>
                      </span>
                    {/each}
                  </button>
                {/if}
                {#if driveStatus.errorMessage}
                  <p class="select-text whitespace-pre-line text-xs text-error">
                    {uiError(driveStatus.errorMessage)}
                  </p>
                {/if}
                <div class="flex items-center gap-2">
                  <button
                    class="btn btn-outline btn-sm"
                    disabled={driveStatus.isSyncing}
                    onclick={() => {
                      attachPrompt.dismissed = false;
                      invoke("gdrive_sync_now");
                    }}
                  >
                    {t("立即同步", "Sync Now")}
                    {#if isChecking}
                      <span class="loading loading-spinner loading-xs"></span>
                    {/if}
                  </button>
                  <button
                    class="btn btn-outline btn-sm"
                    disabled={driveStatus.missingBooks === 0}
                    onclick={downloadAllBooks}
                  >
                    {t("下载全部书籍", "Download All Books")}
                  </button>
                </div>
              </div>
            </div>
          {/if}
        {/if}
      {:else if tab === "sasayaki"}
        <SettingsSection title={t("Sasayaki 有声书", "Sasayaki (Audiobooks)")}>
          <SettingToggle
            label={t("启用", "Enable")}
            bind:checked={sasayakiConfig.enableSasayaki}
            onchange={saveSasayakiConfig}
          />
        </SettingsSection>

        {#if sasayakiConfig.enableSasayaki}
          <SasayakiSettings />
        {/if}
      {:else if tab === "presence"}
        <SettingsSection title={t("Discord 活动状态", "Rich Presence")}>
          <SettingToggle
            label={t("启用", "Enable")}
            bind:checked={discordConfig.richPresence}
            onchange={saveDiscordConfig}
          />
        </SettingsSection>

        {#if discordConfig.richPresence}
          <SettingsSection title={t("显示", "Display")}>
            <SettingToggle
              label={t("显示书名", "Show Book Title")}
              bind:checked={discordConfig.showTitle}
              onchange={saveDiscordConfig}
            />
          </SettingsSection>

          <SettingsSection title={t("统计", "Statistics")}>
            <SettingToggle
              label={t("显示已读字数", "Show Characters Read")}
              bind:checked={discordConfig.showCharacters}
              onchange={saveDiscordConfig}
            />
            <SettingToggle
              label={t("显示阅读速度", "Show Reading Speed")}
              bind:checked={discordConfig.showReadingSpeed}
              onchange={saveDiscordConfig}
            />
          </SettingsSection>

          <SettingsSection title="Sasayaki">
            <SettingToggle
              label={t("显示播放进度", "Show Playback Progress")}
              bind:checked={discordConfig.showPlaybackProgress}
              onchange={saveDiscordConfig}
            />
          </SettingsSection>
        {/if}
      {:else if tab === "backup"}
        {#each ["Books", "Dictionaries"] as const as folder (folder)}
          <SettingsSection title={uiLabel(folder)}>
            <div class="flex gap-2">
              <button
                class="btn btn-outline btn-sm"
                onclick={() => backupStorage(folder)}
                disabled={backupBusy !== null}
              >
                {t("备份", "Backup")}
              </button>
              <button
                class="btn btn-outline btn-sm"
                onclick={() => restoreStorage(folder)}
                disabled={backupBusy !== null}
              >
                {t("恢复", "Restore")}
              </button>
            </div>
            {#if folder === "Dictionaries"}
              <p class="text-xs text-base-content/60">{t("恢复将覆盖现有数据。", "Restoring will overwrite the current collection.")}</p>
            {/if}
          </SettingsSection>
        {/each}

        <SettingsSection title={t("导入到 Fushi", "Export to Fushi")}>
          <FushiExportSection />
        </SettingsSection>

        {#if backupError}
          <div class="alert alert-error">
            <CircleAlert class="size-4" />
            <pre class="select-text whitespace-pre-wrap font-sans text-sm">{uiError(backupError)}</pre>
          </div>
        {/if}
      {:else if tab === "input"}
        <SettingsSection title={t("扫描查词", "Scanning")}>
          <SettingRow label={t("扫描修饰键", "Scan Modifier")}>
            <button
              class="btn btn-sm min-w-24 {bindingKey === 'scanModifier' ? 'btn-active' : ''}"
              onclick={(e) => startBinding("scanModifier", e.currentTarget)}
              onblur={() => (bindingKey = null)}
            >
              {bindingKey === "scanModifier" ? "…" : hotkeyLabel(hotkeyConfig.scanModifier)}
            </button>
          </SettingRow>
          <p class="text-xs text-base-content/60">{t("按 Esc 取消绑定，即可悬停查词。", "Unbind using Esc to scan on hover.")}</p>
          {#if hotkeyConfig.scanModifier === ""}
            <SettingSlider
              label={t("扫描延迟", "Scan Delay")}
              bind:value={hotkeyConfig.scanDelay}
              display={`${hotkeyConfig.scanDelay} ${t("毫秒", "ms")}`}
              min={0}
              max={500}
              step={10}
              onchange={saveHotkeyConfig}
            />
          {/if}
          <SettingRow label={t("点击查词", "Scan on Click")}>
            <select
              class="select select-sm w-36"
              bind:value={hotkeyConfig.clickLookup}
              onchange={onClickLookupChange}
            >
              <option value="off">{t("关闭", "Off")}</option>
              <option value="left">{t("鼠标左键", "Left Click")}</option>
              <option value="right">{t("鼠标右键", "Right Click")}</option>
              <option value="middle">{t("鼠标中键", "Middle Click")}</option>
              <option value="back">{t("鼠标后退键", "Back Button")}</option>
              <option value="forward">{t("鼠标前进键", "Forward Button")}</option>
            </select>
          </SettingRow>
          <SettingToggle
            label={t("鼠标移出时隐藏弹窗", "Hide Popup on Cursor Exit")}
            bind:checked={hotkeyConfig.hidePopupOnCursorExit}
            onchange={saveHotkeyConfig}
          />
          {#if hotkeyConfig.hidePopupOnCursorExit}
            <SettingSlider
              label={t("隐藏延迟", "Hide Delay")}
              bind:value={hotkeyConfig.hidePopupOnCursorExitDelay}
              display={`${hotkeyConfig.hidePopupOnCursorExitDelay} ${t("毫秒", "ms")}`}
              min={0}
              max={1000}
              step={50}
              onchange={saveHotkeyConfig}
            />
          {/if}
        </SettingsSection>
        {#each ["Sasayaki", "Reader", "Popup"] as section}
          <SettingsSection title={uiLabel(section)}>
            {#if section === "Reader"}
              <SettingToggle
                label={t("禁用鼠标滚轮", "Disable Mouse Wheel")}
                bind:checked={hotkeyConfig.disableReaderWheel}
                onchange={saveHotkeyConfig}
              />
            {/if}
            {#each readerHotkeys.filter((binding) => binding.section === section) as binding (binding.key)}
              <SettingRow label={uiLabel(binding.label)}>
                <button
                  class="btn btn-sm min-w-24 {bindingKey === binding.key ? 'btn-active' : ''}"
                  onclick={(e) => startBinding(binding.key, e.currentTarget)}
                  onblur={() => (bindingKey = null)}
                >
                  {bindingKey === binding.key ? "…" : hotkeyLabel(hotkeyConfig[binding.key])}
                </button>
              </SettingRow>
              {#if binding.key === "nextEntry"}
                <SettingRow label={t("切换词条修饰键", "Entry Scroll Modifier")}>
                  <button
                    class="btn btn-sm min-w-24 {bindingKey === 'entryScrollModifier' ? 'btn-active' : ''}"
                    onclick={(e) => startBinding("entryScrollModifier", e.currentTarget)}
                    onblur={() => (bindingKey = null)}
                  >
                    {bindingKey === "entryScrollModifier" ? "…" : hotkeyLabel(hotkeyConfig.entryScrollModifier)}
                  </button>
                </SettingRow>
              {/if}
            {/each}
            {#if section === "Reader"}
              <SettingSlider
                label={t("点击翻页区域", "Page Turn Zones")}
                bind:value={hotkeyConfig.pageClickZone}
                display={hotkeyConfig.pageClickZone ? `${hotkeyConfig.pageClickZone}%` : t("关闭", "Off")}
                min={0}
                max={50}
                step={5}
                onchange={saveHotkeyConfig}
              />
              <SettingToggle
                label={t("竖排时反转方向", "Reverse Direction in Vertical")}
                bind:checked={hotkeyConfig.reversePageVertical}
                onchange={saveHotkeyConfig}
              />
            {/if}
          </SettingsSection>
        {/each}
        {#if bindingError}
          <p class="select-text text-sm text-error">{bindingError()}</p>
        {/if}
      {:else if anki}
        <div class="card border border-base-300 bg-base-100">
          <div class="card-body flex-row items-center justify-between gap-3 py-3">
            <div>
              <p class="text-sm font-medium">{t("Anki 制卡配置（共用连接地址和本地音频）", "Anki Card Profile")}</p>
              <p class="text-xs text-base-content/60">
                {activeProfile.id === "en"
                  ? t("当前：英语（支持 Lapis-EN / {ipa} / {selected-sense} / {short-sentence}）", "Active: English (Lapis-EN / {ipa} / {selected-sense} / {short-sentence})")
                  : t("当前：日语（支持 Lapis / Kiku / Senren）", "Active: Japanese (Lapis / Kiku / Senren)")}
              </p>
            </div>
            <div class="join">
              <button
                class="btn join-item btn-sm {activeProfile.id === 'ja' ? 'btn-active' : ''}"
                onclick={() => switchProfile("ja")}
              >
                日本語
              </button>
              <button
                class="btn join-item btn-sm {activeProfile.id === 'en' ? 'btn-active' : ''}"
                onclick={() => switchProfile("en")}
              >
                English
              </button>
            </div>
          </div>
        </div>
        <SettingsSection title="Anki">
          <SettingRow label={t("启用", "Enable")}>
            <input
              type="checkbox"
              class="toggle toggle-primary toggle-sm"
              checked={!anki.disabled}
              onchange={(e) => {
                anki!.disabled = !e.currentTarget.checked;
                changeAnkiDisabled();
              }}
            />
          </SettingRow>
        </SettingsSection>

        {#if !anki.disabled}
          <div class="card border border-base-300 bg-base-100">
            <div class="card-body gap-3">
              <div class="flex items-center justify-between gap-3">
                <h2 class="card-title text-base">AnkiConnect</h2>
                <span class="text-xs text-base-content/60">
                  {ankiReachable ? t("已连接", "Connected") : t("未连接", "Not connected")}
                </span>
              </div>
              <div class="grid gap-1.5">
                <label class="text-sm font-medium" for="anki-address">{t("服务器地址", "Server URL")}</label>
                <div class="join w-full">
                  <input
                    id="anki-address"
                    type="text"
                    class="input join-item w-full"
                    bind:value={ankiUrl}
                    onchange={saveAnki}
                  />
                  <button class="btn join-item" onclick={connectAnki} disabled={connecting}>
                    {t("连接", "Connect")}
                  </button>
                </div>
              </div>

              <div class="grid gap-1.5">
                <label class="text-sm font-medium" for="anki-key">{t("API 密钥（可选）", "API Key (optional)")}</label>
                <input
                  id="anki-key"
                  type="password"
                  class="input w-full"
                  bind:value={ankiApiKey}
                  onchange={saveAnki}
                />
              </div>

              {#if ankiReachable}
                <SettingToggle
                  label={t("添加卡片后强制同步", "Force Sync on Adding Card")}
                  bind:checked={anki.forceSync}
                  onchange={saveAnki}
                />
              {/if}

              {#if ankiError}
                <p class="select-text text-sm text-error">{typeof ankiError === "function" ? ankiError() : uiError(ankiError)}</p>
              {/if}
            </div>
          </div>

          {#if ankiReachable && anki.availableDecks.length}
            <div class="card border border-base-300 bg-base-100">
              <div class="card-body gap-4">
                <div class="flex items-center justify-between">
                  <h2 class="card-title text-base">{t("制卡方案", "Formats")}</h2>
                  <button
                    class="btn btn-outline btn-sm"
                    onclick={addCardFormat}
                    disabled={cardFormats.length >= maxFormats}
                  >
                    <Plus class="size-4" />
                    {t("添加方案", "Add Format")}
                  </button>
                </div>

                <div class="tabs tabs-border">
                  {#each cardFormats as format (format.id)}
                    <button
                      class="tab {activeFormat?.id === format.id ? 'tab-active text-primary' : ''}"
                      onclick={() => (selectedFormatId = format.id)}
                    >
                      {formatName(format.name) || t("制卡方案", "Format")}
                    </button>
                  {/each}
                </div>

                {#if activeFormat}
                  {@const format = activeFormat}
                  <div class="flex items-center gap-2">
                    <input
                      type="text"
                      class="input flex-1"
                      value={formatName(format.name)}
                      oninput={(event) => (format.name = event.currentTarget.value)}
                      onchange={saveAnki}
                      placeholder={t("名称", "Name")}
                    />
                    <button
                      class="btn btn-ghost btn-square text-base-content/60 hover:text-error"
                      title={t("删除制卡方案", "Delete format")} onclick={() => deleteCardFormat(format)}
                      disabled={cardFormats.length <= 1}
                    >
                      <Trash2 class="size-4" />
                    </button>
                  </div>

                  <div class="grid grid-cols-2 gap-3">
                    <div class="grid gap-1.5">
                      <span class="text-sm font-medium">{t("牌组", "Deck")}</span>
                      <select
                        class="select w-full"
                        value={format.selectedDeck ?? ""}
                        onchange={(e) => {
                          format.selectedDeck = e.currentTarget.value;
                          saveAnki();
                        }}
                      >
                        {#each anki.availableDecks as deck (deck)}
                          <option value={deck}>{deck}</option>
                        {/each}
                      </select>
                    </div>

                    <div class="grid gap-1.5">
                      <span class="text-sm font-medium">{t("笔记类型", "Model")}</span>
                      <select
                        class="select w-full"
                        value={format.selectedNoteType ?? ""}
                        onchange={(e) => {
                          format.selectedNoteType = e.currentTarget.value;
                          modelChanged(format);
                        }}
                      >
                        {#each anki.availableNoteTypes as noteType (noteType.name)}
                          <option value={noteType.name}>{noteType.name}</option>
                        {/each}
                      </select>
                    </div>
                  </div>

                  <SettingRow label={t("图标", "Icon")}>
                    <div class="join">
                      {#each formatIcons as icon (icon)}
                        {@const FormatIcon = icon.startsWith("plus-square")
                          ? SquarePlus
                          : icon.startsWith("plus-circle")
                            ? CirclePlus
                            : DiamondPlus}
                        <button
                          class="btn join-item btn-sm btn-square {format.icon === icon
                            ? 'btn-active'
                            : ''}"
                          onclick={() => {
                            format.icon = icon;
                            saveAnki();
                          }}
                        >
                          <FormatIcon class={icon.endsWith("-small") ? "size-3" : "size-4"} />
                        </button>
                      {/each}
                    </div>
                  </SettingRow>

                  <div class="grid gap-2">
                    <h4 class="text-sm font-medium">{t("字段", "Fields")}</h4>
                    {#each noteTypeFields(format) as field (format.selectedNoteType + field)}
                      <div class="grid grid-cols-[8rem_1fr] items-center gap-3">
                        <span class="truncate text-sm text-base-content/60">{field}</span>
                        <div class="join w-full">
                          <input
                            class="input join-item w-full"
                            value={format.fieldMappings[field] ?? ""}
                            onchange={(e) => setMapping(format, field, e.currentTarget.value)}
                            placeholder={t("无", "None")}
                          />
                          <div class="dropdown dropdown-end" use:dropdownFlip>
                            <div
                              tabindex="0"
                              role="button"
                              class="btn join-item btn-square"
                            >
                              <ChevronDown class="size-4" />
                            </div>
                            <ul
                              tabindex="-1"
                              class="dropdown-content menu z-30 my-1 max-h-72 w-56 flex-nowrap overflow-y-auto overscroll-contain rounded-box border border-base-300 bg-base-100 p-1 shadow-lg"
                            >
                              <li>
                                <button onclick={(e) => pickHandlebar(format, field, "", e)}>
                                  -
                                </button>
                              </li>
                              <div class="divider my-0"></div>
                              {#each availableHandlebars as handlebar (handlebar)}
                                <li>
                                  <button
                                    class="font-mono text-xs"
                                    onclick={(e) => pickHandlebar(format, field, handlebar, e)}
                                  >
                                    {handlebar}
                                  </button>
                                </li>
                              {/each}
                            </ul>
                          </div>
                        </div>
                      </div>
                    {/each}
                    <div class="grid grid-cols-[8rem_1fr] items-center gap-3">
                      <span class="truncate text-sm text-base-content/60">{t("标签", "Tags")}</span>
                      <input
                        type="text"
                        class="input w-full"
                        bind:value={format.tags}
                        onchange={saveAnki}
                        placeholder={t("无", "None")}
                      />
                    </div>
                  </div>
                {/if}
              </div>
            </div>

            <SettingsSection title={t("重复笔记", "Duplicates")}>
              <SettingRow label={t("查重范围", "Duplicate Scope")}>
                <select
                  class="select select-sm w-36"
                  bind:value={anki.duplicateScope}
                  onchange={saveAnki}
                >
                  {#each Object.entries(duplicateScopeLabels) as [value, label] (value)}
                    <option {value}>{label}</option>
                  {/each}
                </select>
              </SettingRow>
              <SettingToggle
                label={t("检查所有笔记类型", "Check All Models")}
                bind:checked={anki.checkAllModels}
                onchange={saveAnki}
              />
              <SettingRow label={t("重复时", "Duplicate Behavior")}>
                <select
                  class="select select-sm w-36"
                  bind:value={anki.duplicateBehavior}
                  onchange={saveAnki}
                >
                  {#each Object.entries(duplicateBehaviorLabels) as [value, label] (value)}
                    <option {value}>{label}</option>
                  {/each}
                </select>
              </SettingRow>
              <SettingToggle
                label={t("隐藏查看笔记按钮", "Disable Show Notes Button")}
                bind:checked={anki.disableShowNotes}
                onchange={saveAnki}
              />
            </SettingsSection>

            <SettingsSection title={t("高级设置", "Advanced")}>
              <SettingToggle
                label={t("紧凑释义", "Compact Glossaries")}
                bind:checked={anki.compactGlossaries}
                onchange={saveAnki}
              />
              <SettingToggle
                label={t("显示全部模板变量", "Show All Handlebars")}
                bind:checked={anki.showAllHandlebars}
                onchange={saveAnki}
              />

              {@render fallbackField("{selected-glossary}", "selectedGlossaryFallback")}
              {@render fallbackField("{popup-selection-text}", "popupSelectionTextFallback")}

              <button
                class="btn btn-ghost btn-sm -mx-2 justify-between px-2 text-sm font-normal"
                onclick={() => categorizeDialog?.showModal()}
              >
                {t("词典分类", "Categorize Dictionaries")}
                <ChevronRight class="size-4 text-base-content/60" />
              </button>
            </SettingsSection>
          {/if}
        {/if}
      {/if}
    </div>
  </main>

  <dialog class="modal" bind:this={transfersDialog}>
    <div class="modal-box flex max-h-[80vh] flex-col gap-4">
      <h3 class="text-base font-semibold">{t("同步队列", "Queue")}</h3>

      <div class="flex min-h-0 flex-col">
        {#if driveStatus.queue.length === 0}
          <div
            class="flex h-12 items-center justify-center rounded-box border border-base-300 text-sm text-base-content/60"
          >
            {#if isChecking}
              <span class="loading loading-spinner loading-xs"></span>
              {t("正在检查更改", "Checking for Changes")}
            {:else}
              {t("所有书籍均已同步", "All Books Synced")}
            {/if}
          </div>
        {:else}
          <div class="flex min-h-0 flex-col gap-3 overflow-y-auto">
            {#each queueSections as section (section.label)}
              <div class="flex flex-col gap-1">
                <h4 class="px-1 text-xs font-medium text-base-content/60">{section.label}</h4>
                <ul class="list rounded-box border border-base-300">
                  {#each section.items as item (item.key)}
                    {@const direction = item.transfer?.state === "interrupted" ? item.direction : (item.transfer?.direction ?? item.direction)}
                    <li class="list-row items-center gap-3">
                      <div class="aspect-[2/3] w-8 shrink-0 overflow-hidden rounded-sm">
                        <BookCover
                          title={item.title}
                          src={item.cover && item.bookId ? schemeUrl("cover", item.bookId) + "?w=128" : null}
                        />
                      </div>
                      <div class="list-col-grow min-w-0">
                        <div class="flex items-center gap-1.5 text-sm">
                          {#if direction === "upload"}
                            <ArrowUp class="size-3.5 shrink-0 text-base-content/60" />
                          {:else if direction === "download"}
                            <ArrowDown class="size-3.5 shrink-0 text-base-content/60" />
                          {:else if direction === "both"}
                            <ArrowUpDown class="size-3.5 shrink-0 text-base-content/60" />
                          {/if}
                          <span class="truncate">{item.title}</span>
                        </div>
                        {#if !item.transfer && !item.error && item.size !== null}
                          <div class="text-xs tabular-nums text-base-content/60">{byteSize(item.size)}</div>
                        {/if}
                        {#if item.transfer}
                          <progress
                            class={["progress mt-1.5 h-1.5 w-full", item.transfer.state === "moving" && "progress-primary"]}
                            value={item.transfer.done}
                            max={Math.max(item.transfer.total, 1)}
                          ></progress>
                          <div class="flex items-center justify-between gap-2 text-xs tabular-nums text-base-content/60">
                            <span class="truncate">{transferText(item.transfer)}</span>
                            <span>{Math.floor((item.transfer.done / Math.max(item.transfer.total, 1)) * 100)}%</span>
                          </div>
                        {/if}
                        {#if item.error}
                          <div class="select-text whitespace-pre-line text-xs text-error">{uiError(item.error)}</div>
                        {/if}
                      </div>
                      {#if !item.transfer && driveStatus.progress?.current.includes(item.key)}
                        <span class="loading loading-spinner loading-xs"></span>
                      {/if}
                    </li>
                  {/each}
                  {#if section.more > 0}
                    <li class="list-row justify-center text-xs text-base-content/60">{t(`另有 ${section.more} 项`, `${section.more} more`)}</li>
                  {/if}
                </ul>
              </div>
            {/each}
          </div>
        {/if}
      </div>

      <div class="modal-action mt-0">
        <form method="dialog">
          <button class="btn btn-sm">{t("完成", "Done")}</button>
        </form>
      </div>
    </div>
    <form method="dialog" class="modal-backdrop">
      <button>{t("关闭", "close")}</button>
    </form>
  </dialog>

  <dialog class="modal" bind:this={updateDialog}>
    <div class="modal-box">
      <h3 class="mb-4 text-base font-semibold">{t("更新词典", "Update Dictionaries")}</h3>
      <p class="whitespace-pre-wrap text-sm">{updateMessage}</p>
      <div class="modal-action">
        <form method="dialog" class="flex gap-2">
          <button class="btn btn-sm">{t("取消", "Cancel")}</button>
          <button class="btn btn-neutral btn-sm" onclick={runUpdate}>{t("更新", "Update")}</button>
        </form>
      </div>
    </div>
    <form method="dialog" class="modal-backdrop">
      <button>{t("关闭", "close")}</button>
    </form>
  </dialog>

  <dialog class="modal" bind:this={collapsedDialog}>
    <div class="modal-box">
      <h3 class="mb-4 text-base font-semibold">{t("折叠词典", "Collapse Dictionaries")}</h3>
      <ul class="list rounded-box border border-base-300">
        {#each termTitles as title (title)}
          <li>
            <button
              class="list-row w-full items-center text-left"
              onclick={() => toggleCollapsedDictionary(title)}
            >
              {#if dictConfig.collapsedDictionaries.includes(title)}
                <ChevronRight class="size-4 text-base-content/60" />
              {:else}
                <ChevronDown class="size-4" />
              {/if}
              <span class="truncate text-sm">{title}</span>
            </button>
          </li>
        {/each}
      </ul>
      <div class="modal-action">
        <form method="dialog">
          <button class="btn btn-sm">{t("关闭", "Close")}</button>
        </form>
      </div>
    </div>
    <form method="dialog" class="modal-backdrop">
      <button>{t("关闭", "close")}</button>
    </form>
  </dialog>

  <dialog class="modal" bind:this={categorizeDialog}>
    <div class="modal-box">
      <h3 class="mb-4 text-base font-semibold">{t("词典分类", "Categorize Dictionaries")}</h3>
      <ul class="list rounded-box border border-base-300">
        {#each shownDictionaries.term as dict (dict.fileName)}
          <li class="list-row">
            <span class="list-col-grow truncate text-sm text-base-content/60">{dict.title}</span>
            <div class="list-col-wrap join w-full">
              {#each dictionaryCategories as category (category)}
                <button
                  class="btn join-item btn-sm flex-1 px-0 {dict.category === category
                    ? 'btn-active'
                    : ''}"
                  onclick={() => setDictionaryCategory(dict, category)}
                >
                  {categoryLabels[category]}
                </button>
              {/each}
            </div>
          </li>
        {/each}
      </ul>
      <div class="modal-action">
        <form method="dialog">
          <button class="btn btn-sm">{t("关闭", "Close")}</button>
        </form>
      </div>
    </div>
    <form method="dialog" class="modal-backdrop">
      <button>{t("关闭", "close")}</button>
    </form>
  </dialog>
</div>
