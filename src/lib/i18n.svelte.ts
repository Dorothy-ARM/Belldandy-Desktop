import { persisted } from "./persisted.svelte";

export type UiLocale = "zh-CN" | "en";

const store = persisted<{ locale: UiLocale }>("belldandyUiConfig", {
  locale: "zh-CN",
});

export const uiConfig = store.config;

if (typeof document !== "undefined") {
  document.documentElement.lang = uiConfig.locale;
}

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

// Translate display labels only, keeping the original option values intact.
const labels: Record<string, string> = {
  "Dependencies": "依赖项",
  "Attribution": "致谢",
  "Artwork": "美术设计",
  "Kanji Stroke Order Font": "汉字笔顺字体",
  "Off": "关闭",
  "On": "开启",
  "Page Turn": "翻页时",
  "Dimmed": "淡化",
  "Toggle": "点按显示",
  "Hidden": "隐藏",
  "System": "跟随系统",
  "Light": "浅色",
  "Dark": "深色",
  "Layout": "布局",
  "Display": "显示",
  "Popup": "词典弹窗",
  "Characters": "字数",
  "Pages": "页数",
  "Reader": "阅读器",
  "Chapters": "目录",
  "Highlights": "高亮",
  "Search": "书内搜索",
  "Appearance": "外观",
  "Yellow": "黄色",
  "Green": "绿色",
  "Blue": "蓝色",
  "Pink": "粉色",
  "Purple": "紫色",
  "Recent": "最近阅读",
  "Title": "书名",
  "Author": "作者",
  "Progress": "进度",
  "Time Read": "阅读时长",
  "Progress Bar": "进度条",
  "Percentage": "百分比",
  "Grid": "网格",
  "List": "列表",
  "Show": "显示",
  "Blur": "模糊",
  "Hide": "隐藏",
  "Week": "周",
  "Month": "月",
  "Year": "年",
  "All": "全部",
  "Low": "低",
  "Balanced": "均衡",
  "Maximum": "最高",
  "Background": "背景色",
  "Underline": "下划线",
  "Daily": "每天",
  "Weekly": "每周",
  "Monthly": "每月",
  "Auto": "自动",
  "Ascending": "升序",
  "Descending": "降序",
  "Disabled": "禁用",
  "Expand All": "全部展开",
  "Collapse All": "全部折叠",
  "Custom": "自定义",
  "Books": "书籍",
  "Dictionaries": "词典",
  "Thin": "极细",
  "Extra Light": "特细",
  "Regular": "常规",
  "Medium": "中等",
  "Semi Bold": "半粗",
  "Bold": "粗体",
  "Extra Bold": "特粗",
  "Black": "极粗",
  "ExtraLight": "特细",
  "SemiBold": "半粗",
  "ExtraBold": "特粗",
  "Normal": "常规",
  "Scan Modifier": "扫描修饰键",
  "Entry Scroll Modifier": "切换词条修饰键",
  "Previous Cue": "上一句",
  "Next Cue": "下一句",
  "Repeat Cue": "重播当前句",
  "Play / Pause": "播放 / 暂停",
  "Exit Reader": "退出阅读器",
  "Pause / Resume Statistics": "暂停 / 继续统计",
  "Manual Bookmark": "手动添加书签",
  "Previous Page": "上一页",
  "Next Page": "下一页",
  "Previous Entry": "上一词条",
  "Next Entry": "下一词条",
  "Mine Format 1": "按方案 1 制卡",
  "Mine Format 2": "按方案 2 制卡",
  "Mine Format 3": "按方案 3 制卡",
  "Play Audio": "播放发音",
  "Middle Click": "鼠标中键",
  "Right Click": "鼠标右键",
  "Back Button": "鼠标后退键",
  "Forward Button": "鼠标前进键",
};

export function uiLabel(key: string): string {
  return t(Object.hasOwn(labels, key) ? labels[key] : key, key);
}
