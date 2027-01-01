<script lang="ts">
  import { getVersion } from "@tauri-apps/api/app";
  import { invoke } from "@tauri-apps/api/core";
  import { ExternalLink } from "@lucide/svelte";
  import { aboutLicenses } from "./aboutLicenses";
  import { t, uiLabel } from "./i18n.svelte";
  import artwork from "../../src-tauri/icons/Hoshi.icon/Assets/Artwork.png";
  import SettingsSection from "./SettingsSection.svelte";

  let version = $state("");
  getVersion().then((value) => (version = value));

  function openLink(url: string) {
    invoke("open_external", { url });
  }
</script>

<div class="card overflow-hidden border border-base-300 bg-base-100">
  <img src={artwork} alt="Belldandy" draggable="false" class="h-44 w-full object-cover object-[center_28%] [mask-image:linear-gradient(to_bottom,black_38%,transparent)]" />
  <div class="card-body -mt-6">
    <div class="mb-2">
      <h2 class="text-2xl font-semibold">Belldandy Desktop</h2>
      <p class="select-text text-sm text-base-content/60">
        {t("版本", "Version")} {version} · {t("基于 Hoshi Reader Desktop (GPLv3)", "Derived from Hoshi Reader Desktop (GPLv3)")}
      </p>
      <p class="mt-1 text-xs text-base-content/55">
        {t("包名", "Package")} misaka.dorothy1210.belldandy · {t("已关闭上游自动更新，支持与 Belldandy 安卓版同步。", "Upstream auto-updates disabled. Supports sync with Belldandy for Android.")}
      </p>
    </div>
    <button class="flex items-center justify-between gap-4 text-left text-sm" onclick={() => openLink("https://github.com/Dorothy-ARM/Belldandy-Desktop")}>
      <span>Belldandy Desktop GitHub</span><ExternalLink class="size-4 text-base-content/60" />
    </button>
    <button class="flex items-center justify-between gap-4 text-left text-sm" onclick={() => openLink("https://github.com/Dorothy-ARM/Belldandy")}>
      <span>Belldandy Android GitHub</span><ExternalLink class="size-4 text-base-content/60" />
    </button>
    <button class="flex items-center justify-between gap-4 text-left text-sm text-base-content/70" onclick={() => openLink("https://github.com/Manhhao/Hoshi-Reader-Desktop")}>
      <span>{t("上游 Hoshi Reader Desktop", "Upstream Hoshi Reader Desktop")}</span><ExternalLink class="size-4 text-base-content/60" />
    </button>
  </div>
</div>

<details class="group card border border-base-300 bg-base-100">
  <summary class="flex list-none cursor-pointer items-center justify-between gap-4 p-6 text-base font-semibold [&::-webkit-details-marker]:hidden">
    <span>{t("开源依赖与致谢", "Dependencies and Attribution")}</span>
    <span class="text-xs font-normal text-base-content/60 group-open:hidden">{t("展开", "Show")}</span>
    <span class="hidden text-xs font-normal text-base-content/60 group-open:inline">{t("收起", "Hide")}</span>
  </summary>
  <div class="flex flex-col gap-6 px-6 pb-6">
    {#each aboutLicenses as section (section.title)}
      <SettingsSection title={uiLabel(section.title)} compact>
        {#each section.entries as entry (entry.name)}
          {#if entry.text}
            <details class="py-1">
              <summary class="list-none cursor-pointer text-sm [&::-webkit-details-marker]:hidden">
                {uiLabel(entry.name)}<span class="float-right text-xs text-base-content/60">{entry.license}</span>
              </summary>
              <div class="flex flex-col gap-2 pt-3">
                <button class="link self-start text-xs" onclick={() => openLink(entry.url)}>GitHub</button>
                <p class="whitespace-pre-wrap text-xs text-base-content/60">{entry.text}</p>
              </div>
            </details>
          {:else}
            <button class="flex items-center justify-between gap-3 py-1 text-left text-sm" onclick={() => openLink(entry.url)}>
              <span>{uiLabel(entry.name)}</span><span class="shrink-0 text-xs text-base-content/60">{entry.license}</span>
            </button>
          {/if}
        {/each}
      </SettingsSection>
    {/each}
  </div>
</details>
