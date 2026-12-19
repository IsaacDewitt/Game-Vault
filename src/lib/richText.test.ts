import { describe, expect, it } from "vitest";
import type { RichInline } from "./richText";
import { countChars, parseRichText, previewText } from "./richText";

/** 内联片段压回带记号的字符串，便于断言 */
function inlineText(inlines: RichInline[]): string {
  return inlines
    .map((i) => (i.code ? `\`${i.text}\`` : i.bold ? `**${i.text}**` : i.text))
    .join("");
}

/** 把解析结果压成便于断言的扁平形态；嵌套列表项前缀 `» ` */
function shape(src: string) {
  return parseRichText(src).map((b) => {
    switch (b.type) {
      case "paragraph":
        return { type: "p", text: inlineText(b.inlines) };
      case "heading":
        return { type: "h", level: b.level, text: inlineText(b.inlines) };
      case "quote":
        return { type: "q", text: inlineText(b.inlines) };
      case "divider":
        return { type: "hr" };
      case "list":
        return {
          type: "ul",
          items: b.items.map((it) => (it.depth === 1 ? "» " : "") + inlineText(it.inlines)),
        };
    }
  });
}

describe("parseRichText", () => {
  it("空输入不产出任何块", () => {
    expect(parseRichText("")).toEqual([]);
    expect(parseRichText("   \n\t\n ")).toEqual([]);
  });

  it("单段落原样保留（含段内换行）", () => {
    expect(shape("第一行\n第二行")).toEqual([{ type: "p", text: "第一行\n第二行" }]);
  });

  it("空行是唯一的分段信号", () => {
    expect(shape("甲\n\n乙")).toEqual([
      { type: "p", text: "甲" },
      { type: "p", text: "乙" },
    ]);
    // 连续空行不产生空段落
    expect(shape("甲\n\n\n\n乙")).toEqual([
      { type: "p", text: "甲" },
      { type: "p", text: "乙" },
    ]);
  });

  it("行首 - * + 归为同一列表", () => {
    expect(shape("- 甲\n* 乙\n+ 丙")).toEqual([{ type: "ul", items: ["甲", "乙", "丙"] }]);
  });

  it("列表与段落互相打断，不串味", () => {
    expect(shape("开场白\n- 甲\n- 乙\n收尾")).toEqual([
      { type: "p", text: "开场白" },
      { type: "ul", items: ["甲", "乙"] },
      { type: "p", text: "收尾" },
    ]);
  });

  it("空行拆开的是两个列表", () => {
    expect(shape("- 甲\n\n- 乙")).toEqual([
      { type: "ul", items: ["甲"] },
      { type: "ul", items: ["乙"] },
    ]);
  });

  it("** 包裹的内容标记为加粗，其余片段不动", () => {
    const blocks = parseRichText("**结论**：值 9 分");
    expect(blocks).toHaveLength(1);
    const p = blocks[0];
    expect(p.type).toBe("paragraph");
    if (p.type !== "paragraph") return;
    expect(p.inlines).toEqual([
      { text: "结论", bold: true, code: false },
      { text: "：值 9 分", bold: false, code: false },
    ]);
  });

  it("列表项内的加粗同样生效", () => {
    expect(shape("- **战斗**手感极好")).toEqual([{ type: "ul", items: ["**战斗**手感极好"] }]);
  });

  it("未闭合的 ** 原样保留，不被吞掉", () => {
    expect(shape("先说**结论")).toEqual([{ type: "p", text: "先说**结论" }]);
    expect(shape("**未闭合")).toEqual([{ type: "p", text: "**未闭合" }]);
    // 混在段落里的四个星号仍是字面量（整行 **** 归分隔线，见分隔线用例）
    expect(shape("甲 **** 乙")).toEqual([{ type: "p", text: "甲 **** 乙" }]);
  });

  it("表格仍然当普通文本（明确不支持）", () => {
    expect(shape("| a | b |\n| --- | --- |")).toEqual([
      { type: "p", text: "| a | b |\n| --- | --- |" },
    ]);
  });

  it("CRLF 与 CR 都归一成换行", () => {
    expect(shape("甲\r\n\r\n乙")).toEqual([
      { type: "p", text: "甲" },
      { type: "p", text: "乙" },
    ]);
    expect(shape("甲\r乙")).toEqual([{ type: "p", text: "甲\n乙" }]);
  });
});

describe("parseRichText · 标题", () => {
  it("1~3 级各归各层", () => {
    expect(shape("# 大标题\n## 中标题\n### 小标题")).toEqual([
      { type: "h", level: 1, text: "大标题" },
      { type: "h", level: 2, text: "中标题" },
      { type: "h", level: 3, text: "小标题" },
    ]);
  });

  it("`#` 后无空白、或超过三级，都不算标题", () => {
    expect(shape("#标签 不是标题")).toEqual([{ type: "p", text: "#标签 不是标题" }]);
    expect(shape("#### 四级")).toEqual([{ type: "p", text: "#### 四级" }]);
  });

  it("标题内可嵌加粗与行内代码", () => {
    expect(shape("## **结论**与`细节`")).toEqual([
      { type: "h", level: 2, text: "**结论**与`细节`" },
    ]);
  });

  it("标题打断段落，也不并进列表", () => {
    expect(shape("前言\n# 标题\n正文")).toEqual([
      { type: "p", text: "前言" },
      { type: "h", level: 1, text: "标题" },
      { type: "p", text: "正文" },
    ]);
  });
});

describe("parseRichText · 行内代码", () => {
  it("反引号包裹的内容标记为 code，前后文本不受影响", () => {
    expect(parseRichText("按 `Tab` 开地图")).toEqual([
      {
        type: "paragraph",
        inlines: [
          { text: "按 ", bold: false, code: false },
          { text: "Tab", bold: false, code: true },
          { text: " 开地图", bold: false, code: false },
        ],
      },
    ]);
  });

  it("代码内的 ** 是字面量，不再解析成加粗", () => {
    expect(shape("`**不是加粗**`")).toEqual([{ type: "p", text: "`**不是加粗**`" }]);
  });

  it("未闭合或空的反引号原样保留", () => {
    expect(shape("按 `Tab 开")).toEqual([{ type: "p", text: "按 `Tab 开" }]);
    expect(shape("``")).toEqual([{ type: "p", text: "``" }]);
    expect(shape("```")).toEqual([{ type: "p", text: "```" }]);
  });
});

describe("parseRichText · 引用", () => {
  it("连续引用行合并成一块，内部换行保留", () => {
    expect(shape("> 甲\n> 乙")).toEqual([{ type: "q", text: "甲\n乙" }]);
  });

  it("`>` 后无空格也认", () => {
    expect(shape(">无空格")).toEqual([{ type: "q", text: "无空格" }]);
  });

  it("空行与普通段落都会打断引用", () => {
    expect(shape("> 甲\n\n> 乙")).toEqual([
      { type: "q", text: "甲" },
      { type: "q", text: "乙" },
    ]);
    expect(shape("> 甲\n正文")).toEqual([
      { type: "q", text: "甲" },
      { type: "p", text: "正文" },
    ]);
  });

  it("段落中间的尖角不是引用", () => {
    expect(shape("甲 > 乙")).toEqual([{ type: "p", text: "甲 > 乙" }]);
  });
});

describe("parseRichText · 分隔线", () => {
  it("--- / *** / - - - 都认", () => {
    expect(shape("甲\n\n---\n\n乙")).toEqual([
      { type: "p", text: "甲" },
      { type: "hr" },
      { type: "p", text: "乙" },
    ]);
    expect(shape("***")).toEqual([{ type: "hr" }]);
    expect(shape("****")).toEqual([{ type: "hr" }]);
    expect(shape("- - -")).toEqual([{ type: "hr" }]);
    expect(shape("_ _ _")).toEqual([{ type: "hr" }]);
  });

  it("不足三个符号不算分隔线", () => {
    expect(shape("--")).toEqual([{ type: "p", text: "--" }]);
    expect(shape("**")).toEqual([{ type: "p", text: "**" }]);
  });

  it("表格分隔行不会被误判（行内有管道符）", () => {
    expect(shape("| --- |")).toEqual([{ type: "p", text: "| --- |" }]);
  });
});

describe("parseRichText · 嵌套列表", () => {
  it("两空格或一个 tab 缩进落第二层，单空格不算", () => {
    expect(shape("- 甲\n  - 甲一\n- 乙")).toEqual([
      { type: "ul", items: ["甲", "» 甲一", "乙"] },
    ]);
    expect(shape("\t- 甲")).toEqual([{ type: "ul", items: ["» 甲"] }]);
    expect(shape(" - 甲")).toEqual([{ type: "ul", items: ["甲"] }]);
  });

  it("层级封顶两层，再深的缩进仍归第二层（内容不丢）", () => {
    expect(shape("    - 深缩进")).toEqual([{ type: "ul", items: ["» 深缩进"] }]);
  });

  it("标记后的空白不参与层级计算", () => {
    expect(shape("-\t甲")).toEqual([{ type: "ul", items: ["甲"] }]);
  });
});

describe("parseRichText · 混合排版", () => {
  it("六种块按出现顺序产出", () => {
    const src = [
      "# 总评",
      "",
      "值 **9 分**，`Tab` 开地图。",
      "",
      "## 优点",
      "",
      "- 战斗爽",
      "  - 处决动画",
      "",
      "> 一句台词",
      "",
      "---",
      "",
      "## 缺点",
      "",
      "- 优化差",
    ].join("\n");

    expect(shape(src)).toEqual([
      { type: "h", level: 1, text: "总评" },
      { type: "p", text: "值 **9 分**，`Tab` 开地图。" },
      { type: "h", level: 2, text: "优点" },
      { type: "ul", items: ["战斗爽", "» 处决动画"] },
      { type: "q", text: "一句台词" },
      { type: "hr" },
      { type: "h", level: 2, text: "缺点" },
      { type: "ul", items: ["优化差"] },
    ]);
  });

  it("内联片段必带 bold / code 两个布尔位，模板无需判空", () => {
    for (const block of parseRichText("普通 **粗** `码`")) {
      if (block.type === "paragraph") {
        for (const seg of block.inlines) {
          expect(typeof seg.bold).toBe("boolean");
          expect(typeof seg.code).toBe("boolean");
        }
      }
    }
  });
});

describe("countChars", () => {
  it("不计空白字符", () => {
    expect(countChars("")).toBe(0);
    expect(countChars("  \n\t ")).toBe(0);
    expect(countChars("空洞 骑士")).toBe(4);
  });

  it("emoji 按一个字算（按码点而非 UTF-16 长度）", () => {
    expect(countChars("🎮")).toBe(1);
  });
});

describe("previewText", () => {
  it("抹掉加粗与列表记号后压成一行", () => {
    expect(previewText("- **好**玩\n- 耐玩")).toBe("好玩 耐玩");
  });

  it("抹掉标题井号、引用尖角、分隔线与反引号", () => {
    expect(previewText("# 总评\n\n> 好游戏\n\n---\n\n用 `Tab` 开图")).toBe("总评 好游戏 用 Tab 开图");
  });

  it("超过上限截断并加省略号", () => {
    const out = previewText("一".repeat(50), 10);
    expect(out).toBe("一".repeat(10) + "…");
  });

  it("恰好等于上限时不截断", () => {
    expect(previewText("一".repeat(10), 10)).toBe("一".repeat(10));
  });

  it("空输入返回空串", () => {
    expect(previewText("")).toBe("");
    expect(previewText("  \n ")).toBe("");
  });
});

it("截图标记只接受本地图库引用，普通图片链接保留原文",()=>{
  const token="![截图](vault:"+encodeURIComponent("游戏/1.png")+")";
  expect(parseRichText(token)).toEqual([{type:"shot",key:"游戏/1.png"}]);
  expect(previewText(token)).toBe("[截图]");
  expect(parseRichText("![截图](https://example.org/img.png)")[0].type).toBe("paragraph");
});
