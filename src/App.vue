<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted, defineAsyncComponent, h, type Component, watch, provide } from "vue";
import { darkTheme, lightTheme, NConfigProvider, NLayout, NLayoutSider, NLayoutContent, NMenu, NIcon, NMessageProvider, NDialogProvider, createDiscreteApi } from "naive-ui";
import type { MenuOption } from "naive-ui";
import { ImagesOutline, HomeOutline, StatsChartOutline, SettingsOutline, GameControllerOutline, EllipsisVertical, SquareOutline, CopyOutline, RemoveOutline, CloseOutline, TrophyOutline, StarOutline } from "@vicons/ionicons5";
import HomeView from "./views/HomeView.vue";
import AboutModal from "./components/AboutModal.vue";
import AchievementToast from "./components/AchievementToast.vue";
import SidebarActions from "./components/SidebarActions.vue";
import AddGameFlow from "./components/AddGameFlow.vue";
import { useGamesStore } from "./stores/games";
import * as api from "./lib/tauri";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { PhysicalSize } from "@tauri-apps/api/dpi";
import { getVersion } from "@tauri-apps/api/app";
import { listen } from "@tauri-apps/api/event";
import { DEFAULT_ACCENT_COLOR, DEFAULT_APP_BG_DARK, DEFAULT_APP_BG_LIGHT } from "./lib/constants";
import { lightenColor, darkenColor, isValidHexColor } from "./lib/color";

// 懒加载非首屏视图，减少初始包体积（ECharts ~800KB 只在访问统计页时加载）
const StatsView = defineAsyncComponent(() => import("./views/StatsView.vue"));
const SettingsView = defineAsyncComponent(() => import("./views/SettingsView.vue"));
const AchievementsView = defineAsyncComponent(() => import("./views/AchievementsView.vue"));
const ReviewsView = defineAsyncComponent(() => import("./views/ReviewsView.vue"));

const gamesStore = useGamesStore();
const activeView = ref("home");
const collapsed = ref(false);

// 主题状态
const accentColor = ref(DEFAULT_ACCENT_COLOR);
// 明暗两套背景色各自独立：切换主题时按当前主题取对应那份注入 --gv-app-bg
const appBgDark = ref(DEFAULT_APP_BG_DARK);
const appBgLight = ref(DEFAULT_APP_BG_LIGHT);
const isDark = ref(true);
const isMaximized = ref(false);
const appVersion = ref("0.0.0");
const showAbout = ref(false);

// 视图组件映射，配合 keep-alive 和 component :is 使用
const viewComponents: Record<string, Component> = {
  home: HomeView,
  memories: defineAsyncComponent(() => import("./views/MemoriesView.vue")),
  stats: StatsView,
  achievements: AchievementsView,
  reviews: ReviewsView,
  settings: SettingsView,
};

const currentComponent = computed(() => viewComponents[activeView.value]);

// 动态主题覆盖
const themeOverrides = computed(() => ({
  common: {
    primaryColor: accentColor.value,
    primaryColorHover: lightenColor(accentColor.value, 15),
    primaryColorPressed: darkenColor(accentColor.value, 15),
    primaryColorSuppl: accentColor.value,
  }
}));

// 把当前主题对应的背景色注入 <html> 的 inline 变量。
// 坑：inline 变量优先级高于 `html.light-theme` 的 CSS 规则，若只写一个值，
// 切到亮色主题也会顶着暗色背景。故必须按 isDark 取对应那份；
// CSS 里 :root / html.light-theme 的两个默认值保留，作设置未加载完那一帧的兜底。
function applyAppBg() {
  const color = isDark.value ? appBgDark.value : appBgLight.value;
  document.documentElement.style.setProperty("--gv-app-bg", color);
}

// 暴露给设置页调用：改哪一套由 which 指定，只有当前主题那一套会立刻可见
function updateAppBg(which: "dark" | "light", color: string) {
  if (!isValidHexColor(color)) return;
  if (which === "dark") appBgDark.value = color;
  else appBgLight.value = color;
  applyAppBg();
}

// 从设置加载主题
async function loadThemeSettings() {
  try {
    const settings = await api.getSettings();
    // 主题色校验（2026-10-06）：DB 里的脏值（比如输入框里敲了一半的 "#63"）如果直通，
    // lightenColor/darkenColor 会按 parseInt 算出完全错误的颜色 → Naive UI 主题坏掉；
    // 更麻烦的是输入框本身会拒绝纠正非法值，用户被自己写坏的颜色卡住。
    // 运行时 updateAccentColor 与设置页 watch 都有这道校验，唯独启动加载这条路径漏了。
    accentColor.value =
      settings.accent_color && isValidHexColor(settings.accent_color)
        ? settings.accent_color
        : DEFAULT_ACCENT_COLOR;
    isDark.value = settings.theme !== "light";
    // 背景色同样要过校验：DB 里可能是敲了一半的 "#1"，或老库缺 key（后端已兜默认值）。
    // 非法值直接回退默认，避免整窗口刷成无效色。
    appBgDark.value =
      settings.app_bg_dark && isValidHexColor(settings.app_bg_dark)
        ? settings.app_bg_dark
        : DEFAULT_APP_BG_DARK;
    appBgLight.value =
      settings.app_bg_light && isValidHexColor(settings.app_bg_light)
        ? settings.app_bg_light
        : DEFAULT_APP_BG_LIGHT;
    applyAppBg();
  } catch (e) {
    console.error("加载主题设置失败:", e);
  }
}

// 暴露给子组件调用
function updateAccentColor(color: string) {
  // 校验合法性，避免非法值（如输入一半的 "#63"）导致 NaN 颜色与 Naive UI 报错
  if (!isValidHexColor(color)) return;
  accentColor.value = color;
}

function updateTheme(dark: boolean) {
  isDark.value = dark;
  document.documentElement.classList.toggle("light-theme", !dark);
}

// 通过 provide/inject 提供给子组件（替代全局 window 属性）
provide("accentColor", accentColor);
provide("updateAccentColor", updateAccentColor);
provide("updateTheme", updateTheme);
provide("updateAppBg", updateAppBg);

const menuOptions: MenuOption[] = [
  {
    label: "游戏库",
    key: "home",
    icon: () => h(NIcon, null, { default: () => h(HomeOutline) }),
  },
  {
    label: "游戏统计",
    key: "stats",
    icon: () => h(NIcon, null, { default: () => h(StatsChartOutline) }),
  },
  {
    label: "成就",
    key: "achievements",
    icon: () => h(NIcon, null, { default: () => h(TrophyOutline) }),
  },
  {
    label: "游戏手账",
    key: "reviews",
    icon: () => h(NIcon, null, { default: () => h(StarOutline) }),
  },
  {
    label: "游戏回忆",
    key: "memories",
    icon: () => h(NIcon, null, { default: () => h(ImagesOutline) }),
  },
  {
    label: "设置",
    key: "settings",
    icon: () => h(NIcon, null, { default: () => h(SettingsOutline) }),
  },
];

function handleMenuUpdate(key: string) {
  activeView.value = key;
}

// 标题栏拖拽与双击最大化
let lastMouseUpTime = 0;

async function handleTitleBarDrag(e: MouseEvent) {
  // 只响应左键
  if (e.button !== 0) return;

  const now = Date.now();
  const timeSinceLastUp = now - lastMouseUpTime;

  // 如果距离上次鼠标释放 < 300ms，视为双击 -> 最大化
  if (timeSinceLastUp < 300) {
    await handleToggleMaximize();
    return;
  }

  // 单击拖拽：立即启动
  await getCurrentWindow().startDragging();
  // startDragging() 返回说明鼠标已释放，记录释放时间
  lastMouseUpTime = Date.now();
}

// 窗口控制
async function handleMinimize() {
  await getCurrentWindow().minimize();
}

async function handleToggleMaximize() {
  await getCurrentWindow().toggleMaximize();
  isMaximized.value = await getCurrentWindow().isMaximized();
}

async function handleClose() {
  await getCurrentWindow().close();
}

// 监听主题变化，更新 CSS 变量
watch([accentColor, isDark, appBgDark, appBgLight], () => {
  document.documentElement.style.setProperty("--accent-color", accentColor.value);
  document.documentElement.classList.toggle("light-theme", !isDark.value);
  // 背景色必须按当前主题重算：切主题时 inline 变量不会自己换值
  applyAppBg();
});

// 监听窗口关闭事件，弹出自定义确认对话框
let unlistenClose: (() => void) | null = null;

// ---- 视口看门狗：自愈 WebView2 渲染进程偶发丢失 resize 的竞态 ----
//
// 症状（2026-09-16 实拍）：点最大化后窗口本体已铺满，但页面布局停在旧视口
// （DOM 卡在左上角，其余区域露出网页背景色）。实测 14 种窗口路径无法在开发
// 环境复现：窗口 HWND 全部正确拉伸（wry WM_SIZE → SetBounds 链路完好），
// 唯 Chromium 渲染进程没收到 resize —— 属 WebView2 内部竞态，应用层无根因
// 可修，只能检测 + 重放 resize 自愈，并把证据落日志（log_frontend_diag）。
let vpToken = 0; // 防抖令牌：resize 风暴中只保留最新一次检测
let vpRepairCount = 0; // 同一段 resize 内的自愈次数（上限 2，防循环折腾）
let vpRepairing = false; // 自愈动作进行中：它自己引发的 resize 不再复查，避免自我激发的抖动循环

/// 期望尺寸的合理下限（2026-10-06）。
/// 真故障不会小于窗口最小尺寸约束（tauri.conf.json 是 900x600）；而**窗口最小化**时
/// Windows 报出的是图标尺寸（实测日志里 15 次「期望=144x19」全是这一类）。
const VP_MIN_EXPECT_W = 400;
const VP_MIN_EXPECT_H = 300;

async function viewportGuardCheck(expectW: number, expectH: number) {
  const token = ++vpToken;
  // 给正常链路留出完成时间（拖动边缘的连续 resize 期间，令牌失效的旧检查直接让位）
  await new Promise((r) => setTimeout(r, 160));
  if (token !== vpToken) return;
  if (vpRepairing) return; // 自愈动作自身引发的 resize，跳过复查

  // 【合理性闸门】最小化时页面仍保持最小化前的布局，而期望值变成了图标尺寸 →
  // 旧实现会把它误判成"视口未跟随"并去 setSize 自愈 —— 自愈本身成了误报源，
  // 还可能把窗口压成畸形尺寸。小于下限的值一律只记录、不改窗口。
  if (expectW < VP_MIN_EXPECT_W || expectH < VP_MIN_EXPECT_H) {
    const win = getCurrentWindow();
    if (await win.isMinimized()) return; // 最小化是正常状态，不是视口故障
    const detail = `期望尺寸 ${expectW}x${expectH} 不在合理区间，已跳过自愈`;
    console.warn("[viewport-guard]", detail);
    api.logDiag(detail).catch(() => {});
    return;
  }

  const dw = Math.abs(window.innerWidth - expectW);
  const dh = Math.abs(window.innerHeight - expectH);
  if (dw <= 2 && dh <= 2) {
    vpRepairCount = 0; // 视口健康（或自愈成功），清零计数
    return;
  }
  if (vpRepairCount >= 2) return; // 两轮自愈仍卡死：放弃，避免无限循环
  vpRepairCount += 1;

  const win = getCurrentWindow();
  const detail = `视口未跟随窗口尺寸: 页面=${window.innerWidth}x${window.innerHeight} 期望=${expectW}x${expectH}（自愈第 ${vpRepairCount}/2 次）`;
  console.error("[viewport-guard]", detail);
  api.logDiag(detail).catch(() => {});

  vpRepairing = true;
  try {
    if (await win.isMaximized()) {
      // 最大化态：重放一次「还原 → 最大化」，整条 resize 链路重走一遍
      await win.unmaximize();
      await new Promise((r) => setTimeout(r, 250));
      await win.maximize();
    } else {
      // 普通态：物理尺寸抖动 1px，强制 wry 重新 SetBounds
      const size = await win.outerSize();
      await win.setSize(new PhysicalSize(size.width - 1, size.height - 1));
      await new Promise((r) => setTimeout(r, 120));
      await win.setSize(new PhysicalSize(size.width, size.height));
    }
  } finally {
    vpRepairing = false;
  }
  // 自愈动作本身会再触发 onResized → 由下一轮回调复查；同步标题栏图标状态
  isMaximized.value = await win.isMaximized();
}

function expectViewportFrom(physical: { width: number; height: number }) {
  const dpr = window.devicePixelRatio || 1;
  return viewportGuardCheck(Math.round(physical.width / dpr), Math.round(physical.height / dpr));
}

onMounted(async () => {
  await gamesStore.setupEventListeners();
  await gamesStore.loadGames();
  await loadThemeSettings();
  document.documentElement.style.setProperty("--accent-color", accentColor.value);

  // 后台检查存档路径状态（不阻塞 UI）
  gamesStore.checkSavePaths().catch((e) => {
    console.error("启动时检查存档路径失败:", e);
  });

  // 获取应用版本号
  try {
    appVersion.value = await getVersion();
  } catch (e) {
    console.error("获取版本号失败:", e);
  }

  // 监听最大化状态变化
  const win = getCurrentWindow();
  isMaximized.value = await win.isMaximized();

  // 视口看门狗：注册 resize 监听 + 启动时主动查一次（竞态也可能发生在启动路径）
  unlistenResize = await win.onResized(({ payload }) => {
    void expectViewportFrom(payload);
  });
  void expectViewportFrom(await win.innerSize());

  // 每次弹出时使用当前主题创建 discrete API，确保主题实时同步
  unlistenClose = await listen("close-requested", () => {
    const { dialog } = createDiscreteApi(["dialog"], {
      configProviderProps: {
        theme: isDark.value ? darkTheme : lightTheme,
        themeOverrides: themeOverrides.value,
      },
    });
    dialog.warning({
      title: "关闭确认",
      content: "您想要最小化到系统托盘，还是直接退出程序？",
      positiveText: "最小化到托盘",
      negativeText: "直接退出",
      closable: true,
      onPositiveClick: () => {
        getCurrentWindow().hide();
      },
      onNegativeClick: () => {
        api.quitApp();
      },
    });
  });
});

// 清理事件监听器
let unlistenResize: (() => void) | null = null;
onUnmounted(() => {
  gamesStore.cleanupEventListeners();
  unlistenClose?.();
  unlistenResize?.();
});
</script>

<template>
  <n-message-provider>
    <n-dialog-provider>
    <n-config-provider :theme="isDark ? darkTheme : lightTheme" :theme-overrides="themeOverrides">
      <div class="app-container">
        <!-- 自定义标题栏 -->
        <div class="title-bar" @mousedown="handleTitleBarDrag">
          <div class="title-bar-left">
            <n-icon size="16" :color="accentColor">
              <GameControllerOutline />
            </n-icon>
            <span class="title-bar-text">Game Vault</span>
          </div>
          <div class="title-bar-controls">
            <button class="about-btn" @mousedown.stop @click="showAbout = true" title="关于">
              <n-icon size="16"><EllipsisVertical /></n-icon>
            </button>
            <button class="title-btn" @mousedown.stop @click="handleMinimize" title="最小化">
              <n-icon size="16"><RemoveOutline /></n-icon>
            </button>
            <button class="title-btn" @mousedown.stop @click="handleToggleMaximize" title="最大化">
              <n-icon size="14">
                <CopyOutline v-if="isMaximized" />
                <SquareOutline v-else />
              </n-icon>
            </button>
            <button class="title-btn title-btn-close" @mousedown.stop @click="handleClose" title="关闭">
              <n-icon size="16"><CloseOutline /></n-icon>
            </button>
          </div>
        </div>

        <!-- 主布局 -->
        <n-layout has-sider style="flex: 1; overflow: hidden" @contextmenu.prevent>
          <!-- 侧边栏 -->
          <n-layout-sider
            bordered
            :collapsed="collapsed"
            :collapsed-width="64"
            :width="200"
            collapse-mode="width"
            show-trigger
            @collapse="collapsed = true"
            @expand="collapsed = false"
            :native-scrollbar="false"
          >
            <div class="sider-inner">
              <div class="logo" :class="{ collapsed }">
                <n-icon size="28" :color="accentColor">
                  <GameControllerOutline />
                </n-icon>
                <span v-if="!collapsed" class="logo-text" :style="{ color: accentColor }">Game Vault</span>
              </div>
              <n-menu
                :collapsed="collapsed"
                :collapsed-width="64"
                :collapsed-icon-size="22"
                :options="menuOptions"
                :value="activeView"
                @update:value="handleMenuUpdate"
              />
              <!-- 全局动作（刷新 / 添加游戏）：与当前视图无关，常驻左下角 -->
              <SidebarActions :collapsed="collapsed" />
            </div>
          </n-layout-sider>

          <!-- 主内容区 -->
          <n-layout-content :native-scrollbar="false" class="main-layout-content">
            <div class="main-content">
              <keep-alive>
                <component :is="currentComponent" />
              </keep-alive>
            </div>
          </n-layout-content>
        </n-layout>
      </div>

      <!-- 关于对话框 -->
      <AboutModal :show="showAbout" :version="appVersion" @close="showAbout = false" />
      <!-- 添加游戏流程（弹窗宿主与视图解耦，任何页面都能唤起） -->
      <AddGameFlow />
      <!-- 成就解锁通知 -->
      <AchievementToast />
    </n-config-provider>
    </n-dialog-provider>
  </n-message-provider>
</template>

<style>
/* ===== 主题令牌（亮色主题可读性修复）=====
   病灶：亮色主题只把大背景刷成浅色（见下方 .light-theme .n-layout / .main-content），
   各组件里大量文字色却仍是深色主题专用的浅灰 / 半透明白 —— 半透明白叠在白底上
   等于直接消失，#888 / #aaa 一类在 #f5f5f5 上只有 2~3.5:1 对比度。
   解法：文字色统一走令牌。暗色取值与既有硬编码逐档对应（暗色零回归），
   亮色取值给足 4.5:1 以上对比度。 */
:root {
  /* 全窗口统一底色（2026-11-10 老爷选定中性黑 #101014）：
     标题栏 / 侧栏 / 主区共用这一个值。取值 = Naive UI 暗色 bodyColor，
     与弹窗、下拉等浮层同源，三块不再各画各的颜色。 */
  --gv-app-bg: #101014;
  --gv-text: #e0e0e0;                          /* 主文字 */
  --gv-text-strong: #ddd;                      /* 次主文字 */
  --gv-text-muted: #aaa;                       /* 次级说明 */
  --gv-text-dim: #888;                         /* 三级标签 / 时间 */
  --gv-text-faint: #666;                       /* 极弱占位 */
  --gv-text-ghost: rgba(255, 255, 255, 0.45);  /* 提示 / 未设置值 */
  --gv-code-bg: rgba(255, 255, 255, 0.08);     /* 行内 code 底 */
}

html.light-theme {
  --gv-app-bg: #f5f5f5;                       /* 亮色同口径：单一底色 */
  --gv-text: #1f2430;
  --gv-text-strong: #303644;
  --gv-text-muted: #454c5b;
  --gv-text-dim: #565e6d;
  --gv-text-faint: #5f6775;
  --gv-text-ghost: rgba(0, 0, 0, 0.6);
  --gv-code-bg: rgba(0, 0, 0, 0.06);

  /* 成就页 / 成就抽屉 / 手账沿用的历史变量，此前全项目未定义、一直吃 var()
     的 fallback（深底 + 浅字）。只在亮色下补齐：面板转浅底、文字转深色；
     深色主题继续吃 fallback，视觉零变化。 */
  --panel: #ffffff;
  --panel-2: #f3f5f9;
  --border: rgba(0, 0, 0, 0.1);
  --text: #1f2430;
  --text-dim: #565e6d;
  --text-secondary: #454c5b;
  --text-color: rgba(0, 0, 0, 0.85);
}

* {
  margin: 0;
  padding: 0;
  box-sizing: border-box;
}

/* 从 html 层就开始设置背景，杜绝任何露黑的可能 */
html {
  background-color: var(--gv-app-bg);
}

body {
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif;
  background: var(--gv-app-bg);
  color: #e0e0e0;
  transition: background 0.3s, color 0.3s;
  /* 桌面应用观感：默认禁止拖选文字。网页式的"拖一下选中半屏字"很突兀，
     而且误选后要连点好几下才清得掉 */
  user-select: none;
  -webkit-user-select: none;
}

/* 放行真正需要选中的地方：输入类元素，以及显式标了 .selectable 的文本
   （exe 路径、启动参数、存档路径这类是要能复制的） */
input,
textarea,
[contenteditable="true"],
.selectable,
.selectable * {
  user-select: text;
  -webkit-user-select: text;
}

/* ===== 全窗口统一底色 =====
   旧实现：标题栏 #16213e 纯色、侧栏吃 Naive UI 默认 #18181c、主区自绘蓝紫渐变，
   三块颜色互不相同；同一渐变还在 body / .n-layout / .main-content 各画一遍，
   折叠侧栏（200↔64）时渐变盒子宽度变化，主区色调会跟着漂移。
   现在全部收敛到单一令牌 --gv-app-bg，分区只靠 1px 分隔线。
   Naive UI 的布局组件靠内联 --n-color 上色，必须用 !important 才压得住。 */
.n-layout,
.n-layout-sider,
.n-layout-content {
  background-color: var(--gv-app-bg) !important;
}

/* 侧栏折叠控件：Naive UI 默认给的是实心 popoverColor 与不透明混合色，
   铺在统一底色上会变成两块灰补丁，改成半透明让它随底色走。 */
.n-layout-toggle-button {
  background-color: rgba(255, 255, 255, 0.08) !important;
}
.n-layout-toggle-bar__top,
.n-layout-toggle-bar__bottom {
  background-color: rgba(255, 255, 255, 0.22) !important;
}
.n-layout-toggle-bar:hover .n-layout-toggle-bar__top,
.n-layout-toggle-bar:hover .n-layout-toggle-bar__bottom {
  background-color: rgba(255, 255, 255, 0.36) !important;
}
.light-theme .n-layout-toggle-button {
  background-color: rgba(0, 0, 0, 0.06) !important;
}
.light-theme .n-layout-toggle-bar__top,
.light-theme .n-layout-toggle-bar__bottom {
  background-color: rgba(0, 0, 0, 0.16) !important;
}
.light-theme .n-layout-toggle-bar:hover .n-layout-toggle-bar__top,
.light-theme .n-layout-toggle-bar:hover .n-layout-toggle-bar__bottom {
  background-color: rgba(0, 0, 0, 0.28) !important;
}

.main-content {
  padding: 24px;
  min-height: 100%;
  background: var(--gv-app-bg);
  transition: background 0.3s;
}

/* 亮色只需换令牌取值与文字色，不再为每块区域单独刷背景 */
.light-theme body {
  color: #333;
}

.app-container {
  display: flex;
  flex-direction: column;
  height: 100vh;
  overflow: hidden;
}

.title-bar {
  height: 32px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 0 8px 0 12px;
  background: var(--gv-app-bg);
  border-bottom: 1px solid rgba(255, 255, 255, 0.06);
  flex-shrink: 0;
  user-select: none;
  cursor: default;
}

.light-theme .title-bar {
  border-bottom: 1px solid rgba(0, 0, 0, 0.08);
}

.title-bar-left {
  display: flex;
  align-items: center;
  gap: 8px;
}

.title-bar-text {
  font-size: 12px;
  font-weight: 600;
  color: rgba(255, 255, 255, 0.7);
}

.light-theme .title-bar-text {
  color: rgba(0, 0, 0, 0.7);
}

.title-bar-controls {
  display: flex;
  align-items: center;
  gap: 2px;
}

.about-btn {
  width: 32px;
  height: 28px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: none;
  background: transparent;
  color: rgba(255, 255, 255, 0.6);
  cursor: pointer;
  border-radius: 4px;
  transition: background 0.15s, color 0.15s;
}

.about-btn:hover {
  background: rgba(255, 255, 255, 0.1);
  color: rgba(255, 255, 255, 0.9);
}

.light-theme .about-btn {
  color: rgba(0, 0, 0, 0.6);
}

.light-theme .about-btn:hover {
  background: rgba(0, 0, 0, 0.06);
  color: rgba(0, 0, 0, 0.9);
}

.title-btn {
  width: 36px;
  height: 28px;
  display: flex;
  align-items: center;
  justify-content: center;
  border: none;
  background: transparent;
  color: rgba(255, 255, 255, 0.7);
  cursor: pointer;
  border-radius: 4px;
  transition: background 0.15s, color 0.15s;
}

.title-btn:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}

.light-theme .title-btn {
  color: rgba(0, 0, 0, 0.7);
}

.light-theme .title-btn:hover {
  background: rgba(0, 0, 0, 0.06);
  color: #000;
}

.title-btn-close:hover {
  background: #e81123;
  color: #fff;
}

.light-theme .title-btn-close:hover {
  background: #e81123;
  color: #fff;
}

/* 侧栏内容：min-height 撑满「窗口高度 - 标题栏 32px」，配合子项 margin-top:auto
   把左下角的刷新/添加按钮压到底部。不用 height:100%——sider 内部是
   NScrollbar 的容器，百分比高度在 auto 高度链上不生效。 */
.sider-inner {
  display: flex;
  flex-direction: column;
  min-height: calc(100vh - 32px);
}

.logo {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 10px;
  padding: 20px 16px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.1);
}

.light-theme .logo {
  border-bottom: 1px solid rgba(0, 0, 0, 0.1);
}

.logo.collapsed {
  padding: 20px 0;
}

.logo-text {
  font-size: 18px;
  font-weight: 700;
  white-space: nowrap;
}
</style>
