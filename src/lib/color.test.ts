import { describe, it, expect } from "vitest";
import { relativeLuminance, isLowContrastBg, isValidHexColor } from "./color";

describe("relativeLuminance", () => {
  it("纯黑与纯白落在两端", () => {
    expect(relativeLuminance("#000000")).toBeCloseTo(0, 5);
    expect(relativeLuminance("#ffffff")).toBeCloseTo(1, 5);
  });

  it("默认暗色背景接近纯黑、默认亮色背景接近纯白", () => {
    expect(relativeLuminance("#101014")).toBeLessThan(0.01);
    expect(relativeLuminance("#f5f5f5")).toBeGreaterThan(0.85);
  });

  it("中灰落在两个主题的对比度阈值之间", () => {
    expect(relativeLuminance("#9e9e9e")).toBeGreaterThan(0.3);
    expect(relativeLuminance("#9e9e9e")).toBeLessThan(0.35);
  });
});

describe("isLowContrastBg", () => {
  it("暗色主题：默认中性黑不告警，纯白告警", () => {
    expect(isLowContrastBg("#101014", true)).toBe(false);
    expect(isLowContrastBg("#ffffff", true)).toBe(true);
  });

  it("亮色主题：默认浅灰不告警，中性黑告警", () => {
    expect(isLowContrastBg("#f5f5f5", false)).toBe(false);
    expect(isLowContrastBg("#101014", false)).toBe(true);
  });

  it("九个暗色预设在暗色主题下都不告警", () => {
    for (const hex of ["#000000", "#101014", "#18181c", "#202124", "#2b2b30", "#34373e", "#1e2430", "#1a1a2e", "#16213e"]) {
      expect(isLowContrastBg(hex, true)).toBe(false);
    }
  });

  it("九个亮色预设在亮色主题下都不告警", () => {
    for (const hex of ["#ffffff", "#f5f5f5", "#e8eaed", "#eef1f6", "#f7f3ec", "#e3e8ef", "#f0ecf6", "#e9f0ea", "#e5e7eb"]) {
      expect(isLowContrastBg(hex, false)).toBe(false);
    }
  });

  it("非法或敲了一半的 hex 不告警也不抛错", () => {
    expect(isValidHexColor("#1")).toBe(false);
    expect(isLowContrastBg("#1", true)).toBe(false);
    expect(isLowContrastBg("#zzzzzz", false)).toBe(false);
    expect(isLowContrastBg("", true)).toBe(false);
  });

  it("按 4.5:1 口径判定：中灰不再暗色漏报 / 亮色误报", () => {
    // #9e9e9e（亮度 0.342）：暗色浅字 2.03:1 必须告警，亮色深字 5.79:1 不该告警
    expect(isLowContrastBg("#9e9e9e", true)).toBe(true);
    expect(isLowContrastBg("#9e9e9e", false)).toBe(false);
    // #808080（亮度 0.216）：两端都不足 4.5:1，两边都要告警
    expect(isLowContrastBg("#808080", true)).toBe(true);
    expect(isLowContrastBg("#808080", false)).toBe(true);
  });

  it("同一个颜色在明暗两个主题下判定可以相反", () => {
    // 偏亮的背景：暗色主题的浅字看不清，亮色主题的深字没问题
    expect(isLowContrastBg("#c0c0c0", true)).toBe(true);
    expect(isLowContrastBg("#c0c0c0", false)).toBe(false);
    // 偏暗的背景：暗色主题没问题，亮色主题的深字看不清
    expect(isLowContrastBg("#34373e", true)).toBe(false);
    expect(isLowContrastBg("#34373e", false)).toBe(true);
  });
});
