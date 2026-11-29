<script setup lang="ts">
/**
 * 一段内联片段（文本 / 加粗 / 行内代码）的渲染器。
 *
 * 单独成件只是为了被段落、标题、引用、列表项四处复用；
 * 兄弟组件 `RichTextBlocks` 负责块级排版，本组件只管片段本身。
 * 全程不碰 `v-html`，注入面为零。
 */
import type { RichInline } from "../lib/richText";

defineProps<{ inlines: RichInline[] }>();
</script>

<template>
  <template v-for="(seg, i) in inlines" :key="i">
    <code v-if="seg.code" class="rt-code">{{ seg.text }}</code>
    <strong v-else-if="seg.bold" class="rt-strong">{{ seg.text }}</strong>
    <span v-else>{{ seg.text }}</span>
  </template>
</template>

<style scoped>
.rt-strong {
  font-weight: 600;
}

.rt-code {
  font-family: "Cascadia Code", "JetBrains Mono", Consolas, monospace;
  font-size: 0.92em;
  padding: 1px 5px;
  border-radius: 4px;
  /* 明暗两套都走 App.vue 的全局令牌（暗 8% 白 / 亮 6% 黑）。
     别写 `:global(.light-theme) .rt-code`：Vue scoped 会把 :global() 后面的
     后代选择器整个丢掉，编译产物只剩 `.light-theme{...}`，亮色覆盖等于没写。 */
  background: var(--gv-code-bg);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
</style>
