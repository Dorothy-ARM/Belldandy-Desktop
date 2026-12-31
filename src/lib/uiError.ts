import { t } from "./i18n.svelte";

// Match known native messages at the display boundary. Keep service diagnostics,
// paths, book titles and identifiers intact.
const messages: Record<string, string> = {
  "No Internet connection.": "网络未连接。",
  "Not authenticated\nPlease sign in": "尚未授权，请先登录。",
  "Failed to refresh token\nPlease sign in again": "授权已失效，请重新登录。",
  "Google did not return a refresh token": "Google 未返回刷新令牌。",
  "No callback URL received": "未收到授权回调地址。",
  "Unsupported sync format.": "不支持此同步格式。",
  "Choose which library to keep.": "请选择要保留的书库。",
  "The upload stopped making progress.": "上传已停滞。",
  "The upload expired and will start over.": "上传已超时，将重新开始。",
  "The upload was interrupted.": "上传已中断。",
  "Turn on Google Drive sync to download this book.": "请先启用 Google Drive 同步，再下载此书。",
  "This book was deleted.": "此书已删除。",
  "This book has not been uploaded yet.": "此书尚未上传。",
  "Invalid URL specified": "网址无效。",
  "missing url": "未填写网址。",
  "Profile or Anki connection changed during refresh": "刷新期间，语言配置或 Anki 连接已更改。",
  "Could not identify a unique note of the requested type": "无法唯一确认同一笔记类型的目标，已停止覆盖。",
  "Invalid audio response": "音频服务返回了无效内容。",
  "No matching passages found in this book": "未在这本书中找到匹配的段落，已保留原有匹配结果。",
  "Book metadata is missing": "找不到图书元数据。",
  "Invalid stroke order font": "下载的笔顺字体格式无效。",
  "Could not read audio": "无法读取音频。",
  "Nakuru stopped before transcription finished": "转写尚未完成，Nakuru 已停止运行。",
  "Nakuru returned an unknown error": "Nakuru 返回了未知错误。",
  "Transcription task stopped unexpectedly": "转写任务意外中断。",
  "Transcription requires a CPU with AVX2 and FMA.": "转写需要支持 AVX2 和 FMA 的处理器。",
  "Image not found": "找不到图片。",
  "cancelled": "已取消。",
};

export function uiError(error: unknown): string {
  const raw = String(error);
  if (raw === "Client ID 格式无效，应为 xxx.apps.googleusercontent.com") {
    return t("Client ID 格式无效，应为 xxx.apps.googleusercontent.com", "Invalid Client ID. Expected xxx.apps.googleusercontent.com.");
  }
  if (raw === "更换 Client ID 时必须同时填写对应的 Client Secret") {
    return t("更换 Client ID 时必须同时填写对应的 Client Secret。", "Enter the matching Client Secret when changing the Client ID.");
  }
  if (raw === "请先在同步设置中填写你的 Google Cloud Desktop OAuth Client ID 与 Secret") {
    return t("请先在同步设置中填写 Google Cloud 桌面应用的 OAuth 客户端 ID 和密钥。", "Enter the Google Cloud desktop OAuth Client ID and Client Secret in Syncing first.");
  }
  if (raw === "Backup archive is empty") {
    return t("备份压缩包为空。", raw);
  }
  if (raw === "Backup archive is for Dictionaries, not Books") {
    return t("所选文件是词典备份，无法用于恢复书籍。", raw);
  }
  if (raw === "Backup archive is for Books, not Dictionaries") {
    return t("所选文件是书籍备份，无法用于恢复词典。", raw);
  }
  if (Object.hasOwn(messages, raw)) return t(messages[raw], raw);
  const translated = raw
    .replace(/^A book with the title "(.+)" is already imported$/, "已导入同名书籍《$1》。")
    .replace(/^Book (.+) was not found$/, "找不到书籍 $1。")
    .replace(/^(.+) is missing from Google Drive\.$/, "Google Drive 中缺少 $1。")
    .replace(/^Token exchange failed: /, "换取令牌失败：")
    .replace(/^Authorization failed: /, "授权失败：")
    .replace(/^Request failed with status /, "请求失败，状态码为 ")
    .replace(/^Failed to save /, "无法保存 ")
    .replace(/^The audio file could not be read: /, "无法读取音频文件：")
    .replace(/^Could not initialize HTTP client: /, "无法初始化网络客户端：")
    .replace(/^Could not download /, "无法下载 ")
    .replace(/^Downloaded (.+) failed verification$/, "下载的 $1 未通过校验。")
    .replace(/^Could not load /, "无法加载 ")
    .replace(/^Could not read /, "无法读取 ")
    .replace(/^Restore failed \((.*)\); previous data remains at /, "恢复失败（$1），原数据仍保存在 ")
    .replace(/cannot rename to (.+), a dictionary with that title already exists$/gm, "已有同名词典，无法重命名为“$1”。");
  return t(translated, raw);
}
