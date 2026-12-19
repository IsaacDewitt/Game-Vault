<script setup lang="ts">
import { ref, computed, onActivated, onDeactivated, watch } from "vue";
import {
  NButton,
  NButtonGroup,
  NSelect,
  NInput,
  NModal,
  NSpace,
  NCheckbox,
  NEmpty,
  NSpin,
  NPopconfirm,
  useMessage,
} from "naive-ui";
import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getAchievements, setGameCover } from "../lib/tauri";
import {
  dateKey,
  duration,
  type Session,
  type EventItem,
  type Shot,
  type HistoryData,
} from "../lib/memories";
import { useGamesStore } from "../stores/games";
import { useReviewsStore } from "../stores/reviews";
import SessionEditor from "../components/SessionEditor.vue";
import AnnualReport from "../components/AnnualReport.vue";

const tabs = ["时间轴", "截图画廊", "游玩记录", "年度报告"];
const tab = ref(tabs[0]),
  query = ref(""),
  year = ref<number | null>(null),
  fav = ref(false),
  folder = ref<string | null>(null),
  day = ref(""),
  limit = ref(48);
const data = ref<HistoryData>({ events: [], games: [], sessions: [], days: [] }),
  photos = ref<Shot[]>([]),
  loading = ref(false),
  names = ref<Record<string, string>>({});
const message = useMessage(),
  games = useGamesStore(),
  reviews = useReviewsStore();
const edit = ref<Session>(),
  editing = ref(false),
  focus = ref<Shot>(),
  note = ref(""),
  coverGame = ref<string | null>(null);
const now = new Date().getFullYear();
const map = computed(() => new Map(data.value.games.map((g) => [g.id, g.name])));
function name(id?: string) {
  return id ? map.value.get(id) || "已移除的游戏" : "";
}
const years = computed(() =>
  [
    ...new Set([
      now,
      ...data.value.days.map((d) => Number(d.day.slice(0, 4))),
      ...[...photos.value, ...data.value.events, ...data.value.sessions].map((e) =>
        new Date(e.at).getFullYear(),
      ),
    ]),
  ]
    .filter(Number.isFinite)
    .sort((a, b) => b - a)
    .map((value) => ({ label: value + " 年", value })),
);
const folders = computed(() =>
  [...new Set(photos.value.map((s) => s.folder))].map((value) => ({ label: value || "根目录", value })),
);
function match(at: string, str: string) {
  return (
    (!year.value || new Date(at).getFullYear() === year.value) &&
    (!day.value || dateKey(at) === day.value) &&
    str.toLowerCase().includes(query.value.trim().toLowerCase())
  );
}
const gallery = computed(() =>
  photos.value.filter(
    (s) =>
      (!fav.value || s.favorite) &&
      (folder.value === null || folder.value === s.folder) &&
      match(s.at, s.key + " " + s.note),
  ),
);
const events = computed(() => {
  const items: EventItem[] = data.value.sessions.map((s) => ({
    at: s.at,
    type: "游玩",
    title: name(s.game),
    detail: s.note,
    session: s,
  }));
  if (tab.value !== "游玩记录") {
    for (const e of data.value.events)
      items.push(
        e.type === "成就" ? { ...e, title: (names.value[e.title] || e.title) + " " + name(e.game) } : e,
      );
    for (const s of photos.value)
      items.push({ at: s.at, title: s.folder || "截图库", type: "截图", shot: s, detail: s.note });
  }
  return items
    .filter((e) => match(e.at, [e.title, e.type, e.detail, e.shot?.key].join(" ")))
    .sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
});
const linked = computed(() =>
  focus.value
    ? data.value.sessions.filter(
        (s) =>
          Date.parse(s.at) <= Date.parse(focus.value!.at) && Date.parse(s.end) >= Date.parse(focus.value!.at),
      )
    : [],
);
let seq = 0;
async function load() {
  const ticket = ++seq;
  loading.value = true;
  try {
    const [h, p, a] = await Promise.all([
      invoke<HistoryData>("memories"),
      invoke<Shot[]>("gallery").catch((e) => {
        message.warning("截图读取失败 " + e);
        return [];
      }),
      getAchievements().catch(() => null),
    ]);
    if (ticket !== seq) return;
    data.value = h;
    photos.value = p.sort((x, y) => Date.parse(y.at) - Date.parse(x.at));
    if (a)
      names.value = Object.fromEntries(
        [...a.global, ...a.per_game.flatMap((g) => g.achievements)].map((v) => [v.def.id, v.def.name]),
      );
  } catch (e) {
    message.error(String(e));
  } finally {
    if (ticket === seq) loading.value = false;
  }
}
function openEditor(s?: Session) {
  edit.value = s;
  editing.value = true;
}
async function saved() {
  editing.value = false;
  await load();
  await Promise.all([games.loadGames(), reviews.loadPlayTimes()]);
}
function view(s: Shot) {
  focus.value = s;
  note.value = s.note;
  coverGame.value = null;
}
function step(n: number) {
  const list =
    tab.value === "截图画廊"
      ? gallery.value
      : photos.value.filter((s) => !year.value || new Date(s.at).getFullYear() === year.value);
  if (!list.length) return;
  view(list[(list.findIndex((s) => s.key === focus.value?.key) + n + list.length) % list.length]);
}
function keyboard(e: KeyboardEvent) {
  if (!focus.value || ["INPUT", "TEXTAREA"].includes((e.target as HTMLElement)?.tagName)) return;
  if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
    e.preventDefault();
    step(e.key === "ArrowRight" ? 1 : -1);
  }
}
async function annotate(favorite: boolean) {
  const s = focus.value;
  if (!s) return;
  const value = note.value;
  try {
    await invoke("annotate", { key: s.key, note: value, favorite });
    s.note = value;
    s.favorite = favorite;
    message.success("截图标记已保存");
  } catch (e) {
    message.error(String(e));
  }
}
async function setBackground() {
  if (!coverGame.value || !focus.value) return;
  try {
    await invoke("set_backdrop", { game: coverGame.value, key: focus.value.key });
    message.success("已设置详情背景");
  } catch (e) {
    message.error(String(e));
  }
}
async function cover() {
  if (!coverGame.value || !focus.value) return;
  try {
    await setGameCover(coverGame.value, focus.value.path);
    await games.loadGames();
    message.success("游戏封面已更新");
  } catch (e) {
    message.error(String(e));
  }
}
watch(tab, () => {
  query.value = "";
  day.value = "";
  folder.value = null;
  fav.value = false;
  if (tab.value === "年度报告") year.value ??= now;
});
watch([tab, year, day, query, fav, folder], () => (limit.value = 48));
let off: UnlistenFn | undefined,
  active = false;
onActivated(async () => {
  active = true;
  void load();
  window.addEventListener("keydown", keyboard);
  const unsub = await listen("game-stopped", () => void load());
  if (active) off = unsub;
  else unsub();
});
onDeactivated(() => {
  active = false;
  off?.();
  window.removeEventListener("keydown", keyboard);
  focus.value = undefined;
});
</script>
<template>
  <main class="memories">
    <header>
      <h2>游戏回忆</h2>
      <n-space
        ><n-button :loading="loading" @click="load">刷新</n-button
        ><n-button type="primary" @click="openEditor()">补录游玩</n-button></n-space
      >
    </header>
    <n-space align="center" style="margin-bottom: 18px">
      <n-button-group
        ><n-button v-for="t in tabs" :key="t" :type="tab === t ? 'primary' : 'default'" @click="tab = t">{{
          t
        }}</n-button></n-button-group
      >
      <n-select
        v-model:value="year"
        :options="years"
        style="width: 130px"
        :clearable="tab !== '年度报告'"
        placeholder="所有年份"
      />
      <template v-if="tab !== '年度报告'">
        <n-input v-model:value="query" clearable placeholder="搜索游戏、事件或备注" style="width: 208px" />
        <input type="date" v-model="day" aria-label="指定日期" @change="year = null" />
      </template>
      <template v-if="tab === '截图画廊'"
        ><n-select
          v-model:value="folder"
          filterable
          clearable
          placeholder="所有游戏目录"
          :options="folders"
          style="width: 190px"
        />
        <n-checkbox v-model:checked="fav">仅收藏</n-checkbox>{{ gallery.length }} 张</template
      >
    </n-space>
    <n-spin :show="loading">
      <AnnualReport v-if="tab === '年度报告'" :year="year || now" :data="data" :shots="photos" @view="view" />
      <template v-else-if="tab === '截图画廊'">
        <n-empty v-if="!gallery.length" description="没有匹配的截图，请检查筛选条件和设置中的截图目录" />
        <section class="gallery">
          <button v-for="s in gallery.slice(0, limit)" :key="s.key" @click="view(s)">
            <img :src="convertFileSrc(s.path)" :alt="s.key" loading="lazy" />
            <strong>{{ s.favorite ? "★ " : "" }}{{ s.folder || "截图库" }}</strong
            ><small>{{ new Date(s.at).toLocaleString() }}</small>
            <div>{{ s.note }}</div>
          </button>
        </section>
      </template>
      <template v-else>
        <n-empty v-if="!events.length" description="还没有匹配的记录" />
        <template v-for="(e, i) in events.slice(0, limit)" :key="i">
          <h3 v-if="!i || dateKey(events[i - 1].at) !== dateKey(e.at)">{{ dateKey(e.at) }}</h3>
          <div class="event">
            <time>{{ new Date(e.at).toTimeString().slice(0, 5) }}</time
            ><span>{{ e.type }}</span>
            <div class="body">
              <b>{{ e.title }}</b>
              <small v-if="e.session"
                >　{{ duration(e.session.seconds) }} · {{ e.session.source }} · 结束于
                {{ new Date(e.session.end).toLocaleString() }}
                {{ e.session.seconds >= 43200 ? " · 长时间运行，请核对" : "" }}</small
              >
              <small v-if="e.rating != null">　评分 {{ e.rating }}</small>
              <p v-if="e.detail">{{ e.detail }}</p>
            </div>
            <button v-if="e.shot" class="thumb" @click="view(e.shot)">
              <img loading="lazy" :src="convertFileSrc(e.shot.path)" :alt="e.shot.key" />
            </button>
            <n-button v-if="e.session" size="small" @click="openEditor(e.session)">编辑</n-button>
          </div></template
        >
      </template>
      <n-button
        v-if="tab !== '年度报告' && limit < (tab === '截图画廊' ? gallery.length : events.length)"
        block
        style="margin-top: 18px"
        @click="limit += 48"
        >加载更多</n-button
      >
    </n-spin>
    <SessionEditor
      v-if="editing"
      :session="edit"
      :games="data.games"
      @saved="saved"
      @close="editing = false"
    />
    <n-modal :show="!!focus" @update:show="(v) => !v && (focus = undefined)">
      <div v-if="focus" class="viewer">
        <header>
          <b>{{ focus.key }}</b
          ><n-button @click="focus = undefined">关闭 Esc</n-button>
        </header>
        <div class="picture">
          <button aria-label="上一张" @click="step(-1)">‹</button
          ><img :src="convertFileSrc(focus.path)" :alt="focus.key" /><button
            aria-label="下一张"
            @click="step(1)"
          >
            ›
          </button>
        </div>
        <n-space align="center"
          >{{ new Date(focus.at).toLocaleString() }}
          <span v-for="s in linked" :key="s.id">同时游玩 · {{ name(s.game) }}</span>
          <n-button @click="annotate(!focus.favorite)">{{ focus.favorite ? "★ 已收藏" : "☆ 收藏" }}</n-button>
          <n-input
            v-model:value="note"
            placeholder="记录这一刻"
            style="width: 210px"
            @keyup.enter="annotate(focus.favorite)"
          />
          <n-button @click="annotate(focus.favorite)">保存备注</n-button>
          <n-select
            filterable
            v-model:value="coverGame"
            placeholder="选择游戏"
            :options="data.games.filter((g) => !g.removed).map((g) => ({ label: g.name, value: g.id }))"
            style="width: 170px"
          />
          <n-popconfirm @positive-click="cover"
            ><template #trigger><n-button :disabled="!coverGame">设为封面</n-button></template
            >确认替换该游戏的封面？</n-popconfirm
          ><n-button :disabled="!coverGame" @click="setBackground">设为详情背景</n-button>
        </n-space>
      </div>
    </n-modal>
  </main>
</template>
<style scoped>
.memories {
  max-width: 1380px;
  margin: auto;
  color: var(--gv-text);
}
header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 18px;
  gap: 12px;
}
h2 {
  margin: 0;
}
h3 {
  margin: 24px 0 6px;
}
small,
time {
  color: var(--gv-text-muted);
}
input {
  background: #8881;
  border: 1px solid #8885;
  color: inherit;
  padding: 7px 10px;
  border-radius: 5px;
}
.event {
  display: flex;
  align-items: center;
  gap: 18px;
  border-left: 2px solid #8884;
  padding: 14px 18px;
  margin-left: 5px;
}
.event:hover {
  background: #8881;
}
.event span {
  background: color-mix(in srgb, var(--accent-color) 13%, transparent);
  padding: 3px 10px;
  border-radius: 20px;
  white-space: nowrap;
  font-size: 12px;
}
.body {
  flex: 1;
  min-width: 0;
  overflow-wrap: anywhere;
}
.body p {
  margin: 4px 0 0;
  white-space: pre-wrap;
}
button {
  cursor: pointer;
  background: none;
  border: 0;
  color: inherit;
}
.thumb img {
  width: 145px;
  border-radius: 8px;
}
.gallery {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(235px, 1fr));
  gap: 18px;
}
.gallery button {
  padding: 0 0 10px;
  border-radius: 12px;
  background: #8881;
  overflow: hidden;
  text-align: left;
  transition: transform 0.15s;
}
.gallery button:hover {
  transform: translateY(-3px);
}
.gallery img {
  width: 100%;
  aspect-ratio: 16/9;
  object-fit: cover;
}
.gallery strong,
.gallery small,
.gallery div {
  display: block;
  padding: 3px 12px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.viewer {
  display: flex;
  flex-direction: column;
  background: var(--gv-app-bg, #171821);
  color: var(--gv-text);
  height: 100vh;
  width: 100vw;
  padding: 18px 24px;
  box-sizing: border-box;
  overflow: auto;
}
.picture {
  flex: 1;
  min-height: 150px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 12px;
}
.picture img {
  object-fit: contain;
  width: calc(100% - 100px);
  height: 100%;
}
.picture button {
  font-size: 44px;
  width: 50px;
}
</style>
