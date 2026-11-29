/**
 * 颜色工具函数
 */

/** 校验是否为合法的 #RRGGBB 十六进制颜色 */
export function isValidHexColor(hex: string): boolean {
  return /^#[0-9a-fA-F]{6}$/.test(hex.trim());
}

/** 将颜色变亮指定百分比 */
export function lightenColor(hex: string, percent: number): string {
  const num = parseInt(hex.replace("#", ""), 16);
  const r = Math.min(255, ((num >> 16) & 0xff) + Math.round(255 * percent / 100));
  const g = Math.min(255, ((num >> 8) & 0xff) + Math.round(255 * percent / 100));
  const b = Math.min(255, (num & 0xff) + Math.round(255 * percent / 100));
  return `#${((r << 16) | (g << 8) | b).toString(16).padStart(6, "0")}`;
}

/** 将颜色变暗指定百分比 */
export function darkenColor(hex: string, percent: number): string {
  const num = parseInt(hex.replace("#", ""), 16);
  const r = Math.max(0, ((num >> 16) & 0xff) - Math.round(255 * percent / 100));
  const g = Math.max(0, ((num >> 8) & 0xff) - Math.round(255 * percent / 100));
  const b = Math.max(0, (num & 0xff) - Math.round(255 * percent / 100));
  return `#${((r << 16) | (g << 8) | b).toString(16).padStart(6, "0")}`;
}

/** WCAG 相对亮度（0 = 纯黑，1 = 纯白）。调用方需先保证 hex 合法。 */
export function relativeLuminance(hex: string): number {
  const num = parseInt(hex.trim().slice(1), 16);
  const [r, g, b] = [(num >> 16) & 0xff, (num >> 8) & 0xff, num & 0xff].map((v) => {
    const c = v / 255;
    return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/**
 * 背景与当前主题的主文字色对比度是否不足 4.5:1 —— 只用于设置页给出提示，不拦截输入。
 *
 * 阈值不能拍一个固定的亮度数：暗色主题用浅字（#e0e0e0），背景亮度一旦超过 ~0.127
 * 就撑不住 4.5:1；亮色主题用深字（#1f2430），背景亮度得高过 ~0.255 才够。
 * 直接按两端令牌的真实亮度算对比度，文字令牌以后调色也不用回来改常量。
 */
const DARK_THEME_TEXT_LUMINANCE = relativeLuminance("#e0e0e0");
const LIGHT_THEME_TEXT_LUMINANCE = relativeLuminance("#1f2430");

export function isLowContrastBg(hex: string, isDark: boolean): boolean {
  if (!isValidHexColor(hex)) return false;
  const bg = relativeLuminance(hex);
  const text = isDark ? DARK_THEME_TEXT_LUMINANCE : LIGHT_THEME_TEXT_LUMINANCE;
  const contrast = (Math.max(bg, text) + 0.05) / (Math.min(bg, text) + 0.05);
  return contrast < 4.5;
}
