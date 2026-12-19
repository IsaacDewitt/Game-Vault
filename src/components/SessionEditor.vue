<script setup lang="ts">
import { computed, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { NModal, NSelect, NInput, NButton, NSpace, NDatePicker, NPopconfirm, useMessage } from "naive-ui";
import type { Session, HistoryData } from "../lib/memories";
const props = defineProps<{ session?: Session; games: HistoryData["games"] }>();
const emit = defineEmits<{ close: []; saved: [] }>();
const old = props.session,
  game = ref(old?.game),
  note = ref(old?.note || ""),
  busy = ref(false),
  split = ref(false);
const start = ref(old ? Date.parse(old.at) : Date.now() - 3600000),
  end = ref(old ? Date.parse(old.end || old.at) : Date.now());
const pause = ref(Math.floor((start.value + end.value) / 2)),
  resume = ref(pause.value);
const message = useMessage();
const diff = computed(() =>
  old && !split.value && start.value===Date.parse(old.at) && end.value===Date.parse(old.end)
    ? Math.round(old.seconds/60)
    : Math.round((end.value - start.value - (split.value ? resume.value - pause.value : 0)) / 60000),
);
async function save(remove = false) {
  if (!game.value || busy.value) return;
  busy.value = true;
  try {
    const segment = (a: number, b: number) => ({
      start: new Date(a).toISOString(),
      end: new Date(b).toISOString(),
      note: note.value,
    });
    const segments = remove
      ? []
      : split.value
        ? [segment(start.value, pause.value), segment(resume.value, end.value)]
        : [segment(start.value, end.value)];
    await invoke("edit_session", {
      change: { game: game.value, id: old?.id, original: old?.seconds, segments },
    });
    message.success(remove ? "记录已删除" : "游玩记录已保存");
    emit("saved");
  } catch (e) {
    message.error(String(e));
  } finally {
    busy.value = false;
  }
}
</script>
<template>
  <n-modal
    show
    preset="card"
    style="width: min(500px, 94vw)"
    :title="old ? '修正游玩记录' : '补录游玩记录'"
    :mask-closable="!busy"
    @close="emit('close')"
    @update:show="(v) => !v && emit('close')"
  >
    <n-space vertical>
      <n-select
        filterable
        :disabled="!!old"
        v-model:value="game"
        placeholder="选择游戏"
        :options="games.map((g) => ({ value: g.id, label: g.name + (g.removed ? '（已移除）' : '') }))"
      />
      开始<n-date-picker v-model:value="start" type="datetime" :clearable="false" />
      <template v-if="split"
        >第一段结束<n-date-picker v-model:value="pause" type="datetime" :clearable="false" />
        第二段开始<n-date-picker v-model:value="resume" type="datetime" :clearable="false" />
        <small>中间的挂机时间将从统计中扣除。两个时间相同则只拆分。</small></template
      >
      结束<n-date-picker v-model:value="end" type="datetime" :clearable="false" />
      <n-input v-model:value="note" placeholder="这次玩到了哪里？" type="textarea" :rows="2" />
      <div>
        共约 {{ diff }} 分钟 <span v-if="old">· 原计时 {{ Math.round(old.seconds / 60) }} 分钟</span>
      </div>
      <small v-if="old && Math.abs(Date.parse(old.end) - Date.parse(old.at) - old.seconds * 1000) > 2000"
        >原记录含合并间隔，修改起止时间后将重新计时，仅改备注会保留原时长。</small
      >
      <n-space justify="space-between"
        ><n-popconfirm v-if="old" @positive-click="save(true)"
          ><template #trigger><n-button type="error" text>删除记录</n-button></template
          >确定删除并扣除这次时长？</n-popconfirm
        >
        <n-button @click="split = !split">{{ split ? "取消拆分" : "拆分 / 扣除挂机" }}</n-button>
        <n-button type="primary" :loading="busy" :disabled="!game" @click="save()">保存</n-button></n-space
      >
    </n-space>
  </n-modal>
</template>
