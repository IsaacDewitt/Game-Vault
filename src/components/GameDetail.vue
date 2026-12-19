<script setup lang="ts">
import { ref, toRef, computed, watch, onMounted, onUnmounted, nextTick } from "vue";
import {
  NDrawer,
  NDrawerContent,
  NButton,
  NIcon,
  NSpace,
  NDivider,
  NGrid,
  NGi,
  NTooltip,
  NProgress,
  NDropdown,
  NInput,
  useMessage,
} from "naive-ui";
import {
  PlayOutline,
  StopOutline,
  HeartOutline,
  Heart,
  TrashOutline,
  GameControllerOutline,
  ImageOutline,
  CheckmarkCircleOutline,
  TrophyOutline,
  TimeOutline,
  FolderOpenOutline,
  ImagesOutline,
  CreateOutline,
  AddOutline,
  CloseOutline,
} from "@vicons/ionicons5";
import CoverPickerModal from "./CoverPickerModal.vue";
import GameInfoEditModal from "./GameInfoEditModal.vue";
import LaunchArgsModal from "./LaunchArgsModal.vue";
import { invoke,convertFileSrc } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open } from "@tauri-apps/plugin-dialog";
import type { Game, PlaySessionDetail } from "../lib/tauri";
import type { LaunchState } from "../lib/launchState";
import * as api from "../lib/tauri";
import { formatPlayTime, formatDate } from "../lib/format";
import { useGamesStore } from "../stores/games";
import { useCoverImage } from "../lib/useCoverImage";

const props = defineProps<{
  game: Game;
  isActive?: boolean;
  /** 启动三态（后端真相源）；旧调用方可只传 isActive */
  launchState?: LaunchState | null;
}>();

const emit = defineEmits<{
  close: [];
  launch: [];
  /** 停止计时（不关闭游戏进程） */
  stop: [];
  favorite: [];
  delete: [];
  setStatus: [status: string];
}>();

/** 只有后端确认「正式计时中」才把主按钮换成「停止游戏」 */
const state = computed<LaunchState | null>(
  () => props.launchState ?? (props.isActive ? "playing" : null),
);
const backdrop=ref("");
watch(()=>props.game.id,async game=>{
  backdrop.value="";
  const paths=await invoke<Record<string,string>>("shot_paths",{keys:[],game}).catch(()=>({}));
  if(game===props.game.id && Object.values(paths).length)backdrop.value=convertFileSrc(Object.values(paths)[0] as string);
},{immediate:true});
async function resetBackdrop(){
  await invoke("set_backdrop",{game:props.game.id,key:""});
  backdrop.value="";
}
const actionLabel = computed(() => {
  switch (state.value) {
    case "playing":
      return "停止游戏";
    case "updating":
      return "客户端更新中";
    case "launching":
      return "启动中…";
    default:
      return "启动游戏";
  }
});
function handleAction() {
  if (state.value === "playing") {
    emit("stop");
  } else if (!state.value) {
    emit("launch");
  }
}

// 阻止 drawer 遮罩层的右键默认菜单（Naive UI 内部渲染的 mask 元素，Vue 的 @contextmenu.prevent 管不到）
// 仅拦截遮罩层本身，避免像之前那样在 document 上全局禁用右键（会导致输入框粘贴菜单等全部失效）
const preventMaskContextMenu = (e: MouseEvent) => {
  const target = e.target as HTMLElement | null;
  if (target?.classList?.contains("n-drawer-mask")) {
    e.preventDefault();
  }
};
onMounted(() => document.addEventListener("contextmenu", preventMaskContextMenu));
onUnmounted(() => document.removeEventListener("contextmenu", preventMaskContextMenu));

/** 平台展示名（本地游戏不显示此行） */
const platformLabel = computed(() => {
  const p = props.game?.platform;
  if (p === "steam") return "Steam";
  if (p === "epic") return "Epic";
  return "";
});

// ==================== 信息区「点击改名」（中文名 / 英文名） ====================
// 就地编辑：点一下行 → 变输入框 → 失焦/回车提交，Esc 取消。
// 中文名走 renameGame（改的是展示名/去重键），英文名走 updateGameMeta({ nameEn })。
type InlineNameField = "name" | "name_en";
const editingField = ref<InlineNameField | null>(null);
const inlineName = ref("");
const inlineNameEn = ref("");
const nameEditRef = ref<InstanceType<typeof NInput> | null>(null);
const nameEnEditRef = ref<InstanceType<typeof NInput> | null>(null);

/** 进入某字段的就地编辑态（预填当前值），并把焦点交给输入框 */
function startNameEdit(field: InlineNameField) {
  editingField.value = field;
  inlineName.value = props.game.name ?? "";
  inlineNameEn.value = props.game.name_en ?? "";
  nextTick(() => {
    const r = field === "name" ? nameEditRef.value : nameEnEditRef.value;
    r?.focus();
  });
}

/** 放弃就地编辑，不改动任何数据 */
function cancelNameEdit() {
  editingField.value = null;
}

/**
 * 提交就地编辑。
 * - 中文名：空值或未变 → 不动；否则改展示名。
 * - 英文名：空串 → 清除（哨兵语义）；未变 → 不动。
 */
async function commitNameEdit() {
  const field = editingField.value;
  if (!field) return;
  editingField.value = null;
  try {
    if (field === "name") {
      const name = inlineName.value.trim();
      if (!name || name === props.game.name) return;
      // 后端改名会顺带语言归位（纯 ASCII 补 name_en / 中文名清 name_en），
      // store 已把返回的 name + name_en 一并写回，这里同步就地编辑的两个预填值，
      // 免得再进编辑态时拿着旧值把新值覆盖回去。
      const updated = await store.renameGame(props.game.id, name);
      inlineNameEn.value = updated.name_en ?? "";
      message.success("中文名已更新");
    } else {
      const trimmed = inlineNameEn.value.trim();
      const current = props.game.name_en ?? "";
      if (trimmed === current) return;
      await store.updateGameMeta(props.game.id, { nameEn: trimmed });
      message.success(trimmed ? "英文名已更新，点「刷新封面」可重新拉取封面" : "英文名已清除");
    }
  } catch (e) {
    message.error(e instanceof Error ? e.message : String(e));
  }
}

const store = useGamesStore();
const message = useMessage();
const fetchingLlm = ref(false);

// 封面选择器状态
const showCoverPicker = ref(false);
// 手动填写信息弹窗状态
const showEditInfoModal = ref(false);
const showLaunchArgsModal = ref(false);

// ---- 抽屉顶部拖动窗口（2026-09-21） ----
// 详情抽屉的遮罩铺满整窗，盖住了主标题栏，于是"打开详情就再也拖不动窗口"。
// 让抽屉 header 承担同样职责：按住拖动移动窗口、双击最大化，手感与主标题栏一致。
// （header 里目前只有标题文字；将来若加图标按钮，记得给按钮挂 @mousedown.stop）
let lastHeaderMouseUpTime = 0;

async function handleHeaderDrag(e: MouseEvent) {
  if (e.button !== 0) return; // 只响应左键

  const now = Date.now();
  if (now - lastHeaderMouseUpTime < 300) {
    // 与主标题栏同款：300ms 内再次按下视为双击 → 最大化/还原
    await getCurrentWindow().toggleMaximize();
    return;
  }
  await getCurrentWindow().startDragging();
  lastHeaderMouseUpTime = Date.now();
}


// 最近游玩记录
const recentSessions = ref<PlaySessionDetail[]>([]);

// 截图库信息（解析后的目录 + 已有截图数量）
const screenshotInfo = ref<api.ScreenshotDirInfo | null>(null);
const openingScreenshots = ref(false);

// 详情请求序号（2026-09-12）：本组件实例在切换游戏时被复用（父级未加 key），
// 快速切游戏时旧游戏的响应可能后到并覆盖新游戏的数据，故按序号丢弃过期响应。
let detailRequestSeq = 0;

async function loadScreenshotInfo(gameId: string, seq: number) {
  if (seq !== detailRequestSeq) return;
  screenshotInfo.value = null;
  try {
    const info = await api.getScreenshotDir(gameId);
    if (seq !== detailRequestSeq) return;
    screenshotInfo.value = info;
  } catch (e) {
    console.error("获取截图目录信息失败:", e);
    if (seq === detailRequestSeq) {
      screenshotInfo.value = null;
    }
  }
}

async function handleOpenScreenshots() {
  openingScreenshots.value = true;
  try {
    await api.openScreenshotDir(props.game.id);
    // 目录可能刚被创建，打开后刷新数量
    await loadScreenshotInfo(props.game.id, detailRequestSeq);
  } catch (e) {
    message.error("打开截图文件夹失败: " + (e as Error).toString());
  } finally {
    openingScreenshots.value = false;
  }
}

watch(
  () => props.game.id,
  async (gameId) => {
    if (gameId) {
      const seq = ++detailRequestSeq;
      try {
        const sessions = await api.getPlaySessions(gameId, 3);
        if (seq !== detailRequestSeq) return;
        recentSessions.value = sessions;
      } catch (e) {
        console.error("获取最近游玩记录失败:", e);
        if (seq === detailRequestSeq) {
          recentSessions.value = [];
        }
        return;
      }
      await loadScreenshotInfo(gameId, seq);
    }
  },
  { immediate: true }
);

// HLTB 数据计算
const hasHltb = computed(() =>
  props.game.hltb_main_story != null || props.game.hltb_main_extra != null || props.game.hltb_completionist != null
);

// 实际游玩时长（分钟）
const playedMinutes = computed(() => Math.round(props.game.play_time_seconds / 60));

// 主线进度百分比
const hltbProgress = computed(() => {
  if (!props.game.hltb_main_story || props.game.hltb_main_story === 0) return 0;
  return Math.min(100, Math.round((playedMinutes.value / props.game.hltb_main_story) * 100));
});

// 预计剩余时间（基于主线）
const hltbRemaining = computed(() => {
  if (!props.game.hltb_main_story) return null;
  const remaining = props.game.hltb_main_story - playedMinutes.value;
  if (remaining <= 0) return 0;
  return remaining;
});

function formatMinutes(minutes: number): string {
  if (minutes < 60) return `${minutes}分钟`;
  const hours = Math.floor(minutes / 60);
  const mins = minutes % 60;
  if (mins === 0) return `${hours}小时`;
  return `${hours}小时${mins}分钟`;
}

// 详情页展示大图，优先用原图（preferThumb = false）
const { coverImage, showPlaceholder, handleImageError } = useCoverImage(toRef(props, "game"), false);

// 标签颜色映射
const genreColorMap: Record<string, string> = {
  '动作': '#e74c3c',
  'Action': '#e74c3c',
  '冒险': '#e67e22',
  'Adventure': '#e67e22',
  '角色扮演': '#9b59b6',
  'RPG': '#9b59b6',
  '策略': '#3498db',
  'Strategy': '#3498db',
  '射击': '#e74c3c',
  'Shooter': '#e74c3c',
  '模拟': '#1abc9c',
  'Simulation': '#1abc9c',
  '体育': '#2ecc71',
  'Sports': '#2ecc71',
  '竞速': '#f39c12',
  'Racing': '#f39c12',
  '益智': '#f1c40f',
  'Puzzle': '#f1c40f',
  '恐怖': '#8e44ad',
  'Horror': '#8e44ad',
  '独立': '#95a5a6',
  'Indie': '#95a5a6',
  '休闲': '#1abc9c',
  'Casual': '#1abc9c',
  '格斗': '#c0392b',
  'Fighting': '#c0392b',
  '平台': '#2980b9',
  'Platform': '#2980b9',
  '解谜': '#f39c12',
  '开放世界': '#27ae60',
  'Open World': '#27ae60',
  '生存': '#d35400',
  'Survival': '#d35400',
  '多人': '#2980b9',
  'Multiplayer': '#2980b9',
  '单人': '#7f8c8d',
  'Singleplayer': '#7f8c8d',
  '奇幻': '#8e44ad',
  'Fantasy': '#8e44ad',
  '科幻': '#2c3e50',
  'Sci-Fi': '#2c3e50',
  '历史': '#795548',
  'Historical': '#795548',
};

// 预设调色板，用于未匹配的标签
const fallbackColors = ['#e74c3c', '#e67e22', '#f1c40f', '#2ecc71', '#3498db', '#9b59b6', '#1abc9c', '#e91e63'];

function getGenreColor(genre: string): string {
  if (genreColorMap[genre]) return genreColorMap[genre];
  // 简单哈希，确保同一标签始终同色
  let hash = 0;
  for (let i = 0; i < genre.length; i++) {
    hash = genre.charCodeAt(i) + ((hash << 5) - hash);
  }
  return fallbackColors[Math.abs(hash) % fallbackColors.length];
}

async function handleFetchInfoLlm() {
  fetchingLlm.value = true;
  try {
    await store.fetchGameInfoLlm(props.game.id);
    message.success("已通过 LLM 获取游戏信息");
  } catch (e) {
    message.error("LLM 获取失败: " + (e as Error).toString());
  } finally {
    fetchingLlm.value = false;
  }
}

async function handleChangeCover() {
  try {
    const selected = await open({
      multiple: false,
      filters: [
        {
          name: "图片",
          extensions: ["jpg", "jpeg", "png", "webp"],
        },
      ],
      title: "选择封面图片",
    });
    if (selected) {
      await store.setCover(props.game.id, selected as string);
    }
  } catch (e) {
    console.error("更换封面失败:", e);
  }
}

// 封面来源下拉菜单（三源并列，互不合并）
const coverDropdownOptions = [
  { label: "从本地选择", key: "local" },
  { label: "使用 Steam 官方封面", key: "steam" },
  { label: "从 SteamGridDB 选择", key: "steamgriddb" },
];

async function handleCoverDropdown(key: string) {
  if (key === "local") {
    handleChangeCover();
  } else if (key === "steam") {
    await useSteamCover();
  } else if (key === "steamgriddb") {
    showCoverPicker.value = true;
  }
}

/** Steam 官方封面：按 appid 直取 Valve 图床，不经 SteamGridDB */
async function useSteamCover() {
  const tip = message.loading("正在获取 Steam 官方封面…", { duration: 0 });
  try {
    await store.setCoverFromSteam(props.game.id);
    message.success("已使用 Steam 官方封面");
  } catch (e) {
    message.error(e?.toString() || "设置 Steam 官方封面失败");
  } finally {
    tip.destroy();
  }
}

async function handleOpenExeFolder() {
  if (!props.game.exe_path) return;
  try {
    await api.openSavePath(props.game.exe_path);
  } catch (e) {
    message.error("打开文件夹失败: " + (e as Error).toString());
  }
}

async function handleChangeExePath() {
  try {
    const selected = await open({
      multiple: false,
      filters: [
        {
          name: "可执行文件",
          extensions: ["exe"],
        },
      ],
      title: "选择游戏可执行文件",
    });
    if (selected) {
      await store.updateExePath(props.game.id, selected as string);
      message.success("可执行文件路径已更新，版本号已刷新");
    }
  } catch (e) {
    message.error("更新可执行文件路径失败: " + (e as Error).toString());
  }
}

// 存档路径相关方法
async function handleOpenSavePath(path: string) {
  try {
    await api.openSavePath(path);
  } catch (e) {
    message.error("打开路径失败: " + (e as Error).toString());
  }
}

async function handleChangeSavePath(index: number) {
  try {
    const selected = await open({
      multiple: false,
      directory: true,
      title: "选择存档文件夹",
    });
    if (selected) {
      const paths = [...(props.game.save_paths || [])];
      paths[index] = selected as string;
      await api.updateSavePaths(props.game.id, paths);
      // 更新本地游戏数据
      const updated = await api.getGameDetail(props.game.id);
      if (updated) {
        store.updateGameInStore(props.game.id, updated);
      }
      // 刷新存档路径状态图标
      store.updateSingleSavePathStatus(props.game.id);
      message.success("存档路径已更新");
    }
  } catch (e) {
    message.error("修改路径失败: " + (e as Error).toString());
  }
}

async function handleAddSavePath() {
  try {
    const selected = await open({
      multiple: false,
      directory: true,
      title: "选择存档文件夹",
    });
    if (selected) {
      const paths = [...(props.game.save_paths || []), selected as string];
      await api.updateSavePaths(props.game.id, paths);
      // 更新本地游戏数据
      const updated = await api.getGameDetail(props.game.id);
      if (updated) {
        store.updateGameInStore(props.game.id, updated);
      }
      // 刷新存档路径状态图标
      store.updateSingleSavePathStatus(props.game.id);
      message.success("存档路径已添加");
    }
  } catch (e) {
    message.error("添加路径失败: " + (e as Error).toString());
  }
}

async function handleRemoveSavePath(index: number) {
  const paths = [...(props.game.save_paths || [])];
  paths.splice(index, 1);
  try {
    await api.updateSavePaths(props.game.id, paths);
    // 更新本地游戏数据
    const updated = await api.getGameDetail(props.game.id);
    if (updated) {
      store.updateGameInStore(props.game.id, updated);
    }
    // 刷新存档路径状态图标
    store.updateSingleSavePathStatus(props.game.id);
    message.success("存档路径已删除");
  } catch (e) {
    message.error("删除失败: " + (e as Error).toString());
  }
}
</script>

<template>
  <n-drawer
    :show="true"
    :width="400"
    placement="right"
    @update:show="(val) => !val && emit('close')"
    @contextmenu.prevent
  >
    <n-drawer-content :native-scrollbar="false" @contextmenu.prevent>
      <template #header>
        <div class="detail-header" @mousedown="handleHeaderDrag">
          <span>{{ game.name }}</span>
        </div>
      </template>

      <!-- 封面图 -->
      <div class="cover-section" :class="{backdrop:!!backdrop}" :style="backdrop?{backgroundImage:'url('+JSON.stringify(backdrop)+')'}:{}">
        <n-button v-if="backdrop" size="tiny" style="position:absolute;right:8px;bottom:8px" @click="resetBackdrop">清除背景</n-button>
        <img
          v-if="!showPlaceholder && coverImage"
          :src="coverImage"
          :alt="game.name"
          class="cover-img"
          @error="handleImageError"
        />
        <div v-else class="cover-placeholder">
          <n-icon :component="GameControllerOutline" :size="48" />
        </div>
        <!-- 标签角标 -->
        <div v-if="game.genres && game.genres.length > 0" class="cover-tags">
          <span
            v-for="genre in game.genres"
            :key="genre"
            class="cover-tag"
            :style="{ background: getGenreColor(genre) }"
          >
            {{ genre }}
          </span>
        </div>
      </div>
      <!-- 更换封面按钮 -->
      <div class="change-cover-section">
        <n-dropdown
          :options="coverDropdownOptions"
          trigger="click"
          @select="handleCoverDropdown"
        >
          <n-button size="small" quaternary>
            <template #icon>
              <n-icon :component="ImageOutline" />
            </template>
            更换封面
          </n-button>
        </n-dropdown>
      </div>

      <!-- 操作按钮 -->
      <div class="actions-section">
        <n-space>
          <n-button
            :type="state === 'playing' ? 'error' : 'primary'"
            size="large"
            :disabled="state === 'launching' || state === 'updating'"
            @click="handleAction"
          >
            <template #icon>
              <n-icon :component="state === 'playing' ? StopOutline : PlayOutline" />
            </template>
            {{ actionLabel }}
          </n-button>
          <n-button v-if="state === 'launching' || state === 'updating'" @click="emit('stop')">取消等待</n-button>
          <n-button
            :type="game.status === 'completed' ? 'success' : 'default'"
            @click="emit('setStatus', game.status === 'completed' ? 'unplayed' : 'completed')"
          >
            <template #icon>
              <n-icon :component="game.status === 'completed' ? CheckmarkCircleOutline : TrophyOutline" />
            </template>
            {{ game.status === 'completed' ? '已通关' : '标记通关' }}
          </n-button>
          <n-button
            :type="game.is_favorite ? 'error' : 'default'"
            @click="emit('favorite')"
          >
            <template #icon>
              <n-icon :component="game.is_favorite ? Heart : HeartOutline" />
            </template>
          </n-button>
          <n-button @click="emit('delete')">
            <template #icon>
              <n-icon :component="TrashOutline" />
            </template>
          </n-button>
        </n-space>
      </div>

      <n-divider />

      <!-- 统计信息 -->
      <div class="stats-section">
        <n-grid :cols="2" :x-gap="12" :y-gap="12">
          <n-gi>
            <div class="stat-card">
              <div class="stat-label">游玩时长</div>
              <div class="stat-value">{{ formatPlayTime(game.play_time_seconds) }}</div>
            </div>
          </n-gi>
          <n-gi>
            <div class="stat-card">
              <div class="stat-label">启动次数</div>
              <div class="stat-value">{{ game.play_count }}</div>
            </div>
          </n-gi>
          <n-gi>
            <div class="stat-card">
              <div class="stat-label">上次游玩</div>
              <div class="stat-value">{{ formatDate(game.last_played) }}</div>
            </div>
          </n-gi>
          <n-gi>
            <div class="stat-card">
              <div class="stat-label">入库时间</div>
              <div class="stat-value">{{ formatDate(game.added_at) }}</div>
            </div>
          </n-gi>
        </n-grid>
      </div>

      <!-- HLTB 通关时长信息 -->
      <div v-if="hasHltb" class="hltb-section">
        <div class="section-title">
          <n-icon :component="TimeOutline" size="14" />
          预估通关时长
        </div>
        <n-grid :cols="3" :x-gap="8" :y-gap="8">
          <n-gi v-if="game.hltb_main_story">
            <div class="hltb-card">
              <div class="hltb-label">主线</div>
              <div class="hltb-value">{{ formatMinutes(game.hltb_main_story) }}</div>
            </div>
          </n-gi>
          <n-gi v-if="game.hltb_main_extra">
            <div class="hltb-card">
              <div class="hltb-label">主线+支线</div>
              <div class="hltb-value">{{ formatMinutes(game.hltb_main_extra) }}</div>
            </div>
          </n-gi>
          <n-gi v-if="game.hltb_completionist">
            <div class="hltb-card">
              <div class="hltb-label">完美通关</div>
              <div class="hltb-value">{{ formatMinutes(game.hltb_completionist) }}</div>
            </div>
          </n-gi>
        </n-grid>
        <!-- 主线进度 -->
        <div v-if="game.hltb_main_story && playedMinutes > 0" class="hltb-progress">
          <div class="hltb-progress-header">
            <span>主线进度</span>
            <span>{{ hltbProgress }}%</span>
          </div>
          <n-progress
            type="line"
            :percentage="hltbProgress"
            :show-indicator="false"
            :height="8"
            :border-radius="4"
          />
          <div class="hltb-progress-footer">
            <span>已玩 {{ formatMinutes(playedMinutes) }}</span>
            <span v-if="hltbRemaining !== null && hltbRemaining > 0">
              剩余约 {{ formatMinutes(hltbRemaining) }}
            </span>
            <span v-else-if="hltbRemaining === 0" style="color: #22c55e">已通关！</span>
          </div>
        </div>
      </div>

      <!-- 最近游玩记录 -->
      <div v-if="recentSessions.length > 0" class="recent-sessions-section">
        <div class="section-title">
          <n-icon :component="TimeOutline" size="14" />
          最近游玩记录
        </div>
        <div class="session-list">
          <div
            v-for="session in recentSessions"
            :key="session.id"
            class="session-item"
          >
            <span class="session-date">{{ formatDate(session.start_time) }}</span>
            <span class="session-duration">{{ formatPlayTime(session.duration_seconds) }}</span>
          </div>
        </div>
      </div>

      <n-divider />

      <!-- 获取游戏信息按钮 -->
      <div v-if="!game.description" class="fetch-info-section">
        <n-space>
          <n-button
            size="small"
            type="primary"
            :loading="fetchingLlm"
            @click="handleFetchInfoLlm"
          >
            使用 LLM 获取
          </n-button>
          <n-button
            size="small"
            @click="showEditInfoModal = true"
          >
            手动填写
          </n-button>
        </n-space>
      </div>

      <!-- 游戏介绍 -->
      <div v-if="game.description" class="description-section">
        <p class="description">{{ game.description }}</p>
      </div>

      <!-- 游戏信息 -->
      <div class="info-section">
        <div class="info-row" v-if="platformLabel">
          <span class="info-label">平台</span>
          <span class="info-value">{{ platformLabel }}</span>
        </div>
        <!-- 中文名 / 英文名：点击即可就地编辑（放在发行商等字段之前） -->
        <div class="info-row editable" @click="startNameEdit('name')">
          <span class="info-label">中文名</span>
          <template v-if="editingField === 'name'">
            <n-input
              ref="nameEditRef"
              v-model:value="inlineName"
              size="small"
              placeholder="中文名"
              class="inline-input"
              @blur="commitNameEdit"
              @keyup.enter="commitNameEdit"
              @keyup.esc="cancelNameEdit"
              @click.stop
            />
          </template>
          <template v-else>
            <span class="info-value">{{ game.name || "—" }}</span>
            <n-icon :component="CreateOutline" size="14" class="edit-icon" />
          </template>
        </div>
        <div class="info-row editable" @click="startNameEdit('name_en')">
          <span class="info-label">英文名</span>
          <template v-if="editingField === 'name_en'">
            <n-input
              ref="nameEnEditRef"
              v-model:value="inlineNameEn"
              size="small"
              placeholder="英文名（封面检索用，留空保存即清除）"
              class="inline-input"
              @blur="commitNameEdit"
              @keyup.enter="commitNameEdit"
              @keyup.esc="cancelNameEdit"
              @click.stop
            />
          </template>
          <template v-else>
            <span class="info-value">{{ game.name_en || "—" }}</span>
            <n-icon :component="CreateOutline" size="14" class="edit-icon" />
          </template>
        </div>
        <div class="info-row" v-if="game.developer">
          <span class="info-label">开发商</span>
          <span class="info-value">{{ game.developer }}</span>
        </div>
        <div class="info-row" v-if="game.publisher">
          <span class="info-label">发行商</span>
          <span class="info-value">{{ game.publisher }}</span>
        </div>
        <div class="info-row" v-if="game.release_date">
          <span class="info-label">发行日期</span>
          <span class="info-value">{{ game.release_date }}</span>
        </div>
        <div class="info-row clickable" v-if="game.exe_path" @click="handleOpenExeFolder">
          <span class="info-label">可执行文件</span>
          <span class="info-value path selectable">{{ game.exe_path }}</span>
          <n-tooltip trigger="hover">
            <template #trigger>
              <n-icon :component="CreateOutline" size="14" class="edit-icon" @click.stop="handleChangeExePath" />
            </template>
            修改路径
          </n-tooltip>
        </div>
        <div class="info-row" v-if="game.exe_version">
          <span class="info-label">游戏版本</span>
          <span class="info-value">{{ game.exe_version }}</span>
        </div>
        <!-- 启动参数：本地游戏**常驻**显示（空值也显示，否则用户找不到这个入口），
             右侧铅笔图标可编辑。平台游戏不显示——参数由客户端自己掌管 -->
        <div class="info-row" v-if="(game.platform ?? 'local') === 'local'">
          <span class="info-label">启动参数</span>
          <span
            class="info-value path selectable"
            :class="{ 'value-empty': !game.launch_args }"
          >
            {{ game.launch_args || "未设置" }}
          </span>
          <n-tooltip trigger="hover">
            <template #trigger>
              <n-icon
                :component="CreateOutline"
                size="14"
                class="edit-icon"
                @click.stop="showLaunchArgsModal = true"
              />
            </template>
            设置启动参数
          </n-tooltip>
        </div>
      </div>

      <!-- 截图库 -->
      <div class="screenshot-section">
        <div class="section-title">
          <n-icon :component="ImagesOutline" size="14" />
          截图库
          <n-button
            size="tiny"
            quaternary
            :loading="openingScreenshots"
            @click="handleOpenScreenshots"
            style="margin-left: auto"
          >
            <template #icon>
              <n-icon :component="FolderOpenOutline" />
            </template>
            打开
          </n-button>
        </div>
        <div v-if="screenshotInfo" class="screenshot-item" @click="handleOpenScreenshots">
          <span class="save-path-text selectable" :title="screenshotInfo.path">{{ screenshotInfo.path }}</span>
          <span v-if="screenshotInfo.count > 0" class="screenshot-count">
            {{ screenshotInfo.count }} 张
          </span>
          <span v-else class="screenshot-empty">暂无截图</span>
        </div>
        <div v-else class="save-path-empty">正在读取截图目录…</div>
      </div>

      <!-- 存档路径 -->
      <div class="save-paths-section">
        <div class="section-title">
          <n-icon :component="FolderOpenOutline" size="14" />
          存档路径
          <n-button
            size="tiny"
            quaternary
            @click="handleAddSavePath"
            style="margin-left: auto"
          >
            <template #icon>
              <n-icon :component="AddOutline" />
            </template>
            添加
          </n-button>
        </div>

        <div v-if="game.save_paths && game.save_paths.length > 0">
          <div
            v-for="(path, index) in game.save_paths"
            :key="index"
            class="save-path-item clickable"
            @click="handleOpenSavePath(path)"
          >
            <span class="save-path-text selectable" :title="path">{{ path }}</span>
            <n-icon
              :component="CreateOutline"
              size="14"
              class="edit-icon"
              @click.stop="handleChangeSavePath(index)"
            />
            <n-icon
              :component="CloseOutline"
              size="14"
              class="delete-icon"
              @click.stop="handleRemoveSavePath(index)"
            />
          </div>
        </div>
        <div v-else class="save-path-empty">
          暂无存档路径信息
        </div>
      </div>

    </n-drawer-content>
  </n-drawer>

  <!-- 封面选择器弹窗 -->
  <CoverPickerModal
    :show="showCoverPicker"
    :game-id="game.id"
    :game-name="game.name"
    @close="showCoverPicker = false"
    @cover-changed="emit('close')"
  />

  <!-- 手动填写游戏信息弹窗 -->
  <GameInfoEditModal
    :show="showEditInfoModal"
    :game="game"
    @close="showEditInfoModal = false"
    @saved="showEditInfoModal = false"
  />

  <!-- 启动参数弹窗（详情面板入口，与卡片右键菜单共用同一组件） -->
  <LaunchArgsModal
    :show="showLaunchArgsModal"
    :game="game"
    @close="showLaunchArgsModal = false"
    @saved="showLaunchArgsModal = false"
  />
</template>

<style scoped>
.detail-header {
  display: flex;
  align-items: center;
  gap: 8px;
  /* 这块可拖动窗口（见 handleHeaderDrag）：遮罩盖住了主标题栏，这里是详情态唯一的抓手 */
  cursor: default;
  user-select: none;
}

.cover-section {
  margin-bottom: 8px;
  border-radius: 8px;
  overflow: hidden;
  position: relative;
}

.cover-section.backdrop{background-size:cover;background-position:center;padding:20px}
.backdrop .cover-img{width:29%;border-radius:6px;box-shadow:0 5px 18px #0006}
.backdrop .cover-placeholder{visibility:hidden}
.cover-tags {
  position: absolute;
  top: 8px;
  left: 8px;
  display: flex;
  gap: 4px;
  flex-wrap: wrap;
}

.cover-tag {
  font-size: 11px;
  color: #fff;
  padding: 2px 8px;
  border-radius: 4px;
}

.cover-img {
  width: 100%;
  height: auto;
  display: block;
}

.cover-placeholder {
  width: 100%;
  height: 200px;
  background: #2a2a3e;
  display: flex;
  align-items: center;
  justify-content: center;
  color: #555;
}

.change-cover-section {
  display: flex;
  justify-content: flex-end;
  margin-bottom: 16px;
}

.actions-section {
  margin-bottom: 16px;
}

.stats-section {
  margin-bottom: 16px;
}

.stat-card {
  background: rgba(255, 255, 255, 0.05);
  border-radius: 8px;
  padding: 12px;
  text-align: center;
}

.stat-label {
  font-size: 12px;
  color: var(--gv-text-dim);
  margin-bottom: 4px;
}

.stat-value {
  font-size: 16px;
  font-weight: 600;
  color: var(--gv-text);
}

.info-section {
  margin-bottom: 16px;
}

.info-row {
  display: flex;
  justify-content: space-between;
  padding: 8px 0;
  border-bottom: 1px solid rgba(255, 255, 255, 0.05);
}

.info-label {
  color: var(--gv-text-dim);
  font-size: 13px;
}

.info-value {
  color: var(--gv-text);
  font-size: 13px;
  max-width: 60%;
  text-align: right;
}

.info-value.path {
  font-size: 11px;
  word-break: break-all;
}

/* 未设置参数时的占位文字：压暗一档，与真实值区分 */
.info-value.value-empty {
  color: var(--gv-text-ghost);
}

.info-row.clickable {
  cursor: pointer;
  align-items: center;
  gap: 8px;
  transition: background-color 0.2s;
  border-radius: 4px;
  padding: 8px 4px;
}

.info-row.clickable:hover {
  background-color: rgba(255, 255, 255, 0.05);
}

/* 可就地编辑的信息行（中文名 / 英文名）：整行可点，悬停淡底。
 *
 * 对齐要点（2026-10-05 修）：其它行只有「标签 + 值」，靠 space-between 让值贴右缘；
 * 本行多出的笔形图标若参与 flex 布局，会把值顶得比别行靠左，右缘参差。
 *
 * 解法：图标**绝对定位**脱离文档流（悬停时钉在行右缘内侧的 4px 留白处），
 * 行的 padding 与普通 `.info-row` **完全一致**（`8px 0`），值照旧走 space-between
 * 贴右 —— 这样左右两缘都与上下各行逐像素对齐。
 * 注意：切勿为了给图标腾位置而改成 `padding: 8px 20px 8px 4px` 之类的不对称内边距，
 * 那会让本行整体右移/左偏，正是上一版「与其他行对不齐」的成因。
 */
.info-row.editable {
  cursor: pointer;
  align-items: center;
  transition: background-color 0.2s;
  border-radius: 4px;
  padding: 8px 0;
  position: relative;
}

.info-row.editable:hover {
  background-color: rgba(255, 255, 255, 0.05);
}

.info-row.editable .edit-icon {
  position: absolute;
  right: 0;
  top: 50%;
  transform: translateY(-50%);
  opacity: 0;
  transition: opacity 0.2s;
  color: var(--gv-text-dim);
  pointer-events: none;
}

.info-row.editable:hover .edit-icon {
  opacity: 0.8;
}

/* 编辑态：输入框贴右、宽度上限与 `.info-value` 同口径，保证切换不跳位 */
.info-row.editable .n-input {
  flex: 1;
  max-width: 60%;
  margin-left: auto;
}

:global(.light-theme) .info-row.editable:hover {
  background-color: rgba(0, 0, 0, 0.05);
}

.info-row.clickable .edit-icon {
  opacity: 0.5;
  transition: opacity 0.2s;
  flex-shrink: 0;
  color: var(--gv-text-dim);
  cursor: pointer;
}

.info-row.clickable:hover .edit-icon {
  opacity: 1;
}

.description {
  font-size: 13px;
  line-height: 1.6;
  color: var(--gv-text-muted);
}

.fetch-info-section {
  margin-bottom: 16px;
}

.description-section {
  margin-bottom: 16px;
}

.hltb-section {
  margin-bottom: 16px;
}

.section-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
  font-weight: 600;
  color: var(--gv-text-muted);
  margin-bottom: 10px;
}

.hltb-card {
  background: rgba(255, 255, 255, 0.05);
  border-radius: 6px;
  padding: 8px;
  text-align: center;
}

.hltb-label {
  font-size: 11px;
  color: var(--gv-text-dim);
  margin-bottom: 2px;
}

.hltb-value {
  font-size: 13px;
  font-weight: 600;
  color: var(--gv-text);
}

.hltb-progress {
  margin-top: 10px;
  padding: 10px;
  background: rgba(255, 255, 255, 0.03);
  border-radius: 6px;
}

.hltb-progress-header {
  display: flex;
  justify-content: space-between;
  font-size: 12px;
  color: var(--gv-text-muted);
  margin-bottom: 6px;
}

.hltb-progress-footer {
  display: flex;
  justify-content: space-between;
  font-size: 11px;
  color: var(--gv-text-dim);
  margin-top: 6px;
}

.recent-sessions-section {
  margin-bottom: 16px;
}

.session-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.session-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 8px 12px;
  background: rgba(255, 255, 255, 0.05);
  border-radius: 6px;
}

.session-date {
  font-size: 13px;
  color: var(--gv-text-muted);
}

.session-duration {
  font-size: 13px;
  font-weight: 600;
  color: var(--gv-text);
}

.screenshot-section {
  margin-bottom: 16px;
}

.screenshot-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 4px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.05);
  border-radius: 4px;
  cursor: pointer;
  transition: background-color 0.2s;
}

.screenshot-item:hover {
  background-color: rgba(255, 255, 255, 0.05);
}

.screenshot-count {
  flex-shrink: 0;
  font-size: 11px;
  font-weight: 600;
  color: var(--accent-color, #6366f1);
}

.screenshot-empty {
  flex-shrink: 0;
  font-size: 11px;
  color: var(--gv-text-faint);
}

.save-paths-section {
  margin-bottom: 16px;
}

.save-path-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 4px;
  border-bottom: 1px solid rgba(255, 255, 255, 0.05);
  border-radius: 4px;
  cursor: pointer;
  transition: background-color 0.2s;
}

.save-path-item:hover {
  background-color: rgba(255, 255, 255, 0.05);
}

.save-path-item .edit-icon,
.save-path-item .delete-icon {
  opacity: 0.3;
  transition: opacity 0.2s;
  flex-shrink: 0;
  color: var(--gv-text-dim);
  cursor: pointer;
}

.save-path-item:hover .edit-icon,
.save-path-item:hover .delete-icon {
  opacity: 1;
}

.save-path-item .delete-icon:hover {
  color: #e74c3c;
}

.save-path-text {
  flex: 1;
  font-size: 11px;
  color: var(--gv-text-muted);
  word-break: break-all;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.save-path-empty {
  font-size: 12px;
  color: var(--gv-text-faint);
  padding: 8px 0;
}
</style>
