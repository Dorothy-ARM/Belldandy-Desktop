import { mount } from "svelte";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import "./app.css";
import App from "./App.svelte";

document.addEventListener("contextmenu", (e) => e.preventDefault());

try {
  mount(App, {
    target: document.getElementById("app")!,
  });
} catch (error) {
  console.error("Failed to mount Belldandy app:", error);
  const root = document.getElementById("app");
  if (root) {
    root.textContent = `Belldandy failed to start: ${error instanceof Error ? error.message : String(error)}`;
    root.style.padding = "24px";
    root.style.fontFamily = "system-ui, sans-serif";
  }
} finally {
  getCurrentWebview()
    .setZoom(1.1)
    .catch(() => {})
    .finally(() => {
      void getCurrentWindow().show().catch(() => {});
    });
}
