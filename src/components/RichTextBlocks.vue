<script setup lang="ts">
/**
 * 手账评价正文的块级渲染器：把 `lib/richText.ts` 解析出的结构化块画成 DOM。
 *
 * 认六样：段落、1~3 级标题、两级列表、引用、分隔线，外加内联加粗与行内代码。
 * 不认识的一律在解析阶段就退化成纯文本，这里不会出现兜底分支之外的意外。
 */
import type { RichBlock } from "../lib/richText";
import RichInlineRun from "./RichInlineRun.vue";

import {ref,watch} from "vue";
import {convertFileSrc,invoke} from "@tauri-apps/api/core";
const props=defineProps<{ blocks: RichBlock[] }>();
const images=ref<Record<string,string>>({});
watch(()=>props.blocks,async(blocks,_,cleanup)=>{
  let active=true;cleanup(()=>active=false);
  const keys=blocks.flatMap(b=>b.type==="shot"?[b.key]:[]);
  if(!keys.length)return;
  const paths=await invoke<Record<string,string>>("shot_paths",{keys}).catch(()=>({}));
  if(active)images.value=paths;
},{immediate:true});
</script>

<template>
  <template v-for="(block, bi) in blocks" :key="bi">
    <template v-if="block.type==='shot'">
      <img v-if="images[block.key]" :src="convertFileSrc(images[block.key])" loading="lazy" style="display:block;width:100%;border-radius:8px;margin:8px 0" :alt="block.key"/>
      <small v-else>截图暂不可用 · {{block.key}}</small>
    </template>
    <hr v-else-if="block.type === 'divider'" class="rt-divider" />

    <h4
      v-else-if="block.type === 'heading' && block.level === 1"
      class="rt-heading rt-heading--1"
    >
      <RichInlineRun :inlines="block.inlines" />
    </h4>
    <h5
      v-else-if="block.type === 'heading' && block.level === 2"
      class="rt-heading rt-heading--2"
    >
      <RichInlineRun :inlines="block.inlines" />
    </h5>
    <h6 v-else-if="block.type === 'heading'" class="rt-heading rt-heading--3">
      <RichInlineRun :inlines="block.inlines" />
    </h6>

    <blockquote v-else-if="block.type === 'quote'" class="rt-quote">
      <RichInlineRun :inlines="block.inlines" />
    </blockquote>

    <ul v-else-if="block.type === 'list'" class="rt-list">
      <li
        v-for="(item, ii) in block.items"
        :key="ii"
        :class="item.depth === 1 ? 'rt-list-item--nested' : null"
      >
        <RichInlineRun :inlines="item.inlines" />
      </li>
    </ul>

    <p v-else-if="block.type === 'paragraph'" class="rt-para">
      <RichInlineRun :inlines="block.inlines" />
    </p>
  </template>
</template>

<style scoped>
/* 字号/行高由外层 `.review-body` 继承（13px / 1.75），这里只定块间距。
   h4~h6 的浏览器默认字号与 margin 必须显式覆盖，否则标题在抽屉里大得离谱。 */
.rt-heading {
  margin: 16px 0 6px;
  font-weight: 600;
  line-height: 1.5;
  color: inherit;
}

.rt-heading--1 {
  font-size: 15px;
}

.rt-heading--2 {
  font-size: 14px;
}

.rt-heading--3 {
  font-size: 13.5px;
}

.rt-heading:first-child {
  margin-top: 0;
}

.rt-para {
  margin: 0 0 10px;
  /* 段内单换行原样保留，不必往 DOM 里插 <br> */
  white-space: pre-wrap;
}

.rt-para:last-child {
  margin-bottom: 0;
}

.rt-list {
  margin: 0 0 10px;
  padding-left: 18px;
}

.rt-list:last-child {
  margin-bottom: 0;
}

.rt-list li {
  white-space: pre-wrap;
  margin-bottom: 2px;
}

.rt-list li::marker {
  color: var(--accent-color, #6366f1);
}

/* 第二层：只缩进一级，用空心圆点区分；不再往下递归（解析期已封顶） */
.rt-list-item--nested {
  margin-left: 16px;
  list-style: circle;
}

/* blockquote 默认有 1em 40px 的 margin，必须清掉 */
.rt-quote {
  margin: 0 0 10px;
  padding-left: 10px;
  border-left: 2px solid var(--accent-color, #6366f1);
  opacity: 0.85;
  white-space: pre-wrap;
}

.rt-quote:last-child {
  margin-bottom: 0;
}

.rt-divider {
  border: none;
  margin: 14px 0;
  /* 暗色主题没有定义 --border，吃这条 fallback；亮色主题由 App.vue 注入同令牌。
     别写 `:global(.light-theme) .rt-divider`：Vue scoped 会把 :global() 后面的
     后代选择器整个丢掉，编译产物只剩 `.light-theme{...}`，覆盖等于没写。 */
  border-top: 1px solid var(--border, rgba(255, 255, 255, 0.14));
}
</style>
