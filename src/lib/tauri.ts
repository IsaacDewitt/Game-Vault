import { invoke } from "@tauri-apps/api/core";
import type { LaunchOutcome, SessionSnapshot } from "./launchState";

// ==================== 类型定义 ====================

export interface Game {
  id: string;
  name: string;
  /** 官方英文名（SteamGridDB 封面检索专用）：中文名的游戏靠它才能搜到图。
   *  LLM 拉取或手动填写；为空时检索退回 name（未启用 LLM 也能搜，只是命中率取决于原名） */
  name_en: string | null;
  install_path: string | null;
  exe_path: string | null;
  exe_name: string | null;
  /** 从 exe 文件读取的版本号 */
  exe_version: string | null;
  cover_local: string | null;
  cover_url: string | null;
  description: string | null;
  developer: string | null;
  publisher: string | null;
  release_date: string | null;
  genres: string[];
  play_time_seconds: number;
  last_played: string | null;
  play_count: number;
  is_favorite: boolean;
  /** 游戏状态: "unplayed", "playing", "completed", "abandoned" */
  status: string;
  added_at: string;
  updated_at: string | null;
  /** HLTB 主线时长（分钟） */
  hltb_main_story: number | null;
  /** HLTB 主线+支线时长（分钟） */
  hltb_main_extra: number | null;
  /** HLTB 完美通关时长（分钟） */
  hltb_completionist: number | null;
  /** 游戏存档路径列表 */
  save_paths: string[];
  /** exe 文件最后修改时间（Unix 时间戳秒数），用于缓存判断 */
  exe_modified_at: number | null;
  /** exe 文件大小（字节），用于缓存判断 */
  exe_file_size: number | null;
  /** 来源平台："local"（本地/手动添加）、"steam"、"epic" */
  platform: string;
  /** 平台侧标识：Steam=appid；Epic="CatalogNamespace:CatalogItemId:AppName"；local=null */
  platform_id: string | null;
  /** 自定义启动参数：本地游戏启动时原样追加到 exe 之后（如 -savetouserdir）。
   *  未经 shell，环境变量不展开；Steam/Epic 游戏忽略此字段 */
  launch_args: string | null;
}

/**
 * 游戏列表排序条件。
 *
 * 筛选（搜索 / 状态 / 类型 / 收藏）不在后端做，口径归 `lib/gameFilter.ts` 独家所有，
 * 故这里没有对应字段——2026-10-17 与后端 `GameFilter` 同步瘦身。
 */
export interface GameFilter {
  sort_by?: string;
  sort_order?: string;
}


export interface PlayStats {
  game_id: string;
  game_name: string;
  total_seconds: number;
  play_count: number;
  last_played: string | null;
  /** 该条目已从库内移除，仅保留历史时长（删除游戏不删记录） */
  is_removed: boolean;
}

export interface DailyStats {
  date: string;
  total_seconds: number;
  sessions_count: number;
}

export interface GenreStats {
  genre: string;
  total_seconds: number;
  game_count: number;
}

export interface HeatmapDay {
  date: string;
  total_seconds: number;
}

export interface HourlyStats {
  hour: number;
  weekday: number;
  total_seconds: number;
}

export interface Settings {
  theme: string;
  language: string;
  steamgriddb_api_key: string;
  llm_protocol: string;
  llm_api_key: string;
  llm_base_url: string;
  llm_model: string;
  llm_enabled: boolean;
  accent_color: string;
  /** 暗色主题全窗口背景色（hex） */
  app_bg_dark: string;
  /** 亮色主题全窗口背景色（hex） */
  app_bg_light: string;
  window_width: number;
  window_height: number;
  /** 截图保存目录（默认 %USERPROFILE%\Videos，与 NVIDIA App 一致） */
  screenshot_dir: string;
  /** 截图快捷键（默认 F12，与 Steam 一致） */
  screenshot_hotkey: string;
  /** 手柄截图键（组合键，形如 `LB+A`；空串 = 未设置） */
  screenshot_gamepad_hotkey: string;
}

// ==================== 成就系统 ====================

export interface AchievementDef {
  id: string;
  base_id: string;
  name: string;
  /** "global" | "pergame" */
  scope: string;
  /** "progress" | "collect" | "fun" | "challenge" */
  category: string;
  desc: string;
  icon: string;
  /** 当前等级（从 1 开始） */
  tier: number;
  /** 总等级数 */
  tier_total: number;
  target: number;
  /** 目标值量纲：seconds=秒（走时长格式），count=次/款/天（走纯数字） */
  unit: "seconds" | "count";
}

export interface GlobalAchievementStatus {
  def: AchievementDef;
  unlocked: boolean;
  unlocked_at: string | null;
  progress: number;
  target: number;
}

export interface GameAchievementStatus {
  def: AchievementDef;
  unlocked: boolean;
  unlocked_at: string | null;
  progress: number;
  target: number;
}

export interface GameAchievements {
  game_id: string;
  game_name: string;
  /** 该条目已从库中删除，仅成就解锁记录留档 */
  removed: boolean;
  achievements: GameAchievementStatus[];
}

export interface AchievementSummary {
  global: GlobalAchievementStatus[];
  per_game: GameAchievements[];
  total_count: number;
  unlocked_count: number;
}

export interface UnlockEvent {
  def: AchievementDef;
  game_id: string | null;
}

export async function getAchievements(): Promise<AchievementSummary> {
  return invoke("get_achievements");
}

/** 手动触发成就检测，返回本次新解锁的事件列表 */
export async function checkAchievements(): Promise<UnlockEvent[]> {
  return invoke("check_achievements");
}

// ==================== Tauri 命令封装 ====================

export async function getGames(filter?: GameFilter): Promise<Game[]> {
  return invoke("get_games", { filter });
}

export async function getGameDetail(gameId: string): Promise<Game | null> {
  return invoke("get_game_detail", { gameId });
}

/** 返回启动方式：spawned = 本地 exe 已拉起（可直接算游玩中）；
 *  delegated = 只把 URI 交给 Steam/Epic（前端应显示「启动中」，等后端转正）；
 *  untracked = 已启动但缺少身份签名，不追踪、不显示游玩中。 */
export async function launchGame(gameId: string): Promise<LaunchOutcome> {
  return invoke<LaunchOutcome>("launch_game", { gameId });
}

/** 停止计时（不关闭游戏进程）。返回 stopped / cancelled / not_found */
export async function stopGame(gameId: string): Promise<string> {
  return invoke<string>("stop_game", { gameId });
}

/** 后端会话状态快照：前端挂载 / 重连时对齐三态，不再自己猜 */
export async function getActiveSessions(): Promise<SessionSnapshot[]> {
  return invoke<SessionSnapshot[]>("get_active_sessions");
}

export async function toggleFavorite(gameId: string): Promise<boolean> {
  return invoke("toggle_favorite", { gameId });
}

/** 删除游戏。keepCover 默认 true：封面挪进 covers/archive 留档，重装后自动回归 */
export async function deleteGame(gameId: string, keepCover = true): Promise<void> {
  return invoke("delete_game", { gameId, keepCover });
}

export async function addGameManual(name: string, exePath: string): Promise<Game> {
  return invoke("add_game_manual", { name, exePath });
}

/** 平台游戏候选（扫描结果） */
export interface PlatformGame {
  platform: string;
  platform_id: string;
  name: string;
  install_path: string;
  exe_path: string | null;
  exe_name: string | null;
  size_bytes: number | null;
  version: string | null;
  /** 安装路径已在库中（前端应禁止重复勾选） */
  already_added: boolean;
  /** 库中有同名条目但路径不同（仅提示，不阻止导入） */
  same_name_in_library: boolean;
}

/** 平台批量导入结果 */
export interface ImportSummary {
  imported: number;
  skipped: number;
  reclaimed: number;
  failed: number;
  errors: string[];
}

/** 扫描本机已安装的平台游戏（platform: "steam" | "epic"） */
export async function scanPlatformGames(platform: string): Promise<PlatformGame[]> {
  return invoke("scan_platform_games", { platformName: platform });
}

/** 批量导入平台游戏 */
export async function importPlatformGames(items: PlatformGame[]): Promise<ImportSummary> {
  return invoke("import_platform_games", { items });
}

/** 启动时批量刷新所有游戏的 exe 版本号，返回更新数量 */
export async function refreshExeVersions(): Promise<number> {
  return invoke("refresh_exe_versions");
}

export async function setGameCover(gameId: string, coverPath: string): Promise<void> {
  return invoke("set_game_cover", { gameId, coverPath });
}

export async function removeGameCover(gameId: string): Promise<void> {
  return invoke("remove_game_cover", { gameId });
}

export interface CoverFetchResult {
  fetched: number;
  total: number;
  errors: string[];
}

export async function fetchMissingCovers(): Promise<CoverFetchResult> {
  return invoke("fetch_missing_covers");
}

/** 批量获取缺失游戏信息的游戏 */
export async function fetchMissingGameInfo(): Promise<CoverFetchResult> {
  return invoke("fetch_missing_game_info");
}

/**
 * 封面路径集合：main 为原图（详情页用），thumb 为缩略图（卡片网格/排行用，可缺省）。
 * 含已移除游戏的留档封面（时长排行里的「已移除」条目照样有图）。
 *
 * `updated_at` 是**主图最后一次被替换**的时刻，专供拼 asset URL 的破缓存参数：
 * 封面文件名恒为 `<owner_id>.<ext>`，换封面原地覆盖同名文件，URL 逐字节不变，
 * WebView2 会直接命中图片缓存继续显示旧图。缺省时（旧数据/兜底路径）前端
 * 回退到条目自身的 updated_at。
 */
export interface CoverSet {
  main: string | null;
  thumb: string | null;
  updated_at?: string | null;
}

/** 所有主体封面映射的键：游戏用裸 id，手账用 `review:<id>` */
export function coverKey(ownerKind: "game" | "review", ownerId: string): string {
  return ownerKind === "game" ? ownerId : `review:${ownerId}`;
}

export async function getAllCovers(): Promise<Record<string, CoverSet>> {
  return invoke("get_all_covers");
}

/** 检查单个游戏的存档路径是否存在（编辑后局部刷新用） */
export async function checkSavePathsForGame(gameId: string): Promise<boolean> {
  return invoke("check_save_paths_for_game", { gameId });
}

export interface CoverOption {
  thumb_url: string;
  url: string;
  width: number;
  height: number;
  style: string;
}

export async function fetchCoverOptions(gameId: string): Promise<CoverOption[]> {
  return invoke("fetch_cover_options", { gameId });
}

export async function setGameCoverFromUrl(gameId: string, url: string): Promise<void> {
  return invoke("set_game_cover_from_url", { gameId, url });
}

/** 用 Steam 官方封面（按 appid 直取 Valve 图床，不经过 SteamGridDB） */
export async function setGameCoverFromSteam(gameId: string): Promise<void> {
  return invoke("set_game_cover_from_steam", { gameId });
}


export async function getPlayStats(limit?: number): Promise<PlayStats[]> {
  return invoke("get_play_stats", { limit });
}

export async function getDailyStats(days?: number): Promise<DailyStats[]> {
  return invoke("get_daily_stats", { days });
}

export async function getOverviewStats(): Promise<{
  game_count: number;
  total_play_time: number;
  monthly_play_time: number;
  today_play_time: number;
}> {
  return invoke("get_overview_stats");
}

export async function getGenreStats(): Promise<GenreStats[]> {
  return invoke("get_genre_stats");
}

export async function getHeatmapStats(days?: number): Promise<HeatmapDay[]> {
  return invoke("get_heatmap_stats", { days });
}

export async function getHourlyStats(): Promise<HourlyStats[]> {
  return invoke("get_hourly_stats");
}

export async function setGameStatus(gameId: string, status: string): Promise<void> {
  return invoke("set_game_status", { gameId, status });
}

export async function fetchGameInfoLlm(gameId: string): Promise<Game> {
  return invoke("fetch_game_info_llm", { gameId });
}

export async function getSettings(): Promise<Settings> {
  return invoke("get_settings");
}

export async function saveSettings(settings: Settings): Promise<void> {
  return invoke("save_settings", { settings });
}

/** 自动保存白名单字段：改动即生效项（主题/主题色/明暗背景色/截图目录/快捷键/手柄截图键/语言） */
export type AutoSavePatch = Partial<
  Pick<
    Settings,
    | "theme"
    | "accent_color"
    | "app_bg_dark"
    | "app_bg_light"
    | "screenshot_dir"
    | "screenshot_hotkey"
    | "screenshot_gamepad_hotkey"
    | "language"
  >
>;

/**
 * 自动保存（主题/主题色/截图目录/快捷键等即时生效字段）。
 * 后端只落盘 patch 内白名单键，其余设置保持库中现值——
 * 不会把改了但没点「保存设置」的 LLM/密钥/窗口尺寸顺带写盘。
 */
export async function saveSettingsPartial(patch: AutoSavePatch): Promise<void> {
  return invoke("save_settings_partial", { patch });
}

export async function exportGameData(filePath: string, includeKeys=false): Promise<{ main_path: string; keys_path: string | null }> {
  return invoke("export_game_data", { filePath, includeKeys });
}

export async function renameGame(gameId: string, newName: string): Promise<Game> {
  return invoke("rename_game", { gameId, newName });
}

export async function updateExePath(gameId: string, newExePath: string): Promise<Game> {
  return invoke("update_exe_path", { gameId, newExePath });
}

export async function importGameData(filePath: string): Promise<{ imported_games: number; settings_restored: boolean; keys_restored: number }> {
  return invoke("import_game_data", { filePath });
}

export async function getAllGenres(): Promise<string[]> {
  return invoke("get_all_genres");
}

export async function openSavePath(path: string): Promise<void> {
  return invoke("open_save_path", { path });
}

export async function updateSavePaths(gameId: string, savePaths: string[]): Promise<void> {
  return invoke("update_save_paths", { gameId, savePaths });
}

/** 检查所有游戏的存档路径是否存在，返回 game_id -> 存在与否 的映射 */
export async function checkSavePaths(): Promise<Record<string, boolean>> {
  return invoke("check_save_paths");
}

/**
 * update_game_meta 的入参
 *
 * ⚠️ 多词字段必须写成 **camelCase**：Tauri 在编译期把 Rust 参数名转成 camelCase 后才去
 * JSON 里查找（tauri-macros 的 ArgumentCase 默认 Camel），键名对不上时，
 * `Option<T>` 参数会走 `visitor.visit_none()` —— **静默当作"没提交"，不报错**。
 * 0.8.3 修复前这里用的 snake_case，导致 releaseDate / HLTB / savePaths 一直写不进去：
 * 界面提示"已保存"、命令返回成功，值却一个没变。
 * （单词字段如 description / genres 两种写法形态相同，故一直正常。）
 *
 * ⚠️【null 同样是坑（0.8.5 修复）】清空字段**不能传 null**：Tauri 参数层会把 JSON null
 * 一律折叠成最外层 None（= "没提交"，serde_json 对 Value::Null 走 visit_none），
 * 后端收不到任何清空信号。清空一律用哨兵值：文本 = 空串、数组 = 空数组、
 * HLTB = 0、launchArgs = 空串。详见各字段注释。
 */
export interface GameMetaInput {
  /** 空串 = 清空。⚠️ 不能传 null：Tauri 会把 JSON null 折叠成"没提交"，清空静默失效（0.8.5 修复） */
  description?: string;
  developer?: string;
  publisher?: string;
  /** 空串 = 清空发售日期（清空的日期选择器要转成 ""，不能传 null） */
  releaseDate?: string;
  /** 空数组 = 清空游戏类型（不能传 null） */
  genres?: string[];
  /** 0 = 清空（0 分钟时长本身即无效值；清空的数字框要转成 0，不能传 null） */
  hltbMainStory?: number;
  hltbMainExtra?: number;
  hltbCompletionist?: number;
  /** 空数组 = 清空存档路径 */
  savePaths?: string[];
  /** 空串/纯空白 = 清空启动参数（后端按 trim 后为空处理） */
  launchArgs?: string;
  /** 官方英文名（SteamGridDB 封面检索专用）。空串 = 清空，不传 = 保持现值 */
  nameEn?: string;
}

export async function updateGameMeta(gameId: string, meta: GameMetaInput): Promise<Game> {
  return invoke("update_game_meta", { gameId, ...meta });
}

export interface SavesBackupResult {
  exported: number;
  errors: string[];
}

export async function exportSavesBackup(exportPath: string): Promise<SavesBackupResult> {
  return invoke("export_saves_backup", { exportPath });
}

export interface SavesRestoreResult {
  restored: number;
  errors: string[];
}

/** ZIP 内一条冲突记录（大小 / CRC32 取自 ZIP 中央目录，不解压） */
export interface SaveConflictEntry {
  zip_name: string;
  size: number;
  crc32: number;
}

/** 同落点冲突：多条 ZIP 条目映射到同一最终路径，且内容不同 */
export interface SaveIntraConflict {
  dest: string;
  entries: SaveConflictEntry[];
}

/**
 * 冲突裁决策略：`first` 保留靠前一份、`last` 保留靠后一份。
 * 不传 = 后端按 abort 处理（拒绝恢复）—— 内容是同一份的重复条目会自动去重，不会被拦。
 */
export type SaveConflictPolicy = "first" | "last";

export async function importSavesBackup(
  zipPath: string,
  conflictPolicy?: SaveConflictPolicy
): Promise<SavesRestoreResult> {
  return invoke("import_saves_backup", { zipPath, conflictPolicy });
}

/** 存档恢复预览：即将写入的落点、会新建的目录、会被覆盖的文件、备份内冲突 */
export interface SavesRestorePreview {
  target_dirs: string[];
  dirs_to_create: string[];
  total_files: number;
  overwrite_count: number;
  overwrite_files: string[];
  /** 非空时必须让用户裁决保留哪一份（否则恢复会静默互相覆盖） */
  intra_conflicts: SaveIntraConflict[];
  warnings: string[];
}

export async function previewSavesBackup(zipPath: string): Promise<SavesRestorePreview> {
  return invoke("preview_saves_backup", { zipPath });
}

export interface PlaySessionDetail {
  id: number;
  game_id: string;
  game_name: string;
  start_time: string;
  end_time: string | null;
  duration_seconds: number;
}

export async function getPlaySessions(gameId?: string, limit?: number, offset?: number): Promise<PlaySessionDetail[]> {
  return invoke("get_play_sessions", { gameId, limit, offset });
}

export async function quitApp(): Promise<void> {
  return invoke("quit_app");
}

export async function getAutostartEnabled(): Promise<boolean> {
  return invoke("get_autostart_enabled");
}

export async function setAutostartEnabled(enabled: boolean): Promise<void> {
  return invoke("set_autostart_enabled", { enabled });
}

export async function setWindowSize(width: number, height: number): Promise<void> {
  return invoke("set_window_size", { width, height });
}

/** 前端诊断信息写入后端日志文件（如视口看门狗的自愈记录） */
export async function logDiag(message: string): Promise<void> {
  return invoke("log_frontend_diag", { message });
}

// ==================== 截图 ====================

/** 截图触发结果（后端事件 screenshot-taken 的 payload） */
export type ScreenshotOutcome =
  | {
      outcome: "captured";
      path: string;
      process_name: string;
      width: number;
      height: number;
      tone_map_path: string;
    }
  | { outcome: "no_active_game" }
  | { outcome: "foreground_mismatch" }
  /**
   * 系统当前没有前台窗口（`GetForegroundWindow()` 返回空，兜底重试也未命中）。
   *
   * 与 `foreground_mismatch` 分列：后者是"你此刻在别的程序里"，前者是系统层面取不到
   * 前台句柄（全屏独占切换期等瞬态），两者提示语必须能区分。
   */
  | { outcome: "no_foreground_window" }
  | { outcome: "failed"; message: string };

/** 截图目录信息（路径 / 是否存在 / 已有截图数量 / 定位来源） */
export interface ScreenshotDirInfo {
  path: string;
  exists: boolean;
  count: number;
  /** 定位来源："manual"(手账手动指定) | "game"(同名游戏 exe) | "tombstone"(游戏已删除，借墓碑) | "root"(截图根目录) */
  source: string;
}

/** 可选的截图目录（截图根目录下含图片的子目录） */
export interface ScreenshotDirOption {
  /** 目录名（相对截图根目录） */
  name: string;
  count: number;
}

/**
 * 打开截图文件夹（在文件管理器中）
 * - 传 gameId：打开该游戏的截图目录（无 exe_name 时退回截图根目录）
 * - 传 reviewId：打开手账条目的截图目录（手动指定 > 同名游戏 > 同名墓碑）
 * - 都不传：打开截图根目录（设置页入口）
 * 目录不存在时会自动创建
 */
export async function openScreenshotDir(gameId?: string, reviewId?: string): Promise<void> {
  return invoke("open_screenshot_dir", { gameId: gameId ?? null, reviewId: reviewId ?? null });
}

/**
 * 查询截图目录信息，不创建目录。
 * 传 gameId 查该游戏目录，传 reviewId 查手账条目的目录，都不传查截图根目录
 */
export async function getScreenshotDir(gameId?: string, reviewId?: string): Promise<ScreenshotDirInfo> {
  return invoke("get_screenshot_dir", { gameId: gameId ?? null, reviewId: reviewId ?? null });
}

/** 列出截图根目录下含图片的子目录（手账「指定截图目录」选择器用） */
export async function listScreenshotDirs(): Promise<ScreenshotDirOption[]> {
  return invoke("list_screenshot_dirs");
}

/** 查询截图热键注册状态：null=注册成功，字符串=注册失败原因 */
export async function getScreenshotHotkeyStatus(): Promise<string | null> {
  return invoke("get_screenshot_hotkey_status");
}

/**
 * 开始录制手柄截图键：在 `gamepad-hotkey-recorded`（成功，payload 为组合键字符串）
 * 或 `gamepad-hotkey-record-failed`（失败原因）事件里拿结果。
 */
export async function startGamepadHotkeyRecording(): Promise<void> {
  return invoke("start_gamepad_hotkey_recording");
}

/** 取消手柄截图键录制（中途放弃 / 离开设置页） */
export async function cancelGamepadHotkeyRecording(): Promise<void> {
  return invoke("cancel_gamepad_hotkey_recording");
}

// ==================== 游戏手账 ====================

export interface Review {
  id: string;
  name: string;
  /** 官方英文名（LLM 拉取或手动填写；SteamGridDB 检索与展示优先用） */
  name_en: string | null;
  /** 本地封面缓存文件路径 */
  cover_local: string | null;
  cover_url: string | null;
  description: string | null;
  developer: string | null;
  publisher: string | null;
  release_date: string | null;
  genres: string[];
  /** HLTB 主线时长（分钟） */
  hltb_main_story: number | null;
  /** HLTB 主线+支线时长（分钟） */
  hltb_main_extra: number | null;
  /** HLTB 完美通关时长（分钟） */
  hltb_completionist: number | null;
  /** 我的评分（0-10 分制，null 表示未评分） */
  rating: number | null;
  /** 我的评价 */
  review: string | null;
  /**
   * 状态字段已停用（2026-10-28）：手账只记玩过的游戏，故四态分类从界面移除。
   * 后端与 DB 列仍在（迁移代价大于收益），新条目一律写 "completed"，前端不读不写。
   */
  status: string;
  added_at: string;
  updated_at: string | null;
  /**
   * 截图库定位：截图根目录下的子目录名（null = 自动推断）。
   * 手账自持该字段，游戏从游戏库删除后截图库照旧可用
   */
  screenshot_dir: string | null;
}

export interface ReviewFilter {
  search?: string;
  genre?: string;
  sort_by?: string;
  sort_order?: string;
}

export async function getReviews(filter?: ReviewFilter): Promise<Review[]> {
  return invoke("get_reviews", { filter });
}

export async function getReviewDetail(reviewId: string): Promise<Review | null> {
  return invoke("get_review_detail", { reviewId });
}

export async function addReview(name: string): Promise<Review> {
  return invoke("add_review", { name });
}

/**
 * 刷新手账条目：只拉 LLM 元数据（含命名与官方英文名）。
 * 封面自 2026-10-30 起不再自动拉取，改由「更换封面」的三个来源手动指定。
 */
export async function refreshReviewInfo(reviewId: string): Promise<Review> {
  return invoke("refresh_review_info", { reviewId });
}

export interface ReviewMetaInput {
  name?: string | null;
  /** 传空字符串表示清除英文名 */
  name_en?: string | null;
  description?: string | null;
  developer?: string | null;
  publisher?: string | null;
  release_date?: string | null;
  genres?: string[] | null;
  hltb_main_story?: number | null;
  hltb_main_extra?: number | null;
  hltb_completionist?: number | null;
}

export async function updateReviewMeta(reviewId: string, meta: ReviewMetaInput): Promise<Review> {
  return invoke("update_review_meta", { reviewId, meta });
}

export async function setReviewRating(reviewId: string, rating: number | null): Promise<Review> {
  return invoke("set_review_rating", { reviewId, rating });
}

export async function setReviewReview(reviewId: string, reviewText: string | null): Promise<Review> {
  return invoke("set_review_review", { reviewId, reviewText });
}

/** 手账「我的游玩时长」：按名匹配游戏库得来（含已删游戏历史），无历史的条目不在 map 中 */
export interface ReviewPlayTime {
  play_time_seconds: number;
  last_played: string | null;
}

/** 批量查全部手账条目的游玩时长映射（review_id → 时长） */
export async function getReviewPlayTimes(): Promise<Record<string, ReviewPlayTime>> {
  return invoke("get_review_play_times");
}

/** 指定手账的截图目录（截图根目录下的单层文件夹名；传 null 清除，回到自动推断） */
export async function setReviewScreenshotDir(reviewId: string, dir: string | null): Promise<Review> {
  return invoke("set_review_screenshot_dir", { reviewId, dir });
}

/** 删除手账条目。keepCover 默认 true：封面挪进 covers/archive 留档 */
export async function deleteReview(reviewId: string, keepCover = true): Promise<void> {
  return invoke("delete_review", { reviewId, keepCover });
}

export async function fetchReviewCoverOptions(reviewId: string): Promise<CoverOption[]> {
  return invoke("fetch_review_cover_options", { reviewId });
}

export async function setReviewCoverFromUrl(reviewId: string, url: string): Promise<void> {
  return invoke("set_review_cover_from_url", { reviewId, url });
}

/** 手动选择本地图片作为手账封面（只收进封面库，不动原文件） */
export async function setReviewCoverFromLocal(reviewId: string, coverPath: string): Promise<void> {
  return invoke("set_review_cover_from_local", { reviewId, coverPath });
}

/** 使用 Steam 官方封面（appid 先按名认领游戏库，认不到再查 Steam 商店搜索） */
export async function setReviewCoverFromSteam(reviewId: string): Promise<void> {
  return invoke("set_review_cover_from_steam", { reviewId });
}

/** 从游戏库导入到游戏手账 */
export async function importReviewFromGame(gameId: string): Promise<Review> {
  return invoke("import_review_from_game", { gameId });
}
