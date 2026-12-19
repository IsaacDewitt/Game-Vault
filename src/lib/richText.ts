/**
 * 手账评价的「极简 Markdown」渲染与摘要工具。
 *
 * 口径（2026-11-29 扩版，原版 2026-10-24）：
 * - 认六样：空行分段、1~3 级标题 `#`、行首 `- ` / `* ` / `+ ` 列表（缩进两级）、
 *   `> ` 引用、`---` 分隔线、行内 `**加粗**` 与 `` `代码` ``；
 * - 其余语法（斜体 / 链接 / 图片 / 表格 / 代码块 / 任务列表）一律原样当文本，
 *   不做半吊子猜测；
 * - **存储永远存用户敲的原文**，本模块只在阅读时穿衣。切回编辑看到的一定是原料，
 *   一个星号都不会被吃掉；
 * - 解析结果是结构化数据（块 → 内联片段），由模板 `v-for` 渲染，
 *   全程不碰 `innerHTML` / `v-html`，从根上不给出注入面。
 */

/** 段落/列表项内的一段文字；`bold` / `code` 恒有值，模板不用做 undefined 判断 */
export interface RichInline {
  text: string;
  bold: boolean;
  code: boolean;
}

export interface RichParagraph {
  type: "paragraph";
  inlines: RichInline[];
}

export interface RichHeading {
  type: "heading";
  level: 1 | 2 | 3;
  inlines: RichInline[];
}

export interface RichQuote {
  type: "quote";
  /** 连续引用行的内容按 `\n` 合并，靠容器 `white-space: pre-wrap` 还原换行 */
  inlines: RichInline[];
}

export interface RichDivider {
  type: "divider";
}

export interface RichListItem {
  inlines: RichInline[];
  /** 0 = 顶层，1 = 缩进一层（两级封顶，再深的部分原样留在文本里） */
  depth: 0 | 1;
}

export interface RichList {
  type: "list";
  items: RichListItem[];
}

export type RichBlock = {type:"shot";key:string} | RichParagraph | RichHeading | RichQuote | RichDivider | RichList;

/** 行首列表标记：捕获前导缩进（定层级）与内容 */
const LIST_ITEM_RE = /^([ \t]*)[-*+][ \t]+(.*)$/;
/** 标题：1~3 级，`#` 后必须有空白（`#标签` 不算标题） */
const HEADING_RE = /^([ \t]*)(#{1,3})[ \t]+(.*)$/;
/** 引用：`>` 后可有可无一个空格 */
const QUOTE_RE = /^[ \t]*>[ \t]?(.*)$/;
/** 分隔线：三个以上同种符号，符号之间允许空白（`---` / `***` / `- - -`） */
const DIVIDER_RE = /^[ \t]*([-*_])(?:[ \t]*\1){2,}[ \t]*$/;

/** 前导空白折算层级：2 空格或 1 个 tab 算一层，两级封顶 */
function indentDepth(prefix: string): 0 | 1 {
  let width = 0;
  for (const ch of prefix) width += ch === "\t" ? 2 : 1;
  return width >= 2 ? 1 : 0;
}

/**
 * 拆内联加粗与行内代码。
 *
 * 手写扫描而非正则，为的是把「未闭合的 `**` / 反引号」原样留在文本里——
 * 正则遇到半截源码很容易整段吞掉，用户写的记号码会凭空消失。
 *
 * 代码优先于加粗：`` `**x**` `` 里的星号是字面量，不再解析。
 */
function parseInlines(text: string): RichInline[] {
  const out: RichInline[] = [];
  let buffer = "";
  let i = 0;

  const flush = () => {
    if (!buffer) return;
    out.push({ text: buffer, bold: false, code: false });
    buffer = "";
  };

  while (i < text.length) {
    // 行内代码：单个反引号包裹，内部不再解析任何记号
    if (text[i] === "`") {
      const end = text.indexOf("`", i + 1);
      // 中间至少一个字符：`` 两个相邻反引号不算代码
      if (end > i + 1) {
        flush();
        out.push({ text: text.slice(i + 1, end), bold: false, code: true });
        i = end + 1;
        continue;
      }
    }

    if (text[i] === "*" && text[i + 1] === "*") {
      const end = text.indexOf("**", i + 2);
      // `end > i + 2` 保证中间至少有一个字符（`****` 不算加粗）
      if (end > i + 2) {
        flush();
        out.push({ text: text.slice(i + 2, end), bold: true, code: false });
        i = end + 2;
        continue;
      }
    }

    buffer += text[i];
    i += 1;
  }

  flush();
  return out;
}

/**
 * 把原文解析成渲染块。
 *
 * 空行是唯一的分段信号：段内的单换行保留在文本里，靠容器 `white-space: pre-wrap`
 * 还原（这样既不用插 `<br>`，也不破坏加粗 / 代码片段的分段）。
 *
 * 判定顺序有讲究：分隔线必须排在列表之前，否则 `- - -` 会被当成一个破折号打头的列表项。
 */
export function parseRichText(src: string): RichBlock[] {
  const blocks: RichBlock[] = [];
  if (!src) return blocks;

  const lines = src.replace(/\r\n?/g, "\n").split("\n");
  let paragraph: string[] = [];
  let list: RichListItem[] | null = null;
  let quote: string[] | null = null;

  const flushParagraph = () => {
    if (paragraph.length === 0) return;
    blocks.push({ type: "paragraph", inlines: parseInlines(paragraph.join("\n")) });
    paragraph = [];
  };
  const flushList = () => {
    if (!list) return;
    blocks.push({ type: "list", items: list });
    list = null;
  };
  const flushQuote = () => {
    if (!quote) return;
    blocks.push({ type: "quote", inlines: parseInlines(quote.join("\n")) });
    quote = null;
  };
  const flushAll = () => {
    flushParagraph();
    flushList();
    flushQuote();
  };

  for (const raw of lines) {
    if (raw.trim() === "") {
      flushAll();
      continue;
    }

    const shot = /^!\[截图\]\(vault:([^)]+)\)$/.exec(raw.trim());
    if (shot) {
      try {
        const key=decodeURIComponent(shot[1]);
        flushAll();
        blocks.push({type:"shot",key});
        continue;
      } catch { /* 损坏的标记回退为纯文本 */ }
    }
    if (DIVIDER_RE.test(raw)) {
      flushAll();
      blocks.push({ type: "divider" });
      continue;
    }

    const heading = HEADING_RE.exec(raw);
    if (heading) {
      flushAll();
      blocks.push({
        type: "heading",
        level: heading[2].length as 1 | 2 | 3,
        inlines: parseInlines(heading[3]),
      });
      continue;
    }

    const quoted = QUOTE_RE.exec(raw);
    if (quoted) {
      flushParagraph();
      flushList();
      if (!quote) quote = [];
      quote.push(quoted[1]);
      continue;
    }

    const item = LIST_ITEM_RE.exec(raw);
    if (item) {
      flushParagraph();
      flushQuote();
      if (!list) list = [];
      list.push({ inlines: parseInlines(item[2]), depth: indentDepth(item[1]) });
      continue;
    }

    flushList();
    flushQuote();
    paragraph.push(raw);
  }

  flushAll();
  return blocks;
}

/** 字数：不计空白字符（空格 / 换行 / 制表符），按码点算，emoji 记 1 字 */
export function countChars(src: string): number {
  if (!src) return 0;
  return Array.from(src.replace(/\s/g, "")).length;
}

/**
 * 生成卡片墙摘要：抹掉 Markdown 记号、把换行压成空格、超长截断加省略号。
 *
 * 摘要只求「一眼知道写了什么」，不保留排版；因此列表符号、标题井号、引用尖角
 * 也都一并去掉，否则摘要里会出现 `# 标题` 这种源代码味道的残渣。
 */
export function previewText(src: string, maxLen = 60): string {
  if (!src) return "";
  const flat = src
    .replace(/!\[截图\]\(vault:[^)]+\)/g,"[截图]")
    .replace(/\r\n?/g, "\n")
    // 整行分隔线：抹成空行，交给后面的空白压缩
    .replace(/^[ \t]*([-*_])(?:[ \t]*\1){2,}[ \t]*$/gm, "")
    // 标题井号 / 引用尖角（行首）
    .replace(/^[ \t]*#{1,3}[ \t]+/gm, "")
    .replace(/^[ \t]*>[ \t]?/gm, "")
    // 行内代码的反引号成对剥掉，未闭合的留着（与渲染口径一致）
    .replace(/`([^`\n]+)`/g, "$1")
    .replace(/\*\*(.+?)\*\*/g, "$1")
    .replace(/^[ \t]*[-*+][ \t]+/gm, "")
    .replace(/\s+/g, " ")
    .trim();

  const chars = Array.from(flat);
  if (chars.length <= maxLen) return flat;
  return chars.slice(0, maxLen).join("").trimEnd() + "…";
}
