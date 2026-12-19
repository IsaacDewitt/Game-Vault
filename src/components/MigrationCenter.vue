<script setup lang="ts">
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { NCard, NButton, NInput, NSelect, NSpace, NCheckbox, useMessage } from "naive-ui";
type Preview = {
  at: string;
  mode: string;
  games: number;
  reviews: number;
  sessions: number;
  photos: number;
  saves: boolean;
  bytes: number;
  token: string;
  rollback?: string;
  savePath?: string;
};
const emit = defineEmits<{ restoreSaves: [path: string]; restored: [] }>();
const modes = [
  { label: "轻量 · 游戏库、手账、统计、成就与设置", value: "light" },
  { label: "标准 · 轻量内容和封面", value: "standard" },
  { label: "完整 · 标准内容和截图库", value: "full" },
];
const busy = ref(false),
  mode = ref("standard"),
  saves = ref(true),
  path = ref(""),
  preview = ref<Preview>(),
  from = ref(""),
  to = ref(""),
  confirm = ref(false);
const message = useMessage();
async function run(action: "export" | "preview" | "restore") {
  if (busy.value) return;
  busy.value = true;
  try {
    const filters = [{ name: "Game Vault", extensions: ["gamevault"] }];
    if (action === "export") {
      const p = await save({
        filters,
        defaultPath: "GameVault-" + new Date().toISOString().slice(0, 10) + ".gamevault",
      });
      if (!p) return;
      await invoke("export_vault", { path: p, mode: mode.value, saves: saves.value });
      message.success("迁移包已保存");
    } else if (action === "preview") {
      const p = await open({ filters, multiple: false });
      if (!p) return;
      preview.value = undefined;
      confirm.value = false;
      path.value = p;
      preview.value = await invoke("preview_vault", { path: p });
    } else {
      if (!confirm.value || !preview.value) return;
      preview.value = await invoke("restore_vault", {
        path: path.value,
        token: preview.value.token,
        from: from.value.trim(),
        to: to.value.trim(),
      });
      emit("restored");
    }
  } catch (e) {
    message.error(String(e), { duration: 8000 });
  } finally {
    busy.value = false;
  }
}
</script>
<template>
  <n-card title="迁移中心" style="margin-top: 16px">
    <n-space vertical v-if="!preview?.rollback">
      <n-select v-model:value="mode" :options="modes" />
      <n-checkbox v-if="mode !== 'light'" v-model:checked="saves"
        >包含已配置的游戏存档（恢复时单独确认）</n-checkbox
      >
      <small
        >不含 API 密钥和游戏安装文件。完整模式收录截图根目录及下一级目录内的图片。请妥善保管迁移包。</small
      >
      <n-space
        ><n-button type="primary" :loading="busy" @click="run('export')">导出迁移包</n-button
        ><n-button :disabled="busy" @click="run('preview')">选择迁移包并预览</n-button></n-space
      >
      <template v-if="preview">
        <strong
          >{{ new Date(preview.at).toLocaleString() }} ·
          {{ modes.find((m) => m.value === preview?.mode)?.label }} ·
          {{ (preview.bytes / 1048576).toFixed(1) }} MB</strong
        >
        <div>
          {{ preview.games }} 款游戏 · {{ preview.reviews }} 篇手账 · {{ preview.sessions }} 次游玩 ·
          {{ preview.photos }} 张截图 · {{ preview.saves ? "含存档" : "无存档" }}
        </div>
        <n-space
          ><n-input v-model:value="from" placeholder="原安装目录前缀（可选）" /><n-input
            v-model:value="to"
            placeholder="新安装目录前缀"
        /></n-space>
        <n-checkbox v-model:checked="confirm"
          >我信任此文件，并同意替换当前游戏库、手账、统计、封面索引与设置。已保存手账草稿并停止游戏。</n-checkbox
        >
        <n-button type="error" :disabled="!confirm || busy" @click="run('restore')"
          >校验全部文件并恢复</n-button
        >
      </template>
    </n-space>
    <n-space vertical v-else>
      <strong>迁移完成。请完全退出并重启应用，让热键和所有页面读取新设置。</strong>
      <div style="overflow-wrap: anywhere">
        原数据库保存在 {{ preview.rollback }}，包含私密配置，请勿分享。
      </div>
      <template v-if="preview.savePath"
        ><div>存档尚未写入。可在下方导入存档时选择 {{ preview.savePath }}</div>
        <n-button @click="emit('restoreSaves', preview.savePath!)">预览并恢复游戏存档</n-button></template
      >
    </n-space></n-card
  >
</template>
