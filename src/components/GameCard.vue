<script setup lang="ts">
import { computed, ref, toRef } from "vue";
import { NIcon, NEllipsis } from "naive-ui";
import { HeartOutline, Heart, PlayOutline, FolderOutline, ImagesOutline } from "@vicons/ionicons5";
import type { Game } from "../lib/tauri";
import type { LaunchState } from "../lib/launchState";
import { formatPlayTime } from "../lib/format";
import { useCoverImage } from "../lib/useCoverImage";
import { displayName } from "../stores/games";
import ContextMenu from "./ContextMenu.vue";
import type { ContextMenuItem } from "./ContextMenu.vue";

const props = defineProps<{
  game: Game;
  isActive?: boolean;
  /** 启动三态（后端真相源）：playing / launching / updating；旧调用方可只传 isActive */
  launchState?: LaunchState | null;
  /** 存档路径检查结果：true=存在, false=不存在, undefined=未检查 */
  savePathExists?: boolean;
}>();

const emit = defineEmits<{
  click: [];
  launch: [];
  favorite: [];
  delete: [];
  rename: [];
  refreshInfo: [];
  editInfo: [];
  setLaunchArgs: [];
  removeCover: [];
  toggleCompleted: [];
  openScreenshots: [];
}>();

const showContextMenu = ref(false);
const contextMenuX = ref(0);
const contextMenuY = ref(0);

const { coverImage, showPlaceholder, handleImageError } = useCoverImage(toRef(props, "game"));

/** 卡片展示名：英文名优先，但 `name_en` 为中文脏数据时退回中文名（见 stores/games.ts） */
const cardName = computed(() => displayName(props.game));

/** 三态角标：只有后端确认进程现身才是「游玩中」 */
const state = computed<LaunchState | null>(
  () => props.launchState ?? (props.isActive ? "playing" : null),
);
const stateLabel = computed(() =>
  state.value === "playing" ? "游玩中" : state.value === "updating" ? "更新中" : "启动中",
);

const contextMenuItems = computed<ContextMenuItem[]>(() => {
  const items: ContextMenuItem[] = [
    {
      label: "启动游戏",
      icon: "▶",
      action: () => emit("launch"),
    },
    { label: "", action: () => {}, divider: true },
    {
      label: props.game.status === "completed" ? "取消通关" : "标记为已通关",
      icon: props.game.status === "completed" ? "🎮" : "🏆",
      action: () => emit("toggleCompleted"),
    },
    { label: "", action: () => {}, divider: true },
  ];

  // 启动参数只对本地游戏有意义：Steam/Epic 由客户端自己拉起并套用它自身的启动选项，
  // 我们塞参数过去不会被转交，所以平台游戏不显示该项（避免填了以为生效）
  if ((props.game.platform ?? "local") === "local") {
    items.push({
      label: "设置启动参数",
      icon: "⚙️",
      action: () => emit("setLaunchArgs"),
    });
  }

  items.push(
    {
      label: "打开截图文件夹",
      icon: "🖼️",
      action: () => emit("openScreenshots"),
    },
    {
      label: "重命名游戏",
      icon: "✏️",
      action: () => emit("rename"),
    },
    {
      label: "使用 LLM 刷新",
      icon: "🤖",
      action: () => emit("refreshInfo"),
    },
    {
      label: "手动填写信息",
      icon: "✏️",
      action: () => emit("editInfo"),
    },
    {
      label: "删除封面",
      icon: "🖼️",
      action: () => emit("removeCover"),
    },
    { label: "", action: () => {}, divider: true },
    {
      label: "删除游戏",
      icon: "🗑️",
      action: () => emit("delete"),
      danger: true,
    }
  );

  return items;
});

function handleContextMenu(e: MouseEvent) {
  e.preventDefault();
  e.stopPropagation();
  contextMenuX.value = e.clientX;
  contextMenuY.value = e.clientY;
  showContextMenu.value = true;
}
</script>

<template>
  <div
    class="game-card"
    :class="{ active: state === 'playing' }"
    @click="emit('click')"
    @contextmenu="handleContextMenu"
  >
    <!-- 封面图 -->
    <div class="cover">
      <img
        v-if="!showPlaceholder && coverImage"
        :src="coverImage"
        :alt="game.name"
        loading="lazy"
        @error="handleImageError"
      />
      <div v-else class="cover-placeholder">
        <span>{{ game.name.charAt(0) }}</span>
      </div>

      <!-- 操作按钮 -->
      <div class="actions">
        <button class="action-btn launch-btn" @click.stop="emit('launch')" title="启动">
          <n-icon :component="PlayOutline" />
        </button>
        <button
          class="action-btn fav-btn"
          :class="{ favorited: game.is_favorite }"
          @click.stop="emit('favorite')"
          title="收藏"
        >
          <n-icon :component="game.is_favorite ? Heart : HeartOutline" />
        </button>
        <button
          class="action-btn screenshot-btn"
          @click.stop="emit('openScreenshots')"
          title="打开截图文件夹"
        >
          <n-icon :component="ImagesOutline" />
        </button>
      </div>

      <!-- 平台角标：本地游戏不显示，平台游戏标出出处 -->
      <div
        v-if="game.platform === 'steam' || game.platform === 'epic'"
        class="platform-badge"
        :class="game.platform"
      >
        {{ game.platform === "steam" ? "Steam" : "Epic" }}
      </div>

      <!-- 正在游玩 / 启动中 / 客户端更新中（后两者都不计时） -->
      <div v-if="state" class="playing-badge" :class="{ 'is-waiting': state !== 'playing' }">
        <span class="pulse" :class="{ 'is-waiting': state !== 'playing' }"></span>
        {{ stateLabel }}
      </div>

      <!-- 已通关 -->
      <div v-if="game.status === 'completed'" class="completed-badge">
        🏆 已通关
      </div>

      <!-- 存档路径状态图标 -->
      <div
        v-if="savePathExists !== undefined"
        class="save-status-icon"
        :class="{ exists: savePathExists }"
        :title="savePathExists ? '存档路径存在' : '存档路径不存在或未设置'"
      >
        <n-icon :component="FolderOutline" />
      </div>
    </div>

    <!-- 游戏信息 -->
    <div class="info">
      <div class="name">
        <n-ellipsis :tooltip="false">{{ cardName }}</n-ellipsis>
      </div>
      <div class="meta">
        <span v-if="game.play_time_seconds > 0" class="play-time">
          {{ formatPlayTime(game.play_time_seconds) }}
        </span>
        <span v-if="game.release_date" class="release-date">
          {{ game.release_date }}
        </span>
      </div>
    </div>
  </div>

  <!-- 右键菜单 -->
  <ContextMenu
    v-if="showContextMenu"
    :items="contextMenuItems"
    :x="contextMenuX"
    :y="contextMenuY"
    @close="showContextMenu = false"
  />
</template>

<style scoped>
.game-card {
  cursor: pointer;
  border-radius: 8px;
  overflow: hidden;
  background: rgba(255, 255, 255, 0.05);
  transition: all 0.2s ease;
  position: relative;
  /* 宽度上限（2026-09-27 加，纯兜底）：卡片宽 = 栅格列宽 = 可用宽/列数，
     窗口拉得很窄时列数会掉到 2~3 列，单卡被撑到 260px+ —— 那会超出缩略图预算
     （THUMB_MAX_EDGE = 512）而放大发虚。常规窗口下列宽 180~196px，这条**不生效**，
     布局与原样逐像素一致。上限 220px 与后端缩略图预算配套。
     注意：上限**不能**写在 HomeView 的 grid minmax() 里 —— max 值会参与 auto-fill
     的列数计算，一改列数就掉档（6 列 → 5 列）。 */
  max-width: 220px;
}

.game-card:hover {
  transform: translateY(-4px);
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.3);
}

.game-card.active {
  border: 2px solid var(--accent-color, #6366f1);
}

.cover {
  position: relative;
  width: 100%;
  aspect-ratio: 3/4;
  overflow: hidden;
  background: #2a2a3e;
}

.cover img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.cover-placeholder {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 48px;
  font-weight: 700;
  color: rgba(255, 255, 255, 0.2);
  background: linear-gradient(135deg, #2a2a3e 0%, #1a1a2e 100%);
}

.actions {
  position: absolute;
  bottom: 8px;
  right: 8px;
  display: flex;
  gap: 4px;
  opacity: 0;
  transition: opacity 0.2s;
}

.game-card:hover .actions {
  opacity: 1;
}

.action-btn {
  width: 32px;
  height: 32px;
  border-radius: 50%;
  border: none;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: all 0.2s;
}

.launch-btn {
  background: var(--accent-color, #6366f1);
  color: white;
}

.launch-btn:hover {
  filter: brightness(0.85);
}

.fav-btn {
  background: rgba(0, 0, 0, 0.6);
  color: white;
}

.screenshot-btn {
  background: rgba(0, 0, 0, 0.6);
  color: white;
}

.screenshot-btn:hover {
  color: var(--accent-color, #6366f1);
}

.fav-btn.favorited {
  color: #ef4444;
}

/* 平台角标：左下角（避开左上的「已通关」与右上的「游玩中」） */
.platform-badge {
  position: absolute;
  bottom: 8px;
  left: 8px;
  padding: 2px 7px;
  border-radius: 3px;
  font-size: 10px;
  font-weight: 600;
  letter-spacing: 0.3px;
  color: #fff;
  background: rgba(0, 0, 0, 0.66);
  pointer-events: none;
  z-index: 2;
}

.platform-badge.steam {
  background: linear-gradient(135deg, #1b2838 0%, #2a475e 100%);
  border: 1px solid rgba(102, 192, 244, 0.55);
}

.platform-badge.epic {
  background: linear-gradient(135deg, #202020 0%, #454545 100%);
  border: 1px solid rgba(255, 255, 255, 0.4);
}

.playing-badge {
  position: absolute;
  top: 8px;
  right: 8px;
  padding: 4px 10px;
  border-radius: 4px;
  font-size: 11px;
  color: white;
  background: color-mix(in srgb, var(--accent-color, #6366f1) 90%, transparent);
  display: flex;
  align-items: center;
  gap: 6px;
}

/* 启动中 / 更新中：灰底 + 不闪，明确区别于「已经在计时」 */
.playing-badge.is-waiting {
  background: rgba(96, 102, 116, 0.92);
}
.pulse.is-waiting {
  animation: none;
  opacity: 0.65;
}

.completed-badge {
  position: absolute;
  top: 8px;
  left: 8px;
  padding: 4px 10px;
  border-radius: 4px;
  font-size: 11px;
  color: white;
  background: rgba(34, 197, 94, 0.9);
}

.save-status-icon {
  position: absolute;
  bottom: 6px;
  left: 6px;
  width: 22px;
  height: 22px;
  border-radius: 4px;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 14px;
  color: rgba(180, 180, 180, 0.7);
  background: rgba(0, 0, 0, 0.5);
  backdrop-filter: blur(4px);
  pointer-events: none;
}

.save-status-icon.exists {
  color: #60a5fa;
}

.pulse {
  width: 8px;
  height: 8px;
  border-radius: 50%;
  background: #4ade80;
  animation: pulse 1.5s infinite;
}

@keyframes pulse {
  0% { opacity: 1; }
  50% { opacity: 0.4; }
  100% { opacity: 1; }
}

.info {
  padding: 10px 12px;
}

.name {
  font-size: 13px;
  font-weight: 500;
  color: var(--gv-text);
  margin-bottom: 4px;
}

.meta {
  font-size: 11px;
  color: var(--gv-text-dim);
  display: flex;
  justify-content: space-between;
  align-items: center;
}
</style>
