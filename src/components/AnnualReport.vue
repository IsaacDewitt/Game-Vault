<script setup lang="ts">
import { computed } from "vue";
import { NButton, useMessage } from "naive-ui";
import { save } from "@tauri-apps/plugin-dialog";
import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { annual, duration, type HistoryData, type Shot } from "../lib/memories";
const props = defineProps<{ data: HistoryData; year: number; shots: Shot[] }>();
defineEmits<{ view: [s: Shot] }>();
const r = computed(() => annual(props.data, props.year, props.shots));
const peak = computed(() => Math.max(...r.value.months));
const facts = computed(() => {
  const a = r.value;
  return [
    ["游玩天数", a.days + " 天"],
    ["最长连续", a.streak + " 天"],
    ["游玩作品", a.top.length + " 款"],
    ["最长一场", duration(a.longest)],
    ["最爱类型", a.genre || "—"],
    ["最活跃", peak.value ? a.months.indexOf(peak.value) + 1 + " 月" : "—"],
    ["通关记录", a.completed + " 款"],
    ["解锁成就", a.achievements + " 个"],
    ["保存截图", a.photos.length + " 张"],
    ["手账更新", a.reviews.length + " 篇"],
    ["独立会话", a.count + " 次"],
    ["最晚结束", a.latest || "—"],
  ];
});
const message = useMessage();
async function download() {
  try {
    const path = await save({
      defaultPath: "GameVault-" + props.year + ".png",
      filters: [{ name: "PNG", extensions: ["png"] }],
    });
    if (!path) return;
    const canvas = document.createElement("canvas");
    canvas.width = 1080;
    canvas.height = 1550;
    const c = canvas.getContext("2d")!;
    const bg = c.createLinearGradient(0, 0, 1080, 1550);
    bg.addColorStop(0, "#302d64");
    bg.addColorStop(1, "#0a1021");
    c.fillStyle = bg;
    c.fillRect(0, 0, 1080, 1550);
    function text(s: string, x: number, y: number, size: number, color = "#fff", max = 920) {
      c.fillStyle = color;
      c.font = "600 " + size + 'px "Microsoft YaHei", sans-serif';
      c.fillText(s, x, y, max);
    }
    text("GAME VAULT    /    " + props.year + " 年度游戏报告", 72, 105, 32, "#c2baff");
    text(duration(r.value.seconds), 72, 233, 78);
    facts.value.forEach(([a, b], i) => {
      const x = 72 + (i % 3) * 321,
        y = 350 + Math.floor(i / 3) * 118;
      text(a, x, y, 24, "#b8bad8");
      text(b, x, y + 50, 35, "white", 300);
    });
    r.value.months.forEach((n, i) => {
      c.fillStyle = "#998bfd";
      c.fillRect(75 + i * 79, 1000, 45, -Math.max(3, (n / (peak.value || 1)) * 172));
      text(i + 1 + "月", 75 + i * 79, 1045, 20);
    });
    text("我的年度游戏", 72, 1145, 36);
    r.value.top.slice(0, 5).forEach((g, i) => {
      text("0" + (i + 1) + "    " + g.name, 72, 1218 + i * 60, 30, "white", 610);
      text(duration(g.seconds), 735, 1218 + i * 60, 28, "#c2baff", 295);
    });
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve));
    if (!blob) throw Error("生成图片失败");
    await invoke("save_report", { path, png: Array.from(new Uint8Array(await blob.arrayBuffer())) });
    message.success("年度报告已保存");
  } catch (e) {
    message.error(String(e));
  }
}
</script>
<template>
  <article>
    <section class="year">
      <n-button style="float: right" color="#fff" ghost @click="download">保存长图</n-button>
      <span>GAME VAULT　 /　 {{ year }} 年度游戏报告</span>
      <h1>{{ duration(r.seconds) }}</h1>
      <div class="facts">
        <div v-for="[label, val] in facts" :key="label">
          <small>{{ label }}</small
          ><b>{{ val }}</b>
        </div>
      </div>
      <div class="months">
        <div v-for="(m, i) in r.months" :key="i" :title="duration(m)">
          <i :style="{ height: Math.max(2, (m / (peak || 1)) * 95) + 'px' }" />{{ i + 1 }}月
        </div>
      </div>
    </section>
    <h3>年度游戏</h3>
    <div v-if="!r.top.length">这一年还没有带日期的游玩记录。</div>
    <div v-for="(g, i) in r.top.slice(0, 10)" :key="i" class="ranking">
      <b>{{ i + 1 }}</b
      ><span>{{ g.name }}</span
      ><progress :value="g.seconds" :max="r.top[0].seconds" />{{ duration(g.seconds) }}
    </div>
    <h3 v-if="r.photos.length">截图回顾</h3>
    <img
      v-for="s in r.photos.slice(0, 6)"
      :key="s.key"
      :src="convertFileSrc(s.path)"
      @click="$emit('view', s)"
      loading="lazy"
      :alt="s.key"
    />
    <h3 v-if="r.reviews.length">今年更新的手账</h3>
    <p v-for="(e, i) in r.reviews.slice(0, 5)" :key="i">
      <b>{{ e.title }}</b
      >　{{ e.detail?.slice(0, 180) }}
    </p>
    <p>
      <small
        >按本地日期和会话开始时间汇总。通关从本版本开始记录，手账按最近更新时间计算。旧版缺少日期的累计时长不计入年度。</small
      >
    </p>
  </article>
</template>
<style scoped>
.year {
  color: #fff;
  background:
    radial-gradient(ellipse at top right, #564382, transparent 65%), linear-gradient(145deg, #282954, #101628);
  border-radius: 20px;
  padding: 32px;
}
.year span {
  letter-spacing: 2px;
  color: #d4ceff;
  font-size: 13px;
}
h1 {
  font-size: clamp(30px, 5vw, 60px);
  margin: 20px 0 30px;
}
.facts {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
  gap: 22px;
}
.facts b {
  display: block;
  font-size: 18px;
}
small {
  opacity: 0.75;
}
.months {
  display: flex;
  align-items: flex-end;
  gap: 2%;
  margin-top: 32px;
  font-size: 12px;
  text-align: center;
}
.months div {
  flex: 1;
}
.months i {
  display: block;
  border-radius: 5px 5px 0 0;
  background: linear-gradient(#b7abff, #8174ea);
  margin-bottom: 7px;
}
.ranking {
  display: grid;
  grid-template-columns: 25px 2fr 1fr 130px;
  align-items: center;
  padding: 10px 0;
  gap: 12px;
  border-bottom: 1px solid #8883;
}
progress {
  accent-color: var(--accent-color);
  width: 100%;
}
img {
  width: 32%;
  aspect-ratio: 16/9;
  object-fit: cover;
  margin-right: 1%;
  cursor: pointer;
  border-radius: 10px;
}
p {
  overflow-wrap: anywhere;
}
</style>
