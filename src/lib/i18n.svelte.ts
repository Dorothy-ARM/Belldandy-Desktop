import { persisted } from "./persisted.svelte";

export type UiLocale = "zh-CN" | "en";

const store = persisted<{ locale: UiLocale }>("belldandyUiConfig", {
  locale: "zh-CN",
});

export const uiConfig = store.config;

export function setUiLocale(locale: UiLocale) {
  store.config.locale = locale;
  store.save();
  if (typeof document !== "undefined") {
    document.documentElement.lang = locale;
  }
}

export function t(zh: string, en: string): string {
  return store.config.locale === "zh-CN" ? zh : en;
}
