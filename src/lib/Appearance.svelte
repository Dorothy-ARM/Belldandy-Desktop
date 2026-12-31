<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { ask, open } from "@tauri-apps/plugin-dialog";
  import { Plus, Trash2 } from "@lucide/svelte";
  import { defaultFonts, readerConfig, saveReaderConfig } from "./readerConfig.svelte";
  import type { ProgressCount } from "./readerConfig.svelte";
  import { setUiLocale, t, uiConfig, uiLabel } from "./i18n.svelte";
  import SettingGroup from "./SettingGroup.svelte";
  import SettingsSection from "./SettingsSection.svelte";
  import SettingRow from "./SettingRow.svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingStepper from "./SettingStepper.svelte";
  import SettingSlider from "./SettingSlider.svelte";
  import type { FontInfo } from "./types";

  let { compact = false, fonts = $bindable([]), onRestyle, onReload, onPopupResize }: {
    compact?: boolean;
    fonts?: FontInfo[];
    onRestyle?: () => void;
    onReload?: () => void;
    onPopupResize?: () => void;
  } = $props();

  const screenWidth = screen.width;
  const screenHeight = screen.height;
  const minWidth = 200 + ((screenWidth - 200) % 50);
  const minHeight = 200 + ((screenHeight - 200) % 50);

  let tab = $state<"Layout" | "Display" | "Popup">("Layout");
  const progressCounts = $derived<ProgressCount[]>(
    readerConfig.continuousMode ? ["Off", "Characters"] : ["Off", "Characters", "Pages"],
  );

  function save(update?: () => void) {
    saveReaderConfig();
    update?.();
  }

  function restyleLive() {
    save(readerConfig.continuousMode ? undefined : onRestyle);
  }

  function restyleReleased() {
    if (readerConfig.continuousMode) onRestyle?.();
  }

  async function refreshFonts() {
    fonts = await invoke("list_fonts");
  }

  refreshFonts();

  const fontWeights = $derived(invoke<Record<string, string>>("font_weights", {
    name: readerConfig.selectedFont,
    fileName: readerConfig.selectedFontFile,
  }));

  function regularWeight(weights: number[]) {
    return weights.find((weight) => weight >= 400 && weight <= 500)
      ?? weights.findLast((weight) => weight < 400)
      ?? weights[0];
  }

  function pickFont(name: string) {
    if (readerConfig.selectedFont === name) return;
    readerConfig.selectedFont = name;
    readerConfig.selectedFontFile = fonts.find((font) => font.name === name)?.fileName ?? "";
    save(onReload);
  }

  async function importFont() {
    const path = await open({
      filters: [{ name: t("字体", "Font"), extensions: ["ttf", "otf", "ttc", "woff", "woff2"] }],
    });
    if (!path) return;
    await invoke("import_fonts", { paths: [path] });
    await refreshFonts();
  }

  async function deleteSelectedFont() {
    if (!(await ask(t(`删除字体“${readerConfig.selectedFont}”？`, `Delete "${readerConfig.selectedFont}"?`), {
      kind: "warning", okLabel: t("删除", "Delete"), cancelLabel: t("取消", "Cancel"),
    }))) return;
    await invoke("delete_font", { fileName: readerConfig.selectedFontFile });
    readerConfig.selectedFont = defaultFonts[0];
    readerConfig.selectedFontFile = "";
    saveReaderConfig();
    await refreshFonts();
  }

  const customTheme = $derived(readerConfig.customThemes[readerConfig.customTheme]);
  let themeDialog = $state<HTMLDialogElement>();
  let themeName = $state("");

  function openThemeDialog() {
    themeName = `${t("主题", "Theme")} ${readerConfig.customThemes.length + 1}`;
    themeDialog?.showModal();
  }

  function createTheme() {
    readerConfig.customThemes.push({ ...customTheme, name: themeName.trim() });
    readerConfig.customTheme = readerConfig.customThemes.length - 1;
    saveReaderConfig();
  }

  function deleteCustomTheme() {
    readerConfig.customThemes.splice(readerConfig.customTheme, 1);
    readerConfig.customTheme = Math.min(readerConfig.customTheme, readerConfig.customThemes.length - 1);
    saveReaderConfig();
  }
</script>

{#snippet themePicker()}
  <div class="join w-full">
    {#each [["System", t("跟随系统", "System")], ["Light", t("浅色", "Light")], ["Dark", t("深色", "Dark")], ["Sepia", t("羊皮纸", "Sepia")], ["Custom", t("自定义", "Custom")]] as const as [theme, label] (theme)}
      <button
        class="btn join-item btn-sm flex-1 px-0 {readerConfig.theme === theme ? 'btn-active' : ''}"
        onclick={() => {
          readerConfig.theme = theme;
          saveReaderConfig();
        }}
      >
        {label}
      </button>
    {/each}
  </div>
{/snippet}

{#snippet themeOptions()}
  {#if readerConfig.theme === "System"}
    <SettingToggle
      label={t("浅色主题使用羊皮纸色", "Use Sepia as Light Theme")}
      {compact}
      bind:checked={readerConfig.systemLightSepia}
      onchange={saveReaderConfig}
    />
  {/if}
  {#if readerConfig.theme === "Sepia"}
    <SettingToggle
      label={t("系统深色模式下反转颜色", "Invert in System Dark Theme")}
      {compact}
      bind:checked={readerConfig.sepiaInvertInDark}
      onchange={saveReaderConfig}
    />
  {/if}
  {#if readerConfig.theme === "Custom"}
    <SettingRow label={t("主题", "Theme")} {compact}>
      <div class="flex items-center gap-2">
        <select
          class="select select-sm w-36"
          value={readerConfig.customTheme}
          onchange={(e) => {
            readerConfig.customTheme = Number(e.currentTarget.value);
            saveReaderConfig();
          }}
        >
          {#each readerConfig.customThemes as theme, index (index)}
            <option value={index}>{theme.name === "Default" ? t("默认", "Default") : theme.name}</option>
          {/each}
        </select>
        <button class="btn btn-sm btn-square" title={t("新建主题", "New theme")} onclick={openThemeDialog}>
          <Plus class="size-4" />
        </button>
        <button
          class="btn btn-ghost btn-sm btn-square text-base-content/60 hover:text-error"
          disabled={readerConfig.customThemes.length === 1}
          title={t("删除主题", "Delete theme")} onclick={deleteCustomTheme}
        >
          <Trash2 class="size-4" />
        </button>
      </div>
    </SettingRow>
    <SettingRow label={t("界面配色", "Interface")} {compact}>
      <div class="join">
        {#each ["System", "Light", "Dark"] as const as theme (theme)}
          <button
            class="btn join-item btn-sm {customTheme.uiTheme === theme ? 'btn-active' : ''}"
            onclick={() => {
              customTheme.uiTheme = theme;
              saveReaderConfig();
            }}
          >
            {uiLabel(theme)}
          </button>
        {/each}
      </div>
    </SettingRow>
    {#each [[t("背景颜色", "Background Color"), "backgroundColor"], [t("正文颜色", "Text Color"), "textColor"], [t("辅助信息颜色", "Info Color"), "infoColor"]] as const as [label, key] (key)}
      <SettingRow {label} {compact}>
        <input
          type="color"
          class="size-5 cursor-pointer appearance-none rounded-full bg-transparent p-0 ring-1 ring-base-content/30 ring-offset-2 ring-offset-base-100 [&::-webkit-color-swatch-wrapper]:p-0 [&::-webkit-color-swatch]:rounded-full [&::-webkit-color-swatch]:border-0"
          value={customTheme[key]}
          oninput={(e) => {
            customTheme[key] = e.currentTarget.value;
            saveReaderConfig();
          }}
        />
      </SettingRow>
    {/each}
  {/if}
{/snippet}

{#snippet text()}
  <SettingRow label={t(compact ? "方向" : "文字方向", compact ? "Orientation" : "Text Orientation")} {compact}>
    <div class="join">
      {#each [[t("竖排", "Vertical"), true], [t("横排", "Horizontal"), false]] as const as [label, vertical] (label)}
        <button
          class="btn join-item btn-sm {readerConfig.verticalWriting === vertical ? 'btn-active' : ''}"
          onclick={() => {
            if (readerConfig.verticalWriting === vertical) return;
            readerConfig.verticalWriting = vertical;
            save(onReload);
          }}
        >
          {label}
        </button>
      {/each}
    </div>
  </SettingRow>
  <SettingRow label={t("字体", "Font")} {compact}>
    <div class="flex min-w-0 flex-1 items-center justify-end gap-2">
      {#if !compact && readerConfig.selectedFontFile}
        <button class="btn btn-ghost btn-sm btn-square text-base-content/60 hover:text-error" title={t("删除字体", "Delete font")} onclick={deleteSelectedFont}>
          <Trash2 class="size-4" />
        </button>
      {/if}
      <div class="relative min-w-0 {compact ? 'w-48' : 'w-56'}">
        <select
          class="select select-sm w-full text-transparent [&>option]:text-base-content"
          value={readerConfig.selectedFont}
          onchange={(e) => pickFont(e.currentTarget.value)}
        >
          {#each defaultFonts as font (font)}
            <option value={font}>{font}</option>
          {/each}
          {#each fonts as font (font.fileName)}
            <option value={font.name}>{font.name}</option>
          {/each}
        </select>
        <span class="pointer-events-none absolute inset-y-0 right-3 left-3 truncate text-xs leading-8">{readerConfig.selectedFont}</span>
      </div>
      <button class="btn btn-sm btn-square shrink-0" title={t("导入字体", "Import font")} onclick={importFont}>
        <Plus class="size-4" />
      </button>
    </div>
  </SettingRow>
  {#await fontWeights then faces}
    {@const weights = Object.keys(faces).map(Number)}
    {#if weights.length > 1}
      <SettingRow label={t("字重", "Weight")} {compact}>
        <select
          class="select select-sm w-36"
          value={readerConfig.fontWeights[readerConfig.selectedFont] ?? regularWeight(weights)}
          onchange={(e) => {
            readerConfig.fontWeights[readerConfig.selectedFont] = Number(e.currentTarget.value);
            save(onReload);
          }}
        >
          {#each weights as weight (weight)}
            <option value={weight}>{faces[weight] === "Light" ? t("细体", "Light") : uiLabel(faces[weight])}</option>
          {/each}
        </select>
      </SettingRow>
    {/if}
  {/await}
  <SettingStepper
    label={t("字号", "Font Size")}
    {compact}
    bind:value={readerConfig.fontSize}
    min={16}
    max={40}
    onchange={() => save(onRestyle)}
  />
  <SettingRow label={t("隐藏振假名", "Hide Furigana")} {compact}>
    <select
      class="select select-sm w-36"
      bind:value={readerConfig.furiganaMode}
      onchange={() => save(onReload)}
    >
      {#each ["Off", "Dimmed", "Toggle", "Hidden"] as const as mode (mode)}
        <option value={mode}>{uiLabel(mode)}</option>
      {/each}
    </select>
  </SettingRow>
{/snippet}

{#snippet paragraph()}
  <SettingToggle
    label={t("段落模式", "Paragraph Mode")}
    {compact}
    bind:checked={readerConfig.paragraphMode}
    onchange={() => save(onReload)}
  />
  {#if readerConfig.paragraphMode}
    <SettingSlider
      label={t("每页最多句数", "Max Sentences per Page")}
      {compact}
      bind:value={readerConfig.maxSentencesPerPage}
      display={readerConfig.maxSentencesPerPage === 0 ? t("关闭", "Off") : `${readerConfig.maxSentencesPerPage}`}
      min={0}
      max={5}
      step={1}
      onchange={() => save(onReload)}
    />
    {#if readerConfig.maxSentencesPerPage > 0}
      <SettingToggle
        label={t("拆分对话", "Split up Dialogue")}
        {compact}
        bind:checked={readerConfig.splitDialogue}
        onchange={() => save(onReload)}
      />
    {/if}
    <SettingToggle
      label={t("文字居中", "Center Text")}
      {compact}
      bind:checked={readerConfig.paragraphCenterText}
      onchange={() => save(onRestyle)}
    />
    <SettingToggle
      label={t("动画", "Animation")}
      {compact}
      bind:checked={readerConfig.textAnimation}
      onchange={saveReaderConfig}
    />
    {#if readerConfig.textAnimation}
      <SettingSlider
        label={t("文字显示速度", "Text Speed")}
        {compact}
        bind:value={readerConfig.textSpeed}
        display={`${readerConfig.textSpeed}${t(" 字/秒", "/s")}`}
        min={25}
        max={100}
        step={5}
        onchange={saveReaderConfig}
      />
    {/if}
    <SettingToggle
      label={t("点击继续", "Click to Advance")}
      {compact}
      bind:checked={readerConfig.clickToAdvance}
      onchange={saveReaderConfig}
    />
    <SettingToggle
      label={t("隐藏书签", "Hide Bookmark")}
      {compact}
      bind:checked={readerConfig.paragraphHideBookmark}
      onchange={saveReaderConfig}
    />
  {/if}
{/snippet}

{#snippet spread()}
  <SettingToggle
    label={t("双页显示", "Two-Page Spread")}
    {compact}
    bind:checked={readerConfig.spreadLayout}
    onchange={saveReaderConfig}
  />
  {#if readerConfig.spreadLayout}
    <SettingToggle
      label={t("顶部显示进度", "Show Progress at Top")}
      {compact}
      bind:checked={readerConfig.spreadTopProgress}
      onchange={saveReaderConfig}
    />
    {#if readerConfig.spreadTopProgress}
      <SettingToggle
        label={t("显示章节标题", "Show Chapter Title")}
        {compact}
        bind:checked={readerConfig.spreadChapterTitle}
        onchange={saveReaderConfig}
      />
    {/if}
  {/if}
{/snippet}

{#snippet continuous()}
  <SettingRow label={t("翻页模式", "Mode")} {compact}>
    <div class="join">
      {#each [[t("分页", "Paginated"), false], [t("连续滚动", "Continuous"), true]] as const as [label, value] (label)}
        <button
          class="btn join-item btn-sm {readerConfig.continuousMode === value ? 'btn-active' : ''}"
          onclick={() => {
            if (readerConfig.continuousMode === value) return;
            readerConfig.continuousMode = value;
            if (value) readerConfig.paragraphMode = false;
            save(onReload);
          }}
        >
          {label}
        </button>
      {/each}
    </div>
  </SettingRow>
{/snippet}

{#snippet layoutSize()}
  <SettingStepper
    label={t("水平边距", "Horizontal Padding")}
    {compact}
    bind:value={readerConfig.horizontalPadding}
    suffix="%"
    min={0}
    max={50}
    onchange={() => save(onRestyle)}
  />
  <SettingStepper
    label={t("垂直边距", "Vertical Padding")}
    {compact}
    bind:value={readerConfig.verticalPadding}
    suffix="%"
    min={0}
    max={50}
    onchange={() => save(onRestyle)}
  />
  <SettingSlider
    label={t("最大宽度", "Max Width")}
    {compact}
    value={readerConfig.maxWidth || screenWidth}
    display={`${readerConfig.maxWidth || screenWidth}px`}
    min={minWidth}
    max={screenWidth}
    step={50}
    onchange={(value) => {
      readerConfig.maxWidth = value >= screenWidth ? 0 : value;
      restyleLive();
    }}
    onrelease={restyleReleased}
  />
  <SettingSlider
    label={t("最大高度", "Max Height")}
    {compact}
    value={readerConfig.maxHeight || screenHeight}
    display={`${readerConfig.maxHeight || screenHeight}px`}
    min={minHeight}
    max={screenHeight}
    step={50}
    onchange={(value) => {
      readerConfig.maxHeight = value >= screenHeight ? 0 : value;
      restyleLive();
    }}
    onrelease={restyleReleased}
  />
{/snippet}

{#snippet layoutToggles()}
  {#if !readerConfig.continuousMode}
    <SettingToggle
      label={t("避免分页", "Avoid Page Break")}
      {compact}
      bind:checked={readerConfig.avoidPageBreak}
      onchange={() => save(onRestyle)}
    />
  {/if}
  <SettingToggle
    label={t("两端对齐", "Justify Text")}
    {compact}
    bind:checked={readerConfig.justifyText}
    onchange={() => save(onRestyle)}
  />
  <SettingToggle
    label={t("模糊图片", "Blur Images")}
    {compact}
    bind:checked={readerConfig.blurImages}
    onchange={() => save(onReload)}
  />
  <SettingToggle
    label={t("高级设置", "Advanced")}
    {compact}
    bind:checked={readerConfig.layoutAdvanced}
    onchange={() => save(onRestyle)}
  />
{/snippet}

{#snippet layoutAdvanced()}
  <SettingSlider
    label={t("行高", "Line Height")}
    {compact}
    bind:value={readerConfig.lineHeight}
    display={readerConfig.lineHeight.toFixed(2)}
    min={1}
    max={2.5}
    step={0.05}
    onchange={restyleLive}
    onrelease={restyleReleased}
  />
  <SettingSlider
    label={t("字间距", "Character Spacing")}
    {compact}
    bind:value={readerConfig.characterSpacing}
    display={`${readerConfig.characterSpacing}%`}
    min={-10}
    max={10}
    step={1}
    onchange={restyleLive}
    onrelease={restyleReleased}
  />
  <SettingSlider
    label={t("段间距", "Paragraph Spacing")}
    {compact}
    bind:value={readerConfig.paragraphSpacing}
    display={`${readerConfig.paragraphSpacing.toFixed(1)}em`}
    min={0}
    max={3}
    step={0.1}
    onchange={restyleLive}
    onrelease={restyleReleased}
  />
{/snippet}

{#snippet progress()}
  <SettingToggle
    label={t("显示阅读进度", "Show Progress")}
    {compact}
    bind:checked={readerConfig.showProgress}
    onchange={saveReaderConfig}
  />
  <SettingToggle
    label={t("显示章节进度", "Show Chapter Progress")}
    {compact}
    bind:checked={readerConfig.showChapterProgress}
    onchange={saveReaderConfig}
  />
  {#if readerConfig.showProgress || readerConfig.showChapterProgress || (readerConfig.spreadLayout && readerConfig.spreadTopProgress)}
    <SettingRow label={t("进度单位", "Count")} {compact}>
      <div class="join">
        {#each progressCounts as count (count)}
          <button
            class="btn join-item btn-sm {readerConfig.progressCount === count ? 'btn-active' : ''}"
            onclick={() => {
              readerConfig.progressCount = count;
              saveReaderConfig();
            }}
          >
            {uiLabel(count)}
          </button>
        {/each}
      </div>
    </SettingRow>
  {/if}
  {#if readerConfig.showProgress || readerConfig.showChapterProgress}
    <SettingToggle
      label={t("显示百分比", "Show Percentage")}
      {compact}
      bind:checked={readerConfig.showPercentage}
      onchange={saveReaderConfig}
    />
  {/if}
{/snippet}

{#snippet fullscreen()}
  <SettingToggle
    label={t("打开书籍时全屏", "Open Reader in Fullscreen")}
    {compact}
    bind:checked={readerConfig.openInFullscreen}
    onchange={saveReaderConfig}
  />
{/snippet}

{#snippet display()}
  <SettingToggle
    label={t("显示统计开关", "Show Statistics Toggle")}
    {compact}
    bind:checked={readerConfig.showStatisticsToggle}
    onchange={saveReaderConfig}
  />
  <SettingToggle
    label={t("显示阅读速度", "Show Reading Speed")}
    {compact}
    bind:checked={readerConfig.showReadingSpeed}
    onchange={saveReaderConfig}
  />
  <SettingToggle
    label={t("显示阅读时长", "Show Reading Time")}
    {compact}
    bind:checked={readerConfig.showReadingTime}
    onchange={saveReaderConfig}
  />
{/snippet}

{#snippet popupSliders()}
  <SettingSlider
    label={t("宽度", "Width")}
    {compact}
    bind:value={readerConfig.popupWidth}
    min={100}
    max={1000}
    step={10}
    onchange={() => save(onPopupResize)}
  />
  <SettingSlider
    label={t("高度", "Height")}
    {compact}
    bind:value={readerConfig.popupHeight}
    min={100}
    max={1000}
    step={10}
    onchange={() => save(onPopupResize)}
  />
  <SettingSlider
    label={t("缩放", "Scale")}
    {compact}
    bind:value={readerConfig.popupScale}
    display={readerConfig.popupScale.toFixed(2)}
    min={0.8}
    max={1.5}
    step={0.05}
    onchange={saveReaderConfig}
  />
{/snippet}

{#snippet popupToggles()}
  <SettingToggle
    label={t("显示操作栏", "Show Action Bar")}
    {compact}
    bind:checked={readerConfig.popupActionBar}
    onchange={saveReaderConfig}
  />
  <SettingToggle
    label={t("关闭透明效果", "Disable Transparency")}
    {compact}
    bind:checked={readerConfig.popupDisableTransparency}
    onchange={saveReaderConfig}
  />
{/snippet}

{#if compact}
  {@render themePicker()}
  {#if readerConfig.theme !== "Light" && readerConfig.theme !== "Dark"}
    <SettingGroup>{@render themeOptions()}</SettingGroup>
  {/if}
  <SettingGroup>{@render text()}</SettingGroup>
  <div class="join mt-1 w-full">
    {#each ["Layout", "Display", "Popup"] as const as name (name)}
      <button class="btn join-item btn-sm flex-1 {tab === name ? 'btn-active' : ''}" onclick={() => (tab = name)}>
        {uiLabel(name)}
      </button>
    {/each}
  </div>
  {#if tab === "Layout"}
    <SettingGroup>
      {@render continuous()}
      {#if !readerConfig.continuousMode}
        {@render paragraph()}
      {/if}
    </SettingGroup>
    {#if !readerConfig.continuousMode}
      <SettingGroup>{@render spread()}</SettingGroup>
    {/if}
    <SettingGroup>{@render layoutSize()}</SettingGroup>
    <SettingGroup>{@render layoutToggles()}</SettingGroup>
    {#if readerConfig.layoutAdvanced}
      <SettingGroup>{@render layoutAdvanced()}</SettingGroup>
    {/if}
  {:else if tab === "Display"}
    <SettingGroup>{@render fullscreen()}</SettingGroup>
    <SettingGroup>{@render progress()}</SettingGroup>
    <SettingGroup>{@render display()}</SettingGroup>
  {:else}
    <SettingGroup>{@render popupSliders()}</SettingGroup>
    <SettingGroup>{@render popupToggles()}</SettingGroup>
  {/if}
{:else}
  <SettingsSection title={t("主题与界面", "Theme")}>
    <SettingRow label={t("界面语言", "Interface Language")}>
      <div class="join">
        {#each [["zh-CN", "简体中文"], ["en", "English"]] as const as [code, label] (code)}
          <button
            class="btn join-item btn-sm {uiConfig.locale === code ? 'btn-active' : ''}"
            onclick={() => setUiLocale(code)}
          >
            {label}
          </button>
        {/each}
      </div>
    </SettingRow>
    {@render themePicker()}
    {@render themeOptions()}
  </SettingsSection>
  <SettingsSection title={t("字体与方向", "Text")}>{@render text()}</SettingsSection>
  <SettingsSection title={t("版面布局", "Layout")}>
    {@render continuous()}
    {#if !readerConfig.continuousMode}
      {@render paragraph()}
    {/if}
    {@render layoutSize()}
    {@render layoutToggles()}
    {#if readerConfig.layoutAdvanced}
      {@render layoutAdvanced()}
    {/if}
  </SettingsSection>
  {#if !readerConfig.continuousMode}
    <SettingsSection title={t("双页跨页", "Two-Page Spread")}>{@render spread()}</SettingsSection>
  {/if}
  <SettingsSection title={t("窗口", "Window")}>{@render fullscreen()}</SettingsSection>
  <SettingsSection title={t("进度显示", "Progress")}>{@render progress()}</SettingsSection>
  <SettingsSection title={t("统计信息", "Display")}>{@render display()}</SettingsSection>
  <SettingsSection title={t("词典弹窗", "Popup")}>{@render popupSliders()}{@render popupToggles()}</SettingsSection>
{/if}

<div hidden>
  <dialog
    class="modal"
    bind:this={themeDialog}
    {@attach (node) => {
      document.body.append(node);
      return () => node.remove();
    }}
  >
    <form method="dialog" class="modal-box" onsubmit={createTheme}>
      <h3 class="mb-4 text-base font-semibold">{t("新建自定义主题", "New Theme")}</h3>
      <input
        class="input w-full"
        placeholder={t("主题名称", "Theme name")}
        bind:value={themeName}
        required
      />
      <div class="modal-action">
        <button type="button" class="btn btn-sm" onclick={() => themeDialog?.close()}>{t("取消", "Cancel")}</button>
        <button class="btn btn-neutral btn-sm">{t("创建", "Create")}</button>
      </div>
    </form>
    <form method="dialog" class="modal-backdrop">
      <button>{t("关闭", "close")}</button>
    </form>
  </dialog>
</div>
