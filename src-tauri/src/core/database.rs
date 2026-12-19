use anyhow::Result;
use chrono::{Datelike, Timelike};
use rusqlite::{Connection, params};
use std::path::Path;
use crate::models::*;
use crate::utils::constants::{SESSION_MERGE_WINDOW_SECS, SESSION_MIN_DURATION_SECS};

/// 名字匹配的**唯一口径**：`name` 或 `name_en` 任一命中（?1 = 归一化前的名字）。
///
/// 墓碑认领、防误接闸门、按名认领游戏库必须共用这一份，不能各写一套 SQL：
/// 旧版 `count_games_by_name` 只比 `name`，而 `find_tombstone_for_reclaim`
/// 是 2×2 双字段，闸门可被绕过、把一个无关旧 id 接回来（2026-11-08 修）。
/// 空 `name_en` 不参与匹配，避免多条空串互相命中。
const NAME_MATCH_ANY: &str = "((LOWER(TRIM(name)) = LOWER(TRIM(?1))) \
     OR (name_en IS NOT NULL AND TRIM(name_en) <> '' \
         AND LOWER(TRIM(name_en)) = LOWER(TRIM(?1))))";

/// 将时区偏移（秒）格式化为 SQLite 的 strftime 修饰符
/// 支持非整小时时区（如 UTC+5:30 → "+5.5 hours"，UTC+5:45 → "+5.75 hours"）
fn format_offset_for_sqlite(offset_secs: i32) -> String {
    let offset_minutes = offset_secs / 60;
    // 符号由正负决定，后续用绝对值计算，避免 format 中出现双负号
    let sign = if offset_minutes >= 0 { "+" } else { "-" };
    let abs_minutes = offset_minutes.abs();
    let hours = abs_minutes as f64 / 60.0;
    // 避免浮点精度问题：如果能整除就显示整数
    if abs_minutes % 60 == 0 {
        format!("{}{} hours", sign, abs_minutes / 60)
    } else {
        format!("{}{} hours", sign, hours)
    }
}

/// LIKE 通配符转义：配合 `ESCAPE '\'` 使用，让搜索词中的 % _ \ 按字面匹配，
/// 防止用户输入 "%" 时变成全表通配
fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        if c == '\\' || c == '%' || c == '_' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// 已删除留档条目在成就统计里的伪状态（不是合法的 `games.status` 取值）。
/// 用途只有两个：① 让依赖状态的成就（P-07「通关者」等）不再对它结算；
/// ② 给前端一个可辨识的标记，成就页据此标注「已删除」。历史**已解锁**记录不受影响。
pub const GAME_STATUS_REMOVED: &str = "removed";

/// SQLite 数据库管理
pub struct Database {
    pub(crate) conn: Connection,
}

/// 「该日期属于哪个 ISO 周」的归并键（SQL 表达式）。
///
/// 取该 ISO 周的**周四**的日期作为键 —— 一周七天必得同一个键，跨年天然不错位，
/// 且只用到 `date` / `printf` / `strftime('%w')`，SQLite 3.8 起即支持（实测 bundled 是 3.45.0）。
///
/// **为什么不用 `strftime('%Y-%W')`（2026-10-06 修）**：`%W` 以周一为周首、`%Y` 是**日历年**，
/// 于是一个跨年的 ISO 周（如 2025-12-29 周一 ~ 2026-01-04 周日）会被拆成 `2025-52` 与 `2026-00`
/// 两个桶 —— 后果是 G-33 的「一周玩过几款不同游戏」被低估、G-37 的「一周七天都玩过」
/// 在那一周**永远不可能成立**。
///
/// **为什么不用 `strftime('%G-%V')`（ISO 周年的标准写法）**：那要 SQLite ≥ 3.46；
/// 低版本对未知格式符不会报错而是原样输出，会静默把所有行归进同一个桶 —— 比原 bug 更坏。
///
/// 推导：`%w` 是 0=周日…6=周六；`(x+6)%7` 得 0=周一…6=周日（距本周一的天数）；
/// 本周四即 `day + (3 - 距周一的天数)`。
const ISO_WEEK_KEY_SQL: &str =
    "date(day, printf('%+d days', 3 - ((CAST(strftime('%w', day) AS INTEGER) + 6) % 7)))";

impl Database {
    /// 创建新的数据库连接
    pub fn new(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        // 启用外键约束，确保 ON DELETE CASCADE 等规则生效
        conn.execute("PRAGMA foreign_keys = ON", [])?;
        let db = Self { conn };
        db.init_tables()?;
        Ok(db)
    }

    /// 初始化数据库表
    fn init_tables(&self) -> Result<()> {
        self.conn.execute_batch("
            CREATE TABLE IF NOT EXISTS games (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                -- 官方英文名（SteamGridDB 封面检索专用）：中文名的游戏靠它才能搜到图。
                -- NULL/空串 = 尚无英文别名，检索时退回 name（与旧库行为一致）。
                name_en TEXT,
                install_path TEXT,
                exe_path TEXT,
                exe_name TEXT,
                cover_local TEXT,
                cover_url TEXT,
                description TEXT,
                developer TEXT,
                publisher TEXT,
                release_date TEXT,
                genres TEXT DEFAULT '[]',
                play_time_seconds INTEGER DEFAULT 0,
                last_played TEXT,
                play_count INTEGER DEFAULT 0,
                is_favorite INTEGER DEFAULT 0,
                status TEXT DEFAULT 'unplayed',
                added_at TEXT NOT NULL,
                updated_at TEXT,
                -- 自定义启动参数（0.8.3）：本地游戏启动时原样追加到 exe 之后。
                -- NULL/空串 = 不带参数（与旧库升级前行为完全一致）。
                launch_args TEXT
            );

            -- 逐场游玩明细（近期回看用，12 个月滚动窗口；启动后延迟清理超期行）
            -- 刻意**不设**外键级联（0.7.7 起）：删除游戏只移除库内条目，逐场明细要留档，
            -- 与 play_stats_daily/hourly、成就、封面同一套「删除不删记录」语义。
            -- 旧库由 migrate_detach_session_fk 重建去掉级联。
            CREATE TABLE IF NOT EXISTS play_sessions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                game_id TEXT NOT NULL,
                start_time TEXT NOT NULL,
                end_time TEXT,
                duration_seconds INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS achievement_unlocks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                achievement_id TEXT NOT NULL,
                game_id TEXT NOT NULL DEFAULT '',
                unlocked_at TEXT NOT NULL,
                UNIQUE(achievement_id, game_id)
            );

            -- 手账条目表（与游戏库完全隔离的独立模块）
            CREATE TABLE IF NOT EXISTS reviews (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                name_en TEXT,
                cover_local TEXT,
                cover_url TEXT,
                description TEXT,
                developer TEXT,
                publisher TEXT,
                release_date TEXT,
                genres TEXT DEFAULT '[]',
                hltb_main_story INTEGER,
                hltb_main_extra INTEGER,
                hltb_completionist INTEGER,
                rating INTEGER,
                review TEXT,
                status TEXT DEFAULT 'completed',
                added_at TEXT NOT NULL,
                updated_at TEXT,
                screenshot_dir TEXT
            );

            -- 插入默认设置
            INSERT OR IGNORE INTO settings (key, value) VALUES ('theme', 'dark');
            INSERT OR IGNORE INTO settings (key, value) VALUES ('language', 'zh-CN');
            INSERT OR IGNORE INTO settings (key, value) VALUES ('auto_scan_on_start', 'true');
            INSERT OR IGNORE INTO settings (key, value) VALUES ('scan_depth', '3');
            INSERT OR IGNORE INTO settings (key, value) VALUES ('steamgriddb_api_key', '');

            -- 索引：提升查询性能
            CREATE INDEX IF NOT EXISTS idx_games_name ON games(name);
            CREATE INDEX IF NOT EXISTS idx_play_sessions_game_id ON play_sessions(game_id);
            CREATE INDEX IF NOT EXISTS idx_play_sessions_start_time ON play_sessions(start_time);
            CREATE INDEX IF NOT EXISTS idx_achievement_unlocks_game ON achievement_unlocks(game_id);
            CREATE INDEX IF NOT EXISTS idx_reviews_name ON reviews(name);
            CREATE INDEX IF NOT EXISTS idx_reviews_status ON reviews(status);

            -- 游戏墓碑表（2026-09-06）：删除游戏时留档，重装再入库时按 名字+exe文件名 认领并复用旧 id，
            -- 使 play_stats_daily/hourly 与 achievement_unlocks 中留存的孤儿历史自动续接。
            -- 只记认领所需的最小信息；路径刻意不存（换盘/挪目录也能接回）。
            CREATE TABLE IF NOT EXISTS game_tombstones (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                exe_name TEXT,
                deleted_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_game_tombstones_name ON game_tombstones(name);

            -- 封面索引表（2026-09-10）：封面从「裸路径字符串」升级为可查询的资产。
            -- rel_path 相对 covers 目录（含 thumb/ 与 archive/ 子目录）；sha256 为内容指纹，
            -- 多个主体引用同一张图时共享物理文件，删除按指纹计数决定是否真删文件。
            -- state: active 在库 / archived 已移除留档（删除条目不再删图）。
            CREATE TABLE IF NOT EXISTS covers (
                owner_kind TEXT NOT NULL,
                owner_id   TEXT NOT NULL,
                kind       TEXT NOT NULL,
                rel_path   TEXT NOT NULL,
                sha256     TEXT NOT NULL DEFAULT '',
                width      INTEGER NOT NULL DEFAULT 0,
                height     INTEGER NOT NULL DEFAULT 0,
                bytes      INTEGER NOT NULL DEFAULT 0,
                state      TEXT NOT NULL DEFAULT 'active',
                updated_at TEXT NOT NULL,
                PRIMARY KEY (owner_kind, owner_id, kind)
            );
            CREATE INDEX IF NOT EXISTS idx_covers_sha ON covers(sha256);
            CREATE INDEX IF NOT EXISTS idx_covers_rel ON covers(rel_path);
        ")?;

        // 迁移：为旧数据库添加 status 字段（必须在索引创建之前）
        self.migrate_add_status_column()?;

        // 迁移：为旧游戏库数据库添加英文名字段（SteamGridDB 封面检索用）
        self.migrate_add_game_name_en_column()?;

        // 迁移：为旧手账数据库添加英文名字段
        self.migrate_add_review_name_en_column()?;

        // 迁移：为旧墓碑表添加英文名字段（改名后重装仍能认领历史，2026-10-09）
        self.migrate_add_tombstone_name_en_column()?;

        // 迁移：为旧手账数据库添加截图目录字段（手账自持，不再依赖游戏库活条目）
        self.migrate_add_review_screenshot_dir_column()?;

        // 迁移：为旧数据库添加 HLTB 字段
        self.migrate_add_hltb_columns()?;

        // 迁移：为旧数据库添加 save_paths 字段
        self.migrate_add_save_paths_column()?;

        // 迁移：为旧数据库添加 exe_version 字段
        self.migrate_add_exe_version_column()?;

        // 迁移：为旧数据库添加 exe 文件元数据缓存字段
        self.migrate_add_exe_metadata_columns()?;

        // 迁移：为旧数据库添加来源平台字段（platform / platform_id）
        self.migrate_add_platform_columns()?;

        // 迁移：为旧数据库添加自定义启动参数字段（launch_args）
        self.migrate_add_launch_args_column()?;

        // 迁移：为旧数据库添加 abandoned_at 字段（弃坑重玩成就判定用）
        self.migrate_add_abandoned_at_column()?;

        // 迁移：拆掉 play_sessions 的外键级联（删除游戏不再连明细一起删）
        self.migrate_detach_session_fk()?;

        // 迁移：启用 WAL（读写并发，批量清理明细时不再阻塞前台查询）
        self.migrate_enable_wal()?;

        // 迁移：创建游玩时长预聚合表（日粒度 + 时段粒度）
        self.migrate_create_play_stats_tables()?;

        // 一次性迁移：历史明细按现行合并/丢弃规则重分级（仅执行一次）
        self.migrate_regrade_historical_sessions()?;

        // 一次性迁移：历史游戏类型归一化到规范表（消除「动作」/「Action」这类中英双份）
        self.migrate_normalize_genres()?;

        // 一次性迁移：手账纯英文名补 name_en（0.7.0~0.7.2 期间导入的条目 name_en 为空）
        self.migrate_backfill_review_name_en()?;

        // 一次性迁移：手账截图目录回填（凭活条目/墓碑 exe 或名称唯一命中截图根目录下的同名子目录）
        self.migrate_backfill_review_screenshot_dir()?;

        // 回填：首次建表后从明细全量重算预聚合（表非空则跳过）
        self.rebuild_play_stats_if_empty()?;
        self.conn.execute_batch("
            CREATE TABLE IF NOT EXISTS play_baseline(game_id TEXT PRIMARY KEY,total_seconds INTEGER NOT NULL, session_count INTEGER NOT NULL,last_end TEXT);
            CREATE VIEW IF NOT EXISTS play_history AS
              SELECT game_id,total_seconds,session_count,last_end FROM play_stats_daily
              UNION ALL SELECT game_id,total_seconds,session_count,last_end FROM play_baseline;
            CREATE TABLE IF NOT EXISTS session_parts(id INTEGER NOT NULL, start TEXT NOT NULL, seconds INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS session_parts_id ON session_parts(id);
            CREATE TABLE IF NOT EXISTS session_notes(id INTEGER PRIMARY KEY,note TEXT NOT NULL,source TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS shot_notes(path TEXT PRIMARY KEY,note TEXT NOT NULL,favorite INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS milestones(id INTEGER PRIMARY KEY, game_id TEXT, title TEXT, at TEXT);
            CREATE TRIGGER IF NOT EXISTS remember_completion AFTER UPDATE OF status ON games
              WHEN new.status='completed' AND old.status IS NOT new.status
              BEGIN INSERT INTO milestones(game_id,title,at) VALUES(new.id,new.name,strftime('%Y-%m-%dT%H:%M:%fZ','now')); END;
        ")?;
        // 依赖「列迁移之后」才能创建的索引统一放这里（建表 batch 里不能引用
        // name_en —— 旧库在那个时点还没有这一列）。
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_games_status ON games(status);
             -- find_game_by_any_name / count_games_by_name 用 LOWER(TRIM(...)) 做等值匹配，
             -- 普通的 idx_games_name 对函数表达式无效，只能全表扫描。
             -- 表达式索引让「按名认领游戏库 / 墓碑」走索引（SQLite 3.9+，bundled 3.45）。
             CREATE INDEX IF NOT EXISTS idx_games_name_norm ON games(LOWER(TRIM(name)));
             CREATE INDEX IF NOT EXISTS idx_games_name_en_norm ON games(LOWER(TRIM(name_en)));"
        )?;

        Ok(())
    }

    /// 一次性迁移：把 games / reviews 两表的历史类型写法归一化到规范表。
    ///
    /// 起因：LLM 输出不稳定，同一类型在库里同时存在中文与英文两种写法（动作 / Action、
    /// 开放世界 / Open World），导致筛选下拉重复项、类型统计被摊薄。
    ///
    /// 策略：命中规范表或别名表→替换为规范名；未收录的陌生类型**原样保留**（去重但不丢弃），
    /// 避免静默吞掉用户已录入的信息。迁移一次即打标记，后续不再执行。
    fn migrate_normalize_genres(&self) -> Result<()> {
        const FLAG_KEY: &str = "genre_normalize_v1_done";
        if self.get_setting(FLAG_KEY)?.is_some() {
            return Ok(());
        }

        let mut changed = 0usize;
        let mut unknown: std::collections::HashSet<String> = std::collections::HashSet::new();

        // 整体包事务：中途失败则整批回滚、标志位不落库，下次启动重跑（归一化幂等）。
        // 注意 get_setting/set_setting 用的是 self.conn，不能与这里的写事务同开，
        // 故标志位在事务提交后再写。
        let tx = self.conn.unchecked_transaction()?;

        // 表名是代码内硬编码的常量，不来自用户输入，无注入风险
        for table in ["games", "reviews"] {
            let mut stmt = tx.prepare(&format!("SELECT id, genres FROM {}", table))?;
            // genres 用 Option 接：列理论上 NOT NULL，但旧库/异常写入可能出现 NULL，
            // 直接按 String 取会让整条迁移报错，进而拖垮启动。
            let rows: Vec<(String, Option<String>)> = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);

            for (id, genres_str) in rows {
                let raw = match genres_str {
                    Some(s) => s,
                    None => continue,
                };
                let old: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
                if old.is_empty() {
                    continue;
                }
                let new = crate::core::genres::normalize_genres(&old);
                if new == old {
                    continue;
                }
                // 记录未能归入规范表的类型，便于后续补表
                for g in &new {
                    if !crate::core::genres::CANONICAL_GENRES.contains(&g.as_str()) {
                        unknown.insert(g.clone());
                    }
                }
                let new_str = serde_json::to_string(&new)?;
                tx.execute(
                    &format!("UPDATE {} SET genres = ?1 WHERE id = ?2", table),
                    params![new_str, id],
                )?;
                changed += 1;
            }
        }

        tx.commit()?;

        if !unknown.is_empty() {
            let mut list: Vec<String> = unknown.into_iter().collect();
            list.sort();
            tracing::warn!(
                "类型归一化：以下类型未收录进规范表，已原样保留（如需收敛请补 core/genres.rs）: {}",
                list.join("、")
            );
        }
        self.set_setting(FLAG_KEY, "1")?;
        tracing::info!("游戏类型归一化迁移完成，共更新 {} 条记录", changed);
        Ok(())
    }

    /// 一次性迁移：手账纯英文名补 name_en（2026-09-06，0.7.3 修复的存量补齐）。
    ///
    /// 背景：0.7.0 引入「英文名桥接」时，从游戏库导入 / 手动添加 / LLM 改名的纯英文名
    /// 条目（如 "Mafia: The Old Country"）原样存进了 name，name_en 始终为空 ——
    /// 详情页英文名框空着、中英双搜索缺一侧索引。commands/reviews.rs 的
    /// normalize_review_name 只修新增路径，这里把历史数据一次性补齐。
    ///
    /// 规则（与 normalize_review_name 口径一致）：name 为纯 ASCII 且 name_en 为空/空白 → name_en = name。
    /// 幂等：命中条件天然幂等，仍以 FLAG 键防重复扫描。
    fn migrate_backfill_review_name_en(&self) -> Result<()> {
        const FLAG_KEY: &str = "review_name_en_backfill_v1_done";
        if self.get_setting(FLAG_KEY)?.is_some() {
            return Ok(());
        }

        let mut changed = 0usize;
        {
            let tx = self.conn.unchecked_transaction()?;
            // name_en 空串/纯空白也视为「未填」；NULL 由 Option 承接
            let rows: Vec<(String, String, Option<String>)> = tx
                .prepare("SELECT id, name, name_en FROM reviews")?
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            for (id, name, name_en) in rows {
                let trimmed = name.trim();
                if trimmed.is_empty() || !trimmed.is_ascii() {
                    continue;
                }
                let filled = name_en.as_deref().is_none_or(|v| v.trim().is_empty());
                if !filled {
                    continue;
                }
                tx.execute(
                    "UPDATE reviews SET name_en = ?1 WHERE id = ?2",
                    params![trimmed, id],
                )?;
                changed += 1;
            }
            tx.commit()?;
        }

        self.set_setting(FLAG_KEY, "1")?;
        tracing::info!("手账英文名回填迁移完成，共补 {} 条", changed);
        Ok(())
    }

    /// 一次性迁移：手账截图目录回填（2026-09-12）。
    ///
    /// 背景：手账本不存 exe，早先靠「同名游戏」从游戏库借 exe_name 定位截图目录 —— 游戏一旦
    /// 从游戏库删除（只留墓碑，如 Mafia: The Old Country），手账的截图库就整块失效。现在手账
    /// 自持 `screenshot_dir`，这里把存量一次性映射过来，此后删不删游戏都与手账无关。
    ///
    /// 推断顺序（命中项还必须**目录存在且有图**才落库，避免钉死一个空目录）：
    /// 1. 同名活条目 exe_name → 目录名取 `process_stem`；
    /// 2. 同名墓碑 exe_name → 同上（这条正是 Mafia 的救星）；
    /// 3. `name_en` / `name` 归一化键与截图根目录子目录名**唯一**相等。
    ///
    /// 三条都不中则留空——不猜，交给前端手动指定。已有值不覆盖；FLAG 键防重复扫描。
    fn migrate_backfill_review_screenshot_dir(&self) -> Result<()> {
        const FLAG_KEY: &str = "review_screenshot_dir_backfill_v1_done";
        if self.get_setting(FLAG_KEY)?.is_some() {
            return Ok(());
        }

        // 截图根目录不可用（设置缺失 / 盘未挂载）时**不打 FLAG**，留待下次启动重试
        let Some(root) = self.screenshot_root_dir() else {
            tracing::warn!("手账截图目录回填跳过：无法解析截图根目录");
            return Ok(());
        };
        let subdirs = crate::core::screenshot::list_image_subdirs(&root);
        if subdirs.is_empty() {
            tracing::warn!("手账截图目录回填跳过：{} 下没有含图片的子目录", root.display());
            return Ok(());
        }

        let filled = self.backfill_review_screenshot_dirs(&subdirs)?;

        self.set_setting(FLAG_KEY, "1")?;
        tracing::info!("手账截图目录回填迁移完成，共补 {} 条", filled.len());
        for (name, dir, reason) in &filled {
            tracing::info!("  手账《{}》→ 截图目录 '{}'（依据：{}）", name, dir, reason);
        }
        Ok(())
    }

    /// 回填核心（不含 FLAG 判定，便于测试直调）：为 `screenshot_dir` 为空的条目推断目录并落库。
    /// 返回 (手账名, 目录名, 依据) 列表。
    fn backfill_review_screenshot_dirs(
        &self,
        subdirs: &[(String, usize)],
    ) -> Result<Vec<(String, String, String)>> {
        // 只读推断（收集完再开事务写，避免事务里做文件系统与多表查询）
        let pending: Vec<(String, String, String, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, name_en FROM reviews
                 WHERE screenshot_dir IS NULL OR TRIM(screenshot_dir) = ''",
            )?;
            let rows: Vec<(String, String, Option<String>)> = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            rows.into_iter()
                .filter_map(|(id, name, name_en)| {
                    self.infer_screenshot_dir(&name, name_en.as_deref(), subdirs)
                        .map(|(dir, reason)| (id, name, dir, reason))
                })
                .collect()
        };

        if !pending.is_empty() {
            let tx = self.conn.unchecked_transaction()?;
            for (id, _name, dir, _reason) in &pending {
                tx.execute(
                    "UPDATE reviews SET screenshot_dir = ?1 WHERE id = ?2",
                    params![dir, id],
                )?;
            }
            tx.commit()?;
        }

        Ok(pending
            .into_iter()
            .map(|(_id, name, dir, reason)| (name, dir, reason))
            .collect())
    }

    /// 为单条手账推断截图子目录名，返回 (目录名, 依据说明)。
    ///
    /// 候选目录须**确实存在且含图片**；第 3 步的归一化匹配要求唯一命中，防止
    /// 「Mafia The Old Country / MafiaTheOldCountry」这类同键多的目录被误选。
    fn infer_screenshot_dir(
        &self,
        name: &str,
        name_en: Option<&str>,
        subdirs: &[(String, usize)],
    ) -> Option<(String, String)> {
        let existing = |dir: &str| {
            subdirs
                .iter()
                .find(|(n, count)| n.eq_ignore_ascii_case(dir) && *count > 0)
                .map(|(n, count)| (n.clone(), *count))
        };

        // 1) 同名活条目借 exe
        if let Ok(Some(game)) = self.find_game_by_name(name) {
            if let Some(exe) = game.exe_name.as_deref() {
                let stem = crate::core::screenshot::process_stem(exe);
                if let Some((dir, count)) = existing(&stem) {
                    return Some((
                        dir,
                        format!("游戏库同名条目 exe={}（{} 张）", exe, count),
                    ));
                }
            }
        }

        // 2) 同名墓碑借 exe —— 游戏已从游戏库移除但留档的情形
        if let Ok(Some(exe)) = self.find_tombstone_exe_by_name(name) {
            let stem = crate::core::screenshot::process_stem(&exe);
            if let Some((dir, count)) = existing(&stem) {
                return Some((dir, format!("游戏库墓碑 exe={}（{} 张）", exe, count)));
            }
        }

        // 3) 名称归一化唯一命中
        for cand in [name_en, Some(name)].into_iter().flatten() {
            let key = crate::core::screenshot::match_key(cand);
            if key.is_empty() {
                continue;
            }
            let hits: Vec<(&String, usize)> = subdirs
                .iter()
                .filter(|(n, count)| *count > 0 && crate::core::screenshot::match_key(n) == key)
                .map(|(n, count)| (n, *count))
                .collect();
            if hits.len() == 1 {
                return Some((
                    hits[0].0.clone(),
                    format!("名称唯一匹配 '{}'（{} 张）", cand, hits[0].1),
                ));
            }
        }

        None
    }

    /// 截图根目录（设置项经环境变量展开）；未配置或为空返回 None
    ///
    /// 与运行期解析（commands/screenshots.rs）走同一口径：经 `Settings::load_from_db`
    /// 读取，设置键缺失时回落到默认目录——否则从未在设置页保存过的用户其
    /// `screenshot_dir` 键根本不存在，回填迁移会永远判定"根目录不可用"而空转。
    fn screenshot_root_dir(&self) -> Option<std::path::PathBuf> {
        let settings = crate::models::settings::Settings::load_from_db(self).ok()?;
        let raw = settings.screenshot_dir.trim();
        if raw.is_empty() {
            return None;
        }
        Some(std::path::PathBuf::from(crate::utils::path::expand_env_vars(raw)))
    }

    /// 迁移：添加 status 字段到旧数据库
    fn migrate_add_status_column(&self) -> Result<()> {
        if !self.has_column("games", "status")? {
            tracing::info!("status 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN status TEXT DEFAULT 'unplayed'"
            , [])?;
            self.conn.execute(
                "CREATE INDEX IF NOT EXISTS idx_games_status ON games(status)"
            , [])?;
            tracing::info!("已添加 status 字段到 games 表");
        }

        Ok(())
    }

    // ==================== 辅助函数 ====================

    /// 迁移：为旧数据库的 games 表添加 name_en（官方英文名）字段（2026-10-03）
    ///
    /// 背景：SteamGridDB 只收录官方英文名，中文名（「全面战争：三国」）实测 0 命中，
    /// 文件夹名兜底（`TotalWarTHREEKINGDOMS`）同样是 0 命中 —— 游戏库封面链路此前
    /// 完全没有英文名机制（手账 0.7.3 已具备，见 migrate_add_review_name_en_column）。
    fn migrate_add_game_name_en_column(&self) -> Result<()> {
        if !self.has_column("games", "name_en")? {
            tracing::info!("games.name_en 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN name_en TEXT",
                [],
            )?;
            tracing::info!("已添加 name_en 字段到 games 表");
        }
        Ok(())
    }

    /// 迁移：为旧数据库的 game_tombstones 表添加 name_en 字段（2026-10-09）
    ///
    /// 背景：墓碑认领此前只认 `name`，而 `name` 是**可被改写**的展示名（LLM 刷新会写、
    /// 用户可就地编辑）。一旦条目名字从英文原名（God of War）变成中文名（战神），
    /// 下次「删除 → 重装」时新导入的英文原名就再也匹配不上墓碑里的中文名，
    /// 留档的 play_stats_daily / achievement_unlocks 全部认领失败 —— 而"删了重装接回历史"
    /// 正是墓碑机制存在的唯一理由。让墓碑同时记住官方英文名，认领时 name / name_en 任一命中
    /// 即可，改名就不再有断链风险。
    fn migrate_add_tombstone_name_en_column(&self) -> Result<()> {
        if !self.has_column("game_tombstones", "name_en")? {
            tracing::info!("game_tombstones.name_en 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE game_tombstones ADD COLUMN name_en TEXT",
                [],
            )?;
            tracing::info!("已添加 name_en 字段到 game_tombstones 表");
        }
        Ok(())
    }

    /// 迁移：为旧数据库的 reviews 表添加 name_en（官方英文名）字段
    fn migrate_add_review_name_en_column(&self) -> Result<()> {
        if !self.has_column("reviews", "name_en")? {
            tracing::info!("reviews.name_en 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE reviews ADD COLUMN name_en TEXT",
                [],
            )?;
            tracing::info!("已添加 name_en 字段到 reviews 表");
        }
        Ok(())
    }

    /// 迁移：为旧数据库的 reviews 表添加 screenshot_dir（截图目录名）字段（2026-09-12）
    fn migrate_add_review_screenshot_dir_column(&self) -> Result<()> {
        if !self.has_column("reviews", "screenshot_dir")? {
            tracing::info!("reviews.screenshot_dir 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE reviews ADD COLUMN screenshot_dir TEXT",
                [],
            )?;
            tracing::info!("已添加 screenshot_dir 字段到 reviews 表");
        }
        Ok(())
    }

    /// 检查表中是否存在指定列
    /// 注意：PRAGMA 不支持参数化查询，table/column 参数必须为内部硬编码值，不可来自用户输入
    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        debug_assert!(table.chars().all(|c| c.is_alphanumeric() || c == '_'),
            "table name must be alphanumeric: {}", table);
        debug_assert!(column.chars().all(|c| c.is_alphanumeric() || c == '_'),
            "column name must be alphanumeric: {}", column);
        let mut stmt = self.conn.prepare(&format!("PRAGMA table_info({})", table))?;
        let columns = stmt.query_map([], |row| {
            row.get::<_, String>(1)
        })?;

        for col in columns {
            let Ok(name) = col else { continue; };
            if name == column {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 从数据库行构建 Game 对象
    fn row_to_game(row: &rusqlite::Row) -> rusqlite::Result<Game> {
        // 列顺序必须与 GAME_COLUMNS 完全一致：
        // 0:id 1:name 2:install_path 3:exe_path 4:exe_name 5:exe_version
        // 6:cover_local 7:cover_url 8:description 9:developer 10:publisher
        // 11:release_date 12:genres 13:play_time_seconds 14:last_played
        // 15:play_count 16:is_favorite 17:status 18:added_at 19:updated_at
        // 20:hltb_main_story 21:hltb_main_extra 22:hltb_completionist 23:save_paths
        // 24:exe_modified_at 25:exe_file_size 26:platform 27:platform_id
        // 28:launch_args 29:name_en
        let genres_str: String = row.get(12)?;
        let genres: Vec<String> = serde_json::from_str(&genres_str).unwrap_or_default();

        Ok(Game {
            id: row.get(0)?,
            name: row.get(1)?,
            install_path: row.get(2)?,
            exe_path: row.get(3)?,
            exe_name: row.get(4)?,
            exe_version: row.get(5)?,
            cover_local: row.get(6)?,
            cover_url: row.get(7)?,
            description: row.get(8)?,
            developer: row.get(9)?,
            publisher: row.get(10)?,
            release_date: row.get(11)?,
            genres,
            play_time_seconds: row.get::<_, i64>(13).unwrap_or(0).max(0) as u64,
            last_played: row.get(14)?,
            play_count: row.get::<_, i64>(15).unwrap_or(0).max(0) as u32,
            is_favorite: row.get::<_, i64>(16).unwrap_or(0) != 0,
            status: row.get(17).unwrap_or_else(|_| "unplayed".to_string()),
            added_at: row.get(18)?,
            updated_at: row.get(19)?,
            hltb_main_story: row.get::<_, Option<i64>>(20)?.map(|v| v.max(0) as u32),
            hltb_main_extra: row.get::<_, Option<i64>>(21)?.map(|v| v.max(0) as u32),
            hltb_completionist: row.get::<_, Option<i64>>(22)?.map(|v| v.max(0) as u32),
            save_paths: {
                let paths_str: Option<String> = row.get(23)?;
                paths_str
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default()
            },
            exe_modified_at: row.get(24)?,
            exe_file_size: row.get(25)?,
            // 兜底 "local"：理论上迁移保证列存在，防御性保留
            platform: row.get(26).unwrap_or_else(|_| "local".to_string()),
            platform_id: row.get(27)?,
            // 空串按 None 归一：前端清空输入框与「从未填过」在启动侧是同一语义，
            // 在此处收敛，免得下游每处都判一次
            launch_args: row
                .get::<_, Option<String>>(28)?
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            // 空串按 None 归一：与手账 name_en 同款口径 ——「未填」只有一个表示法
            name_en: row
                .get::<_, Option<String>>(29)?
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        })
    }

    const GAME_COLUMNS: &'static str = "
        id, name, install_path, exe_path, exe_name, exe_version,
        cover_local, cover_url, description, developer, publisher, release_date,
        genres, play_time_seconds, last_played, play_count,
        is_favorite, status, added_at, updated_at,
        hltb_main_story, hltb_main_extra, hltb_completionist,
        save_paths, exe_modified_at, exe_file_size,
        platform, platform_id, launch_args, name_en
    ";

    // ==================== 游戏 CRUD ====================

    /// 插入或更新游戏
    pub fn upsert_game(&self, game: &Game) -> Result<()> {
        self.conn.execute(
            "INSERT INTO games (
                id, name, install_path, exe_path, exe_name, exe_version,
                cover_local, cover_url, description, developer, publisher, release_date,
                genres, play_time_seconds, last_played, play_count,
                is_favorite, status, added_at, updated_at,
                hltb_main_story, hltb_main_extra, hltb_completionist,
                save_paths, exe_modified_at, exe_file_size,
                platform, platform_id, launch_args, name_en
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30
            )
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                install_path = excluded.install_path,
                exe_path = excluded.exe_path,
                exe_name = excluded.exe_name,
                exe_version = excluded.exe_version,
                cover_local = COALESCE(excluded.cover_local, games.cover_local),
                cover_url = COALESCE(excluded.cover_url, games.cover_url),
                description = COALESCE(excluded.description, games.description),
                developer = COALESCE(excluded.developer, games.developer),
                publisher = COALESCE(excluded.publisher, games.publisher),
                release_date = COALESCE(excluded.release_date, games.release_date),
                genres = excluded.genres,
                play_time_seconds = games.play_time_seconds,
                last_played = games.last_played,
                play_count = games.play_count,
                is_favorite = excluded.is_favorite,
                status = excluded.status,
                updated_at = excluded.updated_at,
                hltb_main_story = COALESCE(excluded.hltb_main_story, games.hltb_main_story),
                hltb_main_extra = COALESCE(excluded.hltb_main_extra, games.hltb_main_extra),
                hltb_completionist = COALESCE(excluded.hltb_completionist, games.hltb_completionist),
                save_paths = excluded.save_paths,
                exe_modified_at = excluded.exe_modified_at,
                exe_file_size = excluded.exe_file_size,
                platform = excluded.platform,
                platform_id = excluded.platform_id,
                -- 与 cover/description 同一口径：excluded 为 NULL 时保留库里已有的参数。
                -- 平台扫描重导入入口流（exe_path 覆盖式）不会抹掉手填的启动参数；
                -- 用户主动清空走 update_game，不受此影响。
                launch_args = COALESCE(excluded.launch_args, games.launch_args),
                name_en = COALESCE(excluded.name_en, games.name_en)
            ",
            params![
                game.id,
                game.name,
                game.install_path,
                game.exe_path,
                game.exe_name,
                game.exe_version,
                game.cover_local,
                game.cover_url,
                game.description,
                game.developer,
                game.publisher,
                game.release_date,
                serde_json::to_string(&game.genres)?,
                game.play_time_seconds as i64,
                game.last_played,
                game.play_count as i64,
                game.is_favorite as i64,
                game.status,
                game.added_at,
                game.updated_at,
                game.hltb_main_story.map(|v| v as i64),
                game.hltb_main_extra.map(|v| v as i64),
                game.hltb_completionist.map(|v| v as i64),
                serde_json::to_string(&game.save_paths)?,
                game.exe_modified_at,
                game.exe_file_size,
                game.platform,
                game.platform_id,
                game.launch_args,
                game.name_en,
            ],
        )?;
        Ok(())
    }

    /// 获取所有游戏（只负责排序，筛选在前端 `lib/gameFilter.ts` 完成）
    ///
    /// 排序字段走**白名单**而非直接拼 `filter.sort_by`：一旦允许透传，
    /// 就是一个 SQL 注入面（`ORDER BY` 不能参数化）。
    pub fn get_games(&self, filter: &GameFilter) -> Result<Vec<Game>> {
        let sort_column = match filter.sort_by.as_str() {
            "name" => "name",
            "last_played" => "last_played",
            "play_time" => "play_time_seconds",
            "added_at" => "added_at",
            _ => "last_played",
        };
        let sort_order = match filter.sort_order.as_str() {
            "asc" => "ASC",
            _ => "DESC",
        };

        let sql = format!(
            "SELECT {} FROM games ORDER BY {} {}",
            Self::GAME_COLUMNS,
            sort_column,
            sort_order
        );

        let mut stmt = self.conn.prepare(&sql)?;
        let games = stmt
            .query_map([], Self::row_to_game)?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(games)
    }

    /// 根据 ID 获取游戏
    pub fn get_game_by_id(&self, id: &str) -> Result<Option<Game>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM games WHERE id = ?1",
            Self::GAME_COLUMNS
        ))?;

        let mut games = stmt.query_map(params![id], Self::row_to_game)?;

        match games.next() {
            Some(Ok(game)) => Ok(Some(game)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// 根据名称查找游戏（手账截图目录定位用：手账条目无 exe_name，按同名游戏借）
    pub fn find_game_by_name(&self, name: &str) -> Result<Option<Game>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM games WHERE name = ?1",
            Self::GAME_COLUMNS
        ))?;

        let mut games = stmt.query_map(params![name], Self::row_to_game)?;

        match games.next() {
            Some(Ok(game)) => Ok(Some(game)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// 按一组名字反查游戏库条目（手账「Steam 官方封面」认领 appid 用）。
    ///
    /// 逐个 key 依次查、命中即返回；比对口径与 `find_review_id_by_game_name` 对称 ——
    /// 传入名只要对上 `games.name` 或 `games.name_en` 任一即算同一款游戏（trim + 小写）。
    /// 空 key 一律跳过：已删游戏的孤儿历史名字可能被还原成空串，
    /// 绝不能让空串"命中"任意库里条目（同 `pick_play_time` 那条防线）。
    pub fn find_game_by_any_name(&self, names: &[String]) -> Result<Option<Game>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM games
             WHERE LOWER(TRIM(name)) = ?1
                OR (name_en IS NOT NULL AND TRIM(name_en) <> ''
                    AND LOWER(TRIM(name_en)) = ?1)
             LIMIT 1",
            Self::GAME_COLUMNS
        ))?;

        for raw in names {
            let key = raw.trim().to_lowercase();
            if key.is_empty() {
                continue;
            }
            let mut rows = stmt.query_map(params![key], Self::row_to_game)?;
            match rows.next() {
                Some(Ok(game)) => return Ok(Some(game)),
                Some(Err(e)) => return Err(e.into()),
                None => continue,
            }
        }
        Ok(None)
    }

    /// 删除游戏
    pub fn delete_game(&self, id: &str) -> Result<()> {
        // 旧 JSON 只有总数。删除游戏前留住账外差额，避免虚构日期。
        self.with_transaction(|| {
            self.conn.execute("INSERT OR REPLACE INTO play_baseline
              SELECT g.id, MAX(0,g.play_time_seconds-COALESCE(d.secs,0)), MAX(0,g.play_count-COALESCE(d.n,0)),g.last_played
              FROM games g LEFT JOIN (SELECT game_id,SUM(total_seconds) secs,SUM(session_count) n FROM play_stats_daily WHERE game_id=?1 GROUP BY game_id) d ON d.game_id=g.id
              WHERE g.id=?1 AND (g.play_time_seconds>COALESCE(d.secs,0) OR g.play_count>COALESCE(d.n,0))",params![id])?;
            self.conn.execute("DELETE FROM games WHERE id = ?1", params![id])?;
            Ok(())
        })?;
        Ok(())
    }

    // ==================== 游戏墓碑（删除留档，重装按名字认领续接历史） ====================

    /// 删除游戏时写墓碑：记录被删条目的旧 id 与识别键（名字 + 英文原名 + exe 文件名）。
    /// 历史统计 play_stats_daily/hourly 与成就本就删而留档，靠墓碑记住的旧 id 才能在新条目入库时认领回来。
    ///
    /// `name_en` 是**官方英文原名**（2026-10-09 补）：`name` 是展示名、会被 LLM 刷新或就地编辑
    /// 改写成中文（God of War → 战神），而重装导入的物品名通常是英文原名 —— 只认 `name` 会断链。
    pub fn insert_tombstone(
        &self,
        id: &str,
        name: &str,
        name_en: Option<&str>,
        exe_name: Option<&str>,
        deleted_at: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO game_tombstones (id, name, name_en, exe_name, deleted_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, name, name_en, exe_name, deleted_at],
        )?;
        Ok(())
    }

    /// 列出全部墓碑（id, name）——存量封面迁移时给已移除条目回挂图片用
    pub fn all_tombstones(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM game_tombstones ORDER BY deleted_at DESC")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 按识别键找可认领的墓碑（大小写/首尾空格不敏感），返回旧 id；命中多条取最近删除的一条。
    ///
    /// - `Some(exe_name)`：名字 + exe 文件名双键匹配，避免「同名不同游戏」误接历史；
    /// - `None`（名字兜底）：只比名字、**不限 exe 名**——覆盖换安装程序重装（Steam 版删了
    ///   装 GOG 版）、原条目未记 exe 等双键对不上的场景。
    ///   （2026-09-12 修订：此前 SQL 附加 `exe_name IS NULL`，使"换了 exe 名重装"根本领不回
    ///   历史，与本函数承诺相反；现由命令层以前置条件"库中已无同名活条目"防误接。）
    ///
    /// **名字键同时比 `name` 与 `name_en`**（2026-10-09）：`name` 是可被 LLM 刷新/就地编辑
    /// 改写的展示名，改中文后二次重装时新条目带的是英文原名，只比 `name` 会断链。
    ///
    /// 不存路径，换盘/挪目录重装照样命中。
    pub fn find_tombstone_for_reclaim(
        &self,
        name: &str,
        exe_name: Option<&str>,
    ) -> Result<Option<String>> {
        // ?1 = 待认领的名字；与防误接闸门共用模块级 NAME_MATCH_ANY
        let result = if let Some(exe) = exe_name {
            self.conn.query_row(
                &format!(
                    "SELECT id FROM game_tombstones
                     WHERE {NAME_MATCH_ANY}
                       AND LOWER(TRIM(exe_name)) = LOWER(TRIM(?2))
                     ORDER BY deleted_at DESC LIMIT 1"
                ),
                params![name, exe],
                |r| r.get::<_, String>(0),
            )
        } else {
            self.conn.query_row(
                &format!(
                    "SELECT id FROM game_tombstones
                     WHERE {NAME_MATCH_ANY}
                     ORDER BY deleted_at DESC LIMIT 1"
                ),
                params![name],
                |r| r.get::<_, String>(0),
            )
        };
        match result {
            Ok(id) => Ok(Some(id)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 按名字取墓碑里留档的 exe 文件名（大小写/首尾空格不敏感），命中多条取最近删除的一条。
    ///
    /// 用途与认领不同：这里只是**借 exe 名定位截图目录**（手账的截图库在游戏被删除后仍要可用）。
    /// 缺失或墓碑里 exe 为空都返回 None，由调用方决定退回自动推断。
    ///
    /// 与认领同款：名字键同时比 `name` 与 `name_en`（2026-10-09），改名后仍能借到 exe 名。
    pub fn find_tombstone_exe_by_name(&self, name: &str) -> Result<Option<String>> {
        let result = self.conn.query_row(
            "SELECT exe_name FROM game_tombstones
             WHERE ((LOWER(TRIM(name)) = LOWER(TRIM(?1)))
                OR (name_en IS NOT NULL AND TRIM(name_en) <> ''
                    AND LOWER(TRIM(name_en)) = LOWER(TRIM(?1))))
               AND exe_name IS NOT NULL AND TRIM(exe_name) <> ''
             ORDER BY deleted_at DESC LIMIT 1",
            params![name],
            |r| r.get::<_, String>(0),
        );
        match result {
            Ok(exe) => Ok(Some(exe)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 统计同名游戏数量（名字兜底认领的防误接判定：库中已无同名活条目才允许按名认领）
    pub fn count_games_by_name(&self, name: &str) -> Result<u32> {
        // 【2026-11-08】与墓碑认领同口径：name / name_en 任一命中都算「库中已有」。
        // 旧版只比 name，活条目 A(name=中文, name_en=英文) 遇上新导入条目
        // B(name=该英文名) 时闸门返回 0，放行按名兜底认领一个可能无关的旧 id。
        let n: i64 = self.conn.query_row(
            &format!("SELECT COUNT(*) FROM games WHERE {NAME_MATCH_ANY}"),
            params![name],
            |r| r.get(0),
        )?;
        Ok(n as u32)
    }

    /// 认领成功后清除墓碑
    pub fn remove_tombstone(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM game_tombstones WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 认领续接后，从预聚合表回填累计时长/游玩次数/上次游玩。
    /// 历史数据删而留档在 play_stats_daily，新条目以旧 id 入库后 SUM 回来，
    /// 卡片上的累计数字才完整回归（热力图/成就本就按 game_id 关联，无需处理）。
    /// last_end 与 games.last_played 同为 RFC3339（源自会话 end_time），可安全回填。
    pub fn reclaim_game_totals(&self, game_id: &str) -> Result<()> {
        let (seconds, count, last_end): (i64, i64, Option<String>) = self.conn.query_row(
            "SELECT COALESCE(SUM(total_seconds), 0),
                    COALESCE(SUM(session_count), 0),
                    MAX(last_end)
             FROM play_history WHERE game_id = ?1",
            params![game_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        self.conn.execute(
            "UPDATE games SET play_time_seconds = ?1, play_count = ?2,
                    last_played = COALESCE(?3, last_played)
             WHERE id = ?4",
            params![seconds.max(0) as u64, count.max(0) as u32, last_end, game_id],
        )?;
        Ok(())
    }

    // ==================== 封面索引（covers 表） ====================
    //
    // 封面文件的权威索引：谁在引用哪张图、图在哪、内容指纹是什么。
    // 文件本身仍放在 covers 目录（asset 协议磁盘直读），本表只管"账"。

    fn row_to_cover(row: &rusqlite::Row) -> rusqlite::Result<CoverIndexRow> {
        Ok(CoverIndexRow {
            owner_kind: row.get(0)?,
            owner_id: row.get(1)?,
            kind: row.get(2)?,
            rel_path: row.get(3)?,
            sha256: row.get(4)?,
            width: row.get::<_, i64>(5).unwrap_or(0).max(0) as u32,
            height: row.get::<_, i64>(6).unwrap_or(0).max(0) as u32,
            bytes: row.get::<_, i64>(7).unwrap_or(0).max(0) as u64,
            state: row.get(8)?,
            updated_at: row.get(9)?,
        })
    }

    const COVER_COLUMNS: &'static str =
        "owner_kind, owner_id, kind, rel_path, sha256, width, height, bytes, state, updated_at";

    /// 读某主体的封面索引行（main + thumb）
    pub fn cover_rows(&self, owner_kind: &str, owner_id: &str) -> Result<Vec<CoverIndexRow>> {
        let sql = format!(
            "SELECT {} FROM covers WHERE owner_kind = ?1 AND owner_id = ?2 ORDER BY kind",
            Self::COVER_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![owner_kind, owner_id], Self::row_to_cover)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 全量索引行（启动迁移与前端全量取图用）
    pub fn all_cover_rows(&self) -> Result<Vec<CoverIndexRow>> {
        let sql = format!("SELECT {} FROM covers", Self::COVER_COLUMNS);
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::row_to_cover)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 整体替换某主体的封面索引（事务内先删后插），返回**被移除的旧行**，
    /// 供调用方按引用计数决定旧文件是删是留。
    pub fn replace_cover_rows(
        &self,
        owner_kind: &str,
        owner_id: &str,
        new_rows: &[CoverIndexRow],
    ) -> Result<Vec<CoverIndexRow>> {
        let tx = self.conn.unchecked_transaction()?;
        let removed = {
            let sql = format!(
                "SELECT {} FROM covers WHERE owner_kind = ?1 AND owner_id = ?2",
                Self::COVER_COLUMNS
            );
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(params![owner_kind, owner_id], Self::row_to_cover)?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        tx.execute(
            "DELETE FROM covers WHERE owner_kind = ?1 AND owner_id = ?2",
            params![owner_kind, owner_id],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO covers
                    (owner_kind, owner_id, kind, rel_path, sha256, width, height, bytes, state, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for row in new_rows {
                stmt.execute(params![
                    row.owner_kind,
                    row.owner_id,
                    row.kind,
                    row.rel_path,
                    row.sha256,
                    row.width as i64,
                    row.height as i64,
                    row.bytes as i64,
                    row.state,
                    row.updated_at,
                ])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    /// 删除某主体的全部封面索引行，返回被删的行
    pub fn delete_cover_rows(&self, owner_kind: &str, owner_id: &str) -> Result<Vec<CoverIndexRow>> {
        self.replace_cover_rows(owner_kind, owner_id, &[])
    }

    /// 改状态（active ↔ archived），不动文件与路径
    pub fn set_cover_state(&self, owner_kind: &str, owner_id: &str, state: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE covers SET state = ?1, updated_at = ?2 WHERE owner_kind = ?3 AND owner_id = ?4",
            params![state, chrono::Utc::now().to_rfc3339(), owner_kind, owner_id],
        )?;
        Ok(())
    }

    /// 改路径（归档挪文件后同步索引）
    pub fn set_cover_rel_path(
        &self,
        owner_kind: &str,
        owner_id: &str,
        kind: &str,
        rel_path: &str,
        state: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE covers SET rel_path = ?1, state = ?2, updated_at = ?3
             WHERE owner_kind = ?4 AND owner_id = ?5 AND kind = ?6",
            params![
                rel_path,
                state,
                chrono::Utc::now().to_rfc3339(),
                owner_kind,
                owner_id,
                kind
            ],
        )?;
        Ok(())
    }

    /// 还有几个主体在引用这个指纹（用于删除前的引用计数判断）
    pub fn cover_sha_refcount(&self, sha256: &str) -> Result<u32> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM covers WHERE sha256 = ?1",
            params![sha256],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u32)
    }

    /// 还有几个索引行指向这个文件路径（转码替换旧文件前的安全闸）
    pub fn cover_rel_refcount(&self, rel_path: &str) -> Result<u32> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM covers WHERE rel_path = ?1",
            params![rel_path],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u32)
    }

    /// 重写某条索引行的内容元数据（重建缩略图后同步 sha/尺寸/字节数/时间戳）。
    /// 只动这一行，不碰同主体的其它行 —— 调用方负责把共享同一文件的各行一起更新。
    #[allow(clippy::too_many_arguments)]
    pub fn update_cover_meta(
        &self,
        owner_kind: &str,
        owner_id: &str,
        kind: &str,
        sha256: &str,
        width: u32,
        height: u32,
        bytes: u64,
        updated_at: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE covers SET sha256 = ?1, width = ?2, height = ?3, bytes = ?4, updated_at = ?5
             WHERE owner_kind = ?6 AND owner_id = ?7 AND kind = ?8",
            params![
                sha256,
                width,
                height,
                bytes as i64,
                updated_at,
                owner_kind,
                owner_id,
                kind
            ],
        )?;
        Ok(())
    }

    /// 只推进某行的 `updated_at`（**不改内容**）。
    /// 场景：重建缩略图后，前端 asset URL 的破缓存参数取的是**主图行**时间戳，
    /// 不推进它，WebView2 会继续命中缓存里的旧缩略图（"改了没生效"）。
    pub fn touch_cover_row(
        &self,
        owner_kind: &str,
        owner_id: &str,
        kind: &str,
        updated_at: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE covers SET updated_at = ?1 WHERE owner_kind = ?2 AND owner_id = ?3 AND kind = ?4",
            params![updated_at, owner_kind, owner_id, kind],
        )?;
        Ok(())
    }

    /// 同名字（含英文名）的手账条目 id —— 删除游戏后回挂封面用
    pub fn find_review_id_by_game_name(&self, name: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM reviews
             WHERE LOWER(TRIM(name)) = LOWER(TRIM(?1))
                OR (name_en IS NOT NULL AND TRIM(name_en) <> ''
                    AND LOWER(TRIM(name_en)) = LOWER(TRIM(?1)))
             ORDER BY updated_at DESC LIMIT 1",
        )?;
        let mut rows = stmt.query_map(params![name], |r| r.get::<_, String>(0))?;
        match rows.next() {
            Some(Ok(id)) => Ok(Some(id)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// 确保封面体系目录与索引就绪（幂等）
    pub fn ensure_cover_storage(&self) -> Result<()> {
        crate::utils::path::ensure_cover_dirs()?;
        Ok(())
    }

    /// 更新游戏封面（本地文件路径）
    pub fn update_game_cover(&self, id: &str, cover_local: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET cover_local = ?1, cover_url = ?1, updated_at = ?2 WHERE id = ?3",
            params![cover_local, chrono::Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    /// 清除游戏封面（将 cover_url 和 cover_local 设置为 NULL）
    pub fn remove_game_cover(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET cover_url = NULL, cover_local = NULL, updated_at = ?1 WHERE id = ?2",
            params![chrono::Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    /// 更新游戏信息
    pub fn update_game(&self, game: &Game) -> Result<()> {
        self.conn.execute(
            "UPDATE games SET
                name = ?1, install_path = ?2, exe_path = ?3, exe_name = ?4,
                exe_version = ?5,
                cover_local = ?6, cover_url = ?7, description = ?8,
                developer = ?9, publisher = ?10, release_date = ?11,
                genres = ?12, is_favorite = ?13, status = ?14, updated_at = ?15,
                hltb_main_story = ?16, hltb_main_extra = ?17, hltb_completionist = ?18,
                save_paths = ?19, exe_modified_at = ?20, exe_file_size = ?21,
                platform = ?22, platform_id = ?23, launch_args = ?24,
                name_en = ?25
             WHERE id = ?26",
            params![
                game.name,
                game.install_path,
                game.exe_path,
                game.exe_name,
                game.exe_version,
                game.cover_local,
                game.cover_url,
                game.description,
                game.developer,
                game.publisher,
                game.release_date,
                serde_json::to_string(&game.genres)?,
                game.is_favorite as i64,
                game.status,
                chrono::Utc::now().to_rfc3339(),
                game.hltb_main_story.map(|v| v as i64),
                game.hltb_main_extra.map(|v| v as i64),
                game.hltb_completionist.map(|v| v as i64),
                serde_json::to_string(&game.save_paths)?,
                game.exe_modified_at,
                game.exe_file_size,
                game.platform,
                game.platform_id,
                game.launch_args,
                game.name_en,
                game.id,
            ],
        )?;
        Ok(())
    }

    // ==================== 手账条目 CRUD ====================

    /// 从数据库行构建 Review 对象
    /// 列顺序必须与 REVIEW_COLUMNS 完全一致：
    /// 0:id 1:name 2:name_en 3:cover_local 4:cover_url 5:description 6:developer
    /// 7:publisher 8:release_date 9:genres 10:hltb_main_story 11:hltb_main_extra
    /// 12:hltb_completionist 13:rating 14:review 15:status 16:added_at 17:updated_at
    /// 18:screenshot_dir
    fn row_to_review(row: &rusqlite::Row) -> rusqlite::Result<Review> {
        let genres_str: String = row.get(9)?;
        let genres: Vec<String> = serde_json::from_str(&genres_str).unwrap_or_default();

        Ok(Review {
            id: row.get(0)?,
            name: row.get(1)?,
            name_en: row.get(2)?,
            cover_local: row.get(3)?,
            cover_url: row.get(4)?,
            description: row.get(5)?,
            developer: row.get(6)?,
            publisher: row.get(7)?,
            release_date: row.get(8)?,
            genres,
            hltb_main_story: row.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u32),
            hltb_main_extra: row.get::<_, Option<i64>>(11)?.map(|v| v.max(0) as u32),
            hltb_completionist: row.get::<_, Option<i64>>(12)?.map(|v| v.max(0) as u32),
            rating: row.get::<_, Option<i64>>(13)?.map(|v| v.max(0) as u32),
            review: row.get(14)?,
            status: row.get(15)?,
            added_at: row.get(16)?,
            updated_at: row.get(17)?,
            screenshot_dir: row.get(18)?,
        })
    }

    const REVIEW_COLUMNS: &'static str = "
        id, name, name_en, cover_local, cover_url, description, developer,
        publisher, release_date, genres, hltb_main_story, hltb_main_extra,
        hltb_completionist, rating, review, status, added_at, updated_at, screenshot_dir
    ";

    /// 插入手账条目
    pub fn insert_review(&self, review: &Review) -> Result<()> {
        self.conn.execute(
            "INSERT INTO reviews (
                id, name, name_en, cover_local, cover_url, description, developer,
                publisher, release_date, genres, hltb_main_story, hltb_main_extra,
                hltb_completionist, rating, review, status, added_at, updated_at, screenshot_dir
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19
            )",
            params![
                review.id,
                review.name,
                review.name_en,
                review.cover_local,
                review.cover_url,
                review.description,
                review.developer,
                review.publisher,
                review.release_date,
                serde_json::to_string(&review.genres)?,
                review.hltb_main_story.map(|v| v as i64),
                review.hltb_main_extra.map(|v| v as i64),
                review.hltb_completionist.map(|v| v as i64),
                review.rating.map(|v| v as i64),
                review.review,
                review.status,
                review.added_at,
                review.updated_at,
                review.screenshot_dir,
            ],
        )?;
        Ok(())
    }

    /// 全量更新手账条目（不含封面字段，封面走专用函数避免误覆盖）
    pub fn update_review(&self, review: &Review) -> Result<()> {
        self.conn.execute(
            "UPDATE reviews SET
                name = ?1, name_en = ?2, description = ?3,
                developer = ?4, publisher = ?5, release_date = ?6,
                genres = ?7, hltb_main_story = ?8, hltb_main_extra = ?9,
                hltb_completionist = ?10, rating = ?11, review = ?12,
                status = ?13, updated_at = ?14, screenshot_dir = ?15
             WHERE id = ?16",
            params![
                review.name,
                review.name_en,
                review.description,
                review.developer,
                review.publisher,
                review.release_date,
                serde_json::to_string(&review.genres)?,
                review.hltb_main_story.map(|v| v as i64),
                review.hltb_main_extra.map(|v| v as i64),
                review.hltb_completionist.map(|v| v as i64),
                review.rating.map(|v| v as i64),
                review.review,
                review.status,
                chrono::Utc::now().to_rfc3339(),
                review.screenshot_dir,
                review.id,
            ],
        )?;
        Ok(())
    }

    /// 获取手账条目列表
    pub fn get_reviews(&self, filter: &ReviewFilter) -> Result<Vec<Review>> {
        let mut sql = format!("SELECT {} FROM reviews WHERE 1=1", Self::REVIEW_COLUMNS);

        let mut bind_values: Vec<String> = Vec::new();

        if let Some(ref search) = filter.search {
            // 中英文名都搜：中文名条目用英文名也能命中
            let idx1 = bind_values.len() + 1;
            let idx2 = bind_values.len() + 2;
            sql.push_str(&format!(
                " AND (name LIKE ?{i1} ESCAPE '\\' OR name_en LIKE ?{i2} ESCAPE '\\')",
                i1 = idx1,
                i2 = idx2
            ));
            let like = format!("%{}%", escape_like(search));
            bind_values.push(like.clone());
            bind_values.push(like);
        }
        if let Some(ref genre) = filter.genre {
            if !genre.is_empty() {
                // JSON 数组元素匹配：模式带引号 `"genre`，避免 "RPG" 误匹配 "JRPG"
                sql.push_str(&format!(" AND genres LIKE ?{} ESCAPE '\\'", bind_values.len() + 1));
                bind_values.push(format!("%\"{}%", escape_like(genre)));
            }
        }

        // 排序（白名单校验防止注入）
        let sort_column = match filter.sort_by.as_str() {
            "name" => "name",
            "rating" => "rating",
            "updated_at" => "updated_at",
            _ => "added_at",
        };
        let sort_order = match filter.sort_order.as_str() {
            "asc" => "ASC",
            _ => "DESC",
        };
        // 评分排序时未评分的排最后
        if filter.sort_by == "rating" {
            sql.push_str(&format!(" ORDER BY rating IS NULL, {} {}", sort_column, sort_order));
        } else {
            sql.push_str(&format!(" ORDER BY {} {}", sort_column, sort_order));
        }

        let mut stmt = self.conn.prepare(&sql)?;

        let reviews = if bind_values.is_empty() {
            stmt.query_map([], Self::row_to_review)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            let params: Vec<&dyn rusqlite::types::ToSql> = bind_values
                .iter()
                .map(|v| v as &dyn rusqlite::types::ToSql)
                .collect();
            stmt.query_map(params.as_slice(), Self::row_to_review)?
                .collect::<Result<Vec<_>, _>>()?
        };

        Ok(reviews)
    }

    /// 根据 ID 获取手账条目
    pub fn get_review_by_id(&self, id: &str) -> Result<Option<Review>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM reviews WHERE id = ?1",
            Self::REVIEW_COLUMNS
        ))?;

        let mut reviews = stmt.query_map(params![id], Self::row_to_review)?;

        match reviews.next() {
            Some(Ok(review)) => Ok(Some(review)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// 根据名称查找手账条目（用于添加/导入时去重）
    pub fn find_review_by_name(&self, name: &str) -> Result<Option<Review>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM reviews WHERE name = ?1",
            Self::REVIEW_COLUMNS
        ))?;

        let mut reviews = stmt.query_map(params![name], Self::row_to_review)?;

        match reviews.next() {
            Some(Ok(review)) => Ok(Some(review)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// 删除手账条目
    pub fn delete_review(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM reviews WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 更新手账条目封面（本地文件路径）
    pub fn update_review_cover(&self, id: &str, cover_local: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE reviews SET cover_local = ?1, cover_url = ?1, updated_at = ?2 WHERE id = ?3",
            params![cover_local, chrono::Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    /// 清除手账封面字段（封面被移除/过期时用）
    pub fn remove_review_cover(&self, id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE reviews SET cover_local = NULL, cover_url = NULL, updated_at = ?1 WHERE id = ?2",
            params![chrono::Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    /// 更新游戏状态
    /// 当状态变为 abandoned 时记录 abandoned_at（最近一次弃坑时间），供「弃坑后重玩」成就判定。
    /// 已是 abandoned 时重复设置不刷新 abandoned_at——避免无意义重标把
    /// 「弃坑 → 重玩」的既成事实抹掉。
    pub fn set_game_status(&self, id: &str, status: &str) -> Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        if status == "abandoned" {
            self.conn.execute(
                "UPDATE games SET status = ?1, \
                 abandoned_at = CASE WHEN status = 'abandoned' THEN abandoned_at ELSE ?2 END, \
                 updated_at = ?2 WHERE id = ?3",
                params![status, now, id],
            )?;
        } else {
            self.conn.execute(
                "UPDATE games SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![status, now, id],
            )?;
        }
        Ok(())
    }

    /// 切换收藏状态
    pub fn toggle_favorite(&self, id: &str) -> Result<bool> {
        let current: i64 = self.conn.query_row(
            "SELECT is_favorite FROM games WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        let new_value = if current == 0 { 1 } else { 0 };
        self.conn.execute(
            "UPDATE games SET is_favorite = ?1, updated_at = ?2 WHERE id = ?3",
            params![new_value, chrono::Utc::now().to_rfc3339(), id],
        )?;
        Ok(new_value != 0)
    }

    // ==================== 游戏会话 ====================

    /// 记录游戏会话（单条，内部复用批量路径以保证行为完全一致）
    pub fn add_play_session(&self, game_id: &str, start_time: &str, duration_seconds: u64) -> Result<()> {
        self.add_play_sessions_batch(&[(
            game_id.to_string(),
            start_time.to_string(),
            duration_seconds,
        )])?;
        Ok(())
    }

    /// 批量记录游戏会话（单个事务内完成，多个游戏同时退出时减少事务开销）
    ///
    /// 会话分级规则：
    /// - 时长 ≥ SESSION_MIN_DURATION_SECS：独立成条，play_count +1
    /// - 时长不足且距同游戏上一条结束 ≤ SESSION_MERGE_WINDOW_SECS：并入上一条，不计次数
    /// - 其余：不写明细行、不计次数
    ///
    /// 三种情况都会把时长累加进 games.play_time_seconds，避免真实游玩时间流失
    ///
    /// 返回独立成条的会话数（合并与丢弃不计入）
    pub fn add_play_sessions_batch(
        &self,
        sessions: &[(String, String, u64)], // (game_id, start_time, duration_seconds)
    ) -> Result<usize> {
        if sessions.is_empty() {
            return Ok(0);
        }
        let now = chrono::Utc::now().to_rfc3339();
        let tx = self.conn.unchecked_transaction()?;
        let mut recorded = 0usize;

        for (game_id, start_time, duration_seconds) in sessions {
            let dur = *duration_seconds;
            let end_time = chrono::DateTime::parse_from_rfc3339(start_time)
                .ok()
                .map(|s| (s + chrono::Duration::seconds(dur as i64)).to_rfc3339())
                .unwrap_or_else(|| now.clone());
            let buckets = SessionBuckets::from_rfc3339(start_time);

            // ===== 情况一：时长达标，独立成条 =====
            if dur >= SESSION_MIN_DURATION_SECS {
                tx.execute(
                    "INSERT INTO play_sessions (game_id, start_time, end_time, duration_seconds) VALUES (?1, ?2, ?3, ?4)",
                    params![game_id, start_time, end_time, dur as i64],
                )?;
                tx.execute(
                    "UPDATE games SET play_time_seconds = play_time_seconds + ?1, play_count = play_count + 1, last_played = ?2, updated_at = ?2 WHERE id = ?3",
                    params![dur as i64, now, game_id],
                )?;
                if let Some(b) = &buckets {
                    Self::apply_to_daily(
                        &tx, b, &b.day, game_id, dur, 0, 1, dur, start_time, &end_time,
                    )?;
                    Self::apply_to_hourly(&tx, game_id, b.hour, b.weekday, dur)?;
                }
                recorded += 1;
                continue;
            }

            // ===== 情况二/三：短会话，先尝试并入同游戏最近一条 =====
            let prev: Option<(i64, String, i64)> = tx
                .query_row(
                    "SELECT id, end_time, duration_seconds FROM play_sessions \
                     WHERE game_id = ?1 AND id NOT IN (SELECT id FROM session_notes WHERE source != '自动追踪') ORDER BY start_time DESC, id DESC LIMIT 1",
                    params![game_id],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
                )
                .ok();

            let merged_total = match &prev {
                Some((prev_id, prev_end, prev_dur)) => {
                    let gap = chrono::DateTime::parse_from_rfc3339(start_time)
                        .ok()
                        .and_then(|s| {
                            chrono::DateTime::parse_from_rfc3339(prev_end)
                                .ok()
                                .map(|e| (s - e).num_seconds())
                        })
                        // 解析失败或时间倒挂时按「不可合并」处理
                        .unwrap_or(i64::MAX);
                    if (0..=SESSION_MERGE_WINDOW_SECS).contains(&gap) {
                        let new_total = (*prev_dur).max(0) as u64 + dur;
                        tx.execute(
                            "UPDATE play_sessions SET duration_seconds = ?1, end_time = ?2 WHERE id = ?3",
                            params![new_total as i64, end_time, prev_id],
                        )?;
                        tx.execute("INSERT INTO session_parts VALUES(?1,?2,?3)",params![prev_id,start_time,dur])?;
                        Some(new_total)
                    } else {
                        None
                    }
                }
                None => None,
            };

            // 时长照常累计：合并与丢弃都不计 play_count
            tx.execute(
                "UPDATE games SET play_time_seconds = play_time_seconds + ?1, last_played = ?2, updated_at = ?2 WHERE id = ?3",
                params![dur as i64, now, game_id],
            )?;

            if let Some(b) = &buckets {
                // 合并：会话数不变，但单次最长要按合并后的总时长刷新
                // 丢弃：会话数与单次最长均不变（max 传 0，MAX 聚合自然忽略）
                let max_dur = merged_total.unwrap_or(0);
                Self::apply_to_daily(
                    &tx, b, &b.day, game_id, dur, dur, 0, max_dur, start_time, &end_time,
                )?;
                Self::apply_to_hourly(&tx, game_id, b.hour, b.weekday, dur)?;
            }

            match merged_total {
                Some(total) => tracing::info!(
                    "短会话 {} 秒已并入上一条会话（游戏 {}，合并后 {} 秒）", dur, game_id, total
                ),
                None => tracing::info!(
                    "短会话 {} 秒未达记录阈值，仅累计时长（游戏 {}）", dur, game_id
                ),
            }
        }

        tx.commit()?;
        Ok(recorded)
    }

    /// 获取游戏时长排行榜
    ///
    /// 语义（2026-09-10 修正）：**删除游戏不删记录**——已移除条目的历史汇总留档在
    /// play_stats_daily，这里 UNION 回榜，按墓碑（game_tombstones）还原名字，标记
    /// `is_removed = 1`。此前只查 games 表，删掉游戏后它的时长会从「时长分析」里凭空消失，
    /// 与总时长/热力图/本月时长（均取自 play_stats_daily，含已删历史）自相矛盾。
    ///
    /// - 名字来源：优先墓碑（删前最后的名称）；墓碑缺失的孤儿历史（2026-09-06 墓碑机制
    ///   上线前删除的条目）用兜底名，保证时长的"明细拆分"永远能对上总数，绝不静默丢历史。
    /// - 重装认领会把游戏放回 games 并清除墓碑，此时由第一个分支供应，不会重复计数。
    pub fn get_play_stats(&self, limit: u32) -> Result<Vec<GamePlayStats>> {
        let mut stmt = self.conn.prepare(
            "SELECT game_id, game_name, total_seconds, play_count, last_played, is_removed
             FROM (
                SELECT id AS game_id, name AS game_name,
                       play_time_seconds AS total_seconds,
                       play_count AS play_count,
                       last_played AS last_played,
                       0 AS is_removed
                FROM games
                WHERE play_time_seconds > 0

                UNION ALL

                SELECT d.game_id,
                       COALESCE(t.name, '已移除的游戏'),
                       COALESCE(SUM(d.total_seconds), 0),
                       COALESCE(SUM(d.session_count), 0),
                       MAX(d.last_end),
                       1
                FROM play_history d
                LEFT JOIN game_tombstones t ON t.id = d.game_id
                WHERE NOT EXISTS (SELECT 1 FROM games g WHERE g.id = d.game_id)
                GROUP BY d.game_id
             )
             ORDER BY total_seconds DESC LIMIT ?1"
        )?;

        let stats = stmt.query_map(params![limit], |row| {
            Ok(GamePlayStats {
                game_id: row.get(0)?,
                game_name: row.get(1)?,
                total_seconds: row.get::<_, i64>(2).unwrap_or(0).max(0) as u64,
                play_count: row.get::<_, i64>(3).unwrap_or(0).max(0) as u32,
                last_played: row.get(4)?,
                is_removed: row.get::<_, i64>(5).unwrap_or(0) != 0,
            })
        })?.collect::<Result<Vec<_>, _>>()?;

        Ok(stats)
    }

    /// 手账条目 id / 名称 / 英文名（认领游玩时长专用）。
    ///
    /// 为什么另开一条：`get_reviews` 会把评价正文、封面路径等整行读出来，而认领只需要
    /// 两个名字。手账条目多、评价长时，为了取名字把全表正文搬一遍是白花钱
    /// （2026-10-28 审查指出）。
    pub fn get_review_names(&self) -> Result<Vec<(String, String, Option<String>)>> {
        let mut stmt = self.conn.prepare("SELECT id, name, name_en FROM reviews")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// 游玩时长候选行（手账「我的游玩时长」按名匹配游戏库用）。
    ///
    /// 两路来源与 `get_play_stats` 同口径：在库游戏取 `games.play_time_seconds` 卡片累计；
    /// 已删游戏取 `play_stats_daily` 孤儿历史汇总、墓碑还原名字。
    /// 墓碑自 2026-10-09 起也有 `name_en`（见 `migrate_add_tombstone_name_en_column`），
    /// 这里必须一并带出，否则「删游戏前能按英文名认领、删后认领不上」——
    /// 手账的「我的游玩时长」会在删除后凭空消失。
    /// 零时长不返回——手账只在真有游玩历史时才显示这一栏。
    pub fn get_play_time_candidates(&self) -> Result<Vec<PlayTimeCandidate>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, name_en, play_time_seconds, last_played
             FROM games
             WHERE play_time_seconds > 0

             UNION ALL

             SELECT COALESCE(t.name, ''), t.name_en,
                    COALESCE(SUM(d.total_seconds), 0), MAX(d.last_end)
             FROM play_history d
             LEFT JOIN game_tombstones t ON t.id = d.game_id
             WHERE NOT EXISTS (SELECT 1 FROM games g WHERE g.id = d.game_id)
             GROUP BY d.game_id
             HAVING COALESCE(SUM(d.total_seconds), 0) > 0"
        )?;

        let candidates = stmt.query_map([], |row| {
            Ok(PlayTimeCandidate {
                name: row.get(0)?,
                name_en: row.get(1)?,
                play_time_seconds: row.get::<_, i64>(2).unwrap_or(0).max(0) as u64,
                last_played: row.get(3)?,
            })
        })?.collect::<Result<Vec<_>, _>>()?;

        Ok(candidates)
    }

    /// 获取每日游玩统计（补零：无游玩记录的日期也返回 total_seconds=0，保证折线图连续）
    pub fn get_daily_stats(&self, days: u32) -> Result<Vec<DailyStats>> {
        // 获取本地时区偏移（秒），支持非整小时时区（如 UTC+5:30）
        let local_offset = chrono::Local::now().offset().local_minus_utc();
        let offset_str = format_offset_for_sqlite(local_offset);

        // 日汇总表的 day 已按本地时区固化，与 DATE('now', 偏移) 同口径，可直接比较
        let sql = format!(
            "SELECT day, SUM(total_seconds) as total, SUM(session_count) as sessions
             FROM play_stats_daily
             WHERE day >= DATE('now', '{}', '-' || ?1 || ' days')
             GROUP BY day
             ORDER BY day DESC",
            offset_str
        );

        let mut stmt = self.conn.prepare(&sql)?;

        let mut stats = stmt.query_map(params![days], |row| {
            Ok(DailyStats {
                date: row.get(0)?,
                total_seconds: row.get::<_, i64>(1).unwrap_or(0).max(0) as u64,
                sessions_count: row.get::<_, i64>(2).unwrap_or(0).max(0) as u32,
            })
        })?.collect::<Result<Vec<_>, _>>()?;

        // 补零：生成完整日期序列（本地时区的今天往前 days 天）
        // days=1 → 起点=今天，只返回 1 条；saturating_sub 防 days=0 时回退负数天
        let today_local = chrono::Local::now().date_naive();
        let start_date = today_local - chrono::Days::new(days.saturating_sub(1) as u64);
        let mut by_date: std::collections::HashMap<String, DailyStats> = stats
            .drain(..)
            .map(|s| (s.date.clone(), s))
            .collect();

        let mut full: Vec<DailyStats> = Vec::with_capacity(days as usize);
        let mut cursor = start_date;
        while cursor <= today_local {
            let key = cursor.format("%Y-%m-%d").to_string();
            let entry = by_date.remove(&key).unwrap_or(DailyStats {
                date: key.clone(),
                total_seconds: 0,
                sessions_count: 0,
            });
            full.push(entry);
            cursor = cursor.checked_add_days(chrono::Days::new(1)).unwrap_or(cursor);
        }
        full.sort_by(|a, b| b.date.cmp(&a.date));
        Ok(full)
    }

    /// 获取本月游玩时长（秒），按本地时区的日历月聚合
    pub fn get_monthly_play_time(&self) -> Result<u64> {
        let today = chrono::Local::now().date_naive();
        let month_start = format!("{:04}-{:02}-01", today.year(), today.month());
        // 下个月 1 号作为开区间上界，避免对 day 列套字符串函数（否则索引失效）
        let (ny, nm) = if today.month() == 12 {
            (today.year() + 1, 1)
        } else {
            (today.year(), today.month() + 1)
        };
        let next_month_start = format!("{:04}-{:02}-01", ny, nm);

        let total: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(total_seconds),0) FROM play_stats_daily \
             WHERE day >= ?1 AND day < ?2",
            params![month_start, next_month_start],
            |r| r.get(0),
        )?;
        Ok(total.max(0) as u64)
    }

    /// 获取指定本地日期（YYYY-MM-DD）的游玩总秒数
    pub fn get_day_play_time(&self, day: &str) -> Result<u64> {
        let total: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(total_seconds),0) FROM play_stats_daily WHERE day = ?1",
            params![day],
            |r| r.get(0),
        )?;
        Ok(total.max(0) as u64)
    }

    // ==================== 设置 ====================

    /// 获取设置值
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
        let mut rows = stmt.query_map(params![key], |row| {
            row.get::<_, String>(0)
        })?;

        match rows.next() {
            Some(Ok(value)) => Ok(Some(value)),
            Some(Err(e)) => Err(e.into()),
            None => Ok(None),
        }
    }

    /// 设置值
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    /// 在单个事务中执行一组数据库写操作；**失败自动回滚**。
    ///
    /// - 闭包内请使用本 `Database` 的 `&self` 方法（`upsert_game` / `set_setting` /
    ///   `set_settings_batch` 等）：SQLite 的事务是**连接级**的，它们内部的
    ///   `self.conn.execute` 会自动纳入本事务；若换成别的连接则不在保护范围内。
    /// - **可重入**：若连接已处于事务中（`is_autocommit() == false`），直接执行闭包
    ///   而不新开事务 —— SQLite 不支持嵌套 `BEGIN`，不这样处理，批处理方法就无法被
    ///   包进更大的事务里（会报 "cannot start a transaction within a transaction"）。
    /// - 为什么需要它：此前多处批量写是"逐条 execute 各自提交"，中途失败会留下半套
    ///   数据（导入生成半套库、设置存成半套配置）。RAII 事务保证要么全成、要么全回滚，
    ///   且失败不会把连接留在"事务未提交"的脏状态。
    pub fn with_transaction<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce() -> Result<T>,
    {
        if !self.conn.is_autocommit() {
            return f();
        }
        let tx = self.conn.unchecked_transaction()?;
        let out = f()?;
        tx.commit()?;
        Ok(out)
    }

    /// 在**单个事务**里批量写多条设置（全成功才生效）。
    ///
    /// 存在的理由：一整份设置是一个语义整体。逐条 `set_setting` 时每条各自提交，
    /// 中途失败会留下"API Key 写进去了、Base URL 没写"这类**半套配置**——
    /// 用户侧表现为"配置明明填了却不生效"，极难排查。
    ///
    /// 借 `with_transaction` 实现，因此**可被包在更大的事务里**
    /// （导入备份时，游戏 + 设置 + 密钥就是同一个事务）。
    pub fn set_settings_batch(&self, items: &[(&str, &str)]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        self.with_transaction(|| {
            let mut stmt = self
                .conn
                .prepare("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)")?;
            for (key, value) in items {
                stmt.execute(params![key, value])?;
            }
            Ok(())
        })
    }

    /// 获取游戏总数
    pub fn get_game_count(&self) -> Result<u32> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM games",
            [],
            |row| row.get(0),
        )?;
        Ok(count as u32)
    }

    /// 获取总游玩时长
    ///
    /// 口径 =「每款游戏取两个账本里较大的那个，再求和」，而非只查 games：
    /// - 正常追踪的游戏两个账本恒等（add_play_sessions_batch 同事务双写）；
    /// - 已删除的游戏只在 play_stats_daily 留档（games 行已移除）→ 取 daily，总时长不随删除缩水；
    /// - 备份导入 / 预聚合迁移前的老游戏只在 games 有累计值 → 取 games，不因缺明细而少算。
    ///
    /// 只查 games 会让「总时长」与同页的本月/今日/热力图（均出自 daily）自相矛盾。
    pub fn get_total_play_time(&self) -> Result<u64> {
        let total: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(MAX(COALESCE(h.secs, 0), COALESCE(g.play_time_seconds, 0))), 0)
             FROM (SELECT game_id AS gid FROM play_history
                   UNION
                   SELECT id FROM games) AS ids
             LEFT JOIN games g ON g.id = ids.gid
             LEFT JOIN (SELECT game_id AS gid, SUM(total_seconds) AS secs
                        FROM play_history GROUP BY game_id) AS h ON h.gid = ids.gid",
            [],
            |row| row.get(0),
        )?;
        Ok(total.max(0) as u64)
    }

    /// 获取游戏类型统计
    pub fn get_genre_stats(&self) -> Result<Vec<GenreStats>> {
        let mut stmt = self.conn.prepare(
            "SELECT genres, play_time_seconds FROM games"
        )?;

        let mut genre_map: std::collections::HashMap<String, (u64, u32)> = std::collections::HashMap::new();

        let rows = stmt.query_map([], |row| {
            let genres_str: String = row.get(0)?;
            let play_time: i64 = row.get(1)?;
            Ok((genres_str, play_time.max(0) as u64))
        })?;

        for row in rows {
            let (genres_str, play_time) = row?;
            let genres: Vec<String> = serde_json::from_str(&genres_str).unwrap_or_default();
            for genre in genres {
                let entry = genre_map.entry(genre).or_insert((0, 0));
                entry.0 += play_time;
                entry.1 += 1;
            }
        }

        let mut stats: Vec<GenreStats> = genre_map
            .into_iter()
            .map(|(genre, (total_seconds, game_count))| GenreStats {
                genre,
                total_seconds,
                game_count,
            })
            .collect();

        stats.sort_by_key(|s| std::cmp::Reverse(s.total_seconds));
        Ok(stats)
    }

    /// 获取热力图数据（按日期聚合游玩时长）
    pub fn get_heatmap_stats(&self, days: u32) -> Result<Vec<HeatmapDay>> {
        // 获取本地时区偏移（秒），支持非整小时时区
        let local_offset = chrono::Local::now().offset().local_minus_utc();
        let offset_str = format_offset_for_sqlite(local_offset);

        let sql = format!(
            "SELECT day, SUM(total_seconds) as total
             FROM play_stats_daily
             WHERE day >= DATE('now', '{}', '-' || ?1 || ' days')
             GROUP BY day
             ORDER BY day",
            offset_str
        );

        let mut stmt = self.conn.prepare(&sql)?;

        let stats = stmt.query_map(params![days], |row| {
            Ok(HeatmapDay {
                date: row.get(0)?,
                total_seconds: row.get::<_, i64>(1).unwrap_or(0).max(0) as u64,
            })
        })?.collect::<Result<Vec<_>, _>>()?;

        Ok(stats)
    }

    /// 获取游玩时段分布（24小时 x 7天）
    pub fn get_hourly_stats(&self) -> Result<Vec<HourlyStats>> {
        // hour / weekday 已在写入时按本地时区归好桶，无需再套 strftime
        let mut stmt = self.conn.prepare(
            "SELECT hour, weekday, SUM(total_seconds) as total
             FROM play_stats_hourly
             GROUP BY hour, weekday
             ORDER BY weekday, hour",
        )?;

        let stats = stmt.query_map([], |row| {
            let weekday_raw: u32 = row.get(1)?;
            // SQLite strftime('%w'): 0=Sunday, 1=Monday, ..., 6=Saturday
            // 转换为: 1=Monday, ..., 7=Sunday
            let weekday = if weekday_raw == 0 { 7 } else { weekday_raw };

            Ok(HourlyStats {
                hour: row.get(0)?,
                weekday,
                total_seconds: row.get::<_, i64>(2).unwrap_or(0).max(0) as u64,
            })
        })?.collect::<Result<Vec<_>, _>>()?;

        Ok(stats)
    }

    // 【2026-11-08】删除 `get_status_stats` 及其 SQL：状态分布饼图早已下线，
    // 前端封装与命令都已移除，这份 CASE 表达式是第二套三态口径，留着只会
    // 和 `src/lib/gameFilter.ts`（唯一真相源）各自漂移。需要统计时请按
    // gameFilter 的口径在该文件里补纯函数，别再复制一份 SQL。

    /// 获取所有游戏类型（去重）
    pub fn get_all_genres(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT genres FROM games")?;
        let rows = stmt.query_map([], |row| {
            row.get::<_, String>(0)
        })?;

        let mut genre_set = std::collections::HashSet::new();
        for row in rows {
            let genres_str = row?;
            let genres: Vec<String> = serde_json::from_str(&genres_str).unwrap_or_default();
            for genre in genres {
                if !genre.is_empty() {
                    genre_set.insert(genre);
                }
            }
        }

        let mut genres: Vec<String> = genre_set.into_iter().collect();
        genres.sort();
        Ok(genres)
    }

    /// 获取游玩会话详情（联表查询，含游戏名）
    pub fn get_play_sessions(
        &self,
        game_id: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<PlaySessionDetail>> {
        // games 走 LEFT JOIN：删除游戏只移除库内条目，逐场明细留档（0.7.7 起不再级联删除），
        // 已移除条目的会话仍要在「游玩记录」里可见，名字从墓碑还原、缺墓碑才用兜底名。
        let mut sql = String::from(
            "SELECT ps.id, ps.game_id, COALESCE(g.name, t.name, '已移除的游戏'),
                    ps.start_time, ps.end_time, ps.duration_seconds
             FROM play_sessions ps
             LEFT JOIN games g ON ps.game_id = g.id
             LEFT JOIN game_tombstones t ON ps.game_id = t.id
             WHERE 1=1"
        );

        let mut bind_values: Vec<String> = Vec::new();

        if let Some(gid) = game_id {
            if !gid.is_empty() {
                sql.push_str(&format!(" AND ps.game_id = ?{}", bind_values.len() + 1));
                bind_values.push(gid.to_string());
            }
        }

        let limit_val = limit as i64;
        let offset_val = offset as i64;

        sql.push_str(" ORDER BY ps.start_time DESC");
        sql.push_str(&format!(" LIMIT ?{} OFFSET ?{}", bind_values.len() + 1, bind_values.len() + 2));

        let mut stmt = self.conn.prepare(&sql)?;

        let mut params: Vec<&dyn rusqlite::types::ToSql> = bind_values
            .iter()
            .map(|v| v as &dyn rusqlite::types::ToSql)
            .collect();
        params.push(&limit_val);
        params.push(&offset_val);

        let sessions = stmt.query_map(params.as_slice(), |row| {
            Ok(PlaySessionDetail {
                id: row.get(0)?,
                game_id: row.get(1)?,
                game_name: row.get(2)?,
                start_time: row.get(3)?,
                end_time: row.get(4)?,
                duration_seconds: row.get::<_, i64>(5).unwrap_or(0).max(0) as u64,
            })
        })?.collect::<Result<Vec<_>, _>>()?;

        Ok(sessions)
    }

    // ==================== 成就系统 ====================

    /// 尝试解锁成就（INSERT OR IGNORE），返回是否为新解锁
    /// 全局成就 game_id 传空字符串，单游戏成就传游戏 ID
    pub fn try_unlock_achievement(&self, achievement_id: &str, game_id: &str, unlocked_at: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO achievement_unlocks (achievement_id, game_id, unlocked_at) VALUES (?1, ?2, ?3)",
            params![achievement_id, game_id, unlocked_at],
        )?;
        Ok(changed > 0)
    }

    /// 获取全部成就解锁记录
    pub fn get_achievement_unlocks(&self) -> Result<Vec<AchievementUnlock>> {
        let mut stmt = self.conn.prepare(
            "SELECT achievement_id, game_id, unlocked_at FROM achievement_unlocks"
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(AchievementUnlock {
                achievement_id: row.get(0)?,
                game_id: row.get(1)?,
                unlocked_at: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// LLM 补全元数据计数（成就 G-13 用）
    pub fn get_llm_filled_count(&self) -> Result<u64> {
        let value = self.get_setting("llm_filled_count")?.unwrap_or_default();
        Ok(value.parse().unwrap_or(0))
    }

    /// LLM 补全计数 +1
    pub fn increment_llm_filled_count(&self) -> Result<()> {
        let count = self.get_llm_filled_count()? + 1;
        self.set_setting("llm_filled_count", &count.to_string())
    }

    /// 计算日期列表中的最长连续天数（日期须为升序去重的 "%Y-%m-%d" 列表）
    fn longest_streak(dates: &[&str]) -> u64 {
        if dates.is_empty() {
            return 0;
        }
        let mut max_streak = 1u64;
        let mut current = 1u64;
        for window in dates.windows(2) {
            let prev = chrono::NaiveDate::parse_from_str(window[0], "%Y-%m-%d").ok();
            let next = chrono::NaiveDate::parse_from_str(window[1], "%Y-%m-%d").ok();
            if let (Some(p), Some(n)) = (prev, next) {
                if n.signed_duration_since(p).num_days() == 1 {
                    current += 1;
                    max_streak = max_streak.max(current);
                } else {
                    current = 1;
                }
            }
        }
        max_streak
    }

    /// 聚合全局成就检测所需的统计
    pub fn get_achievement_global_stats(&self) -> Result<AchievementGlobalStats> {
        let mut s = AchievementGlobalStats {
            game_count: self.conn.query_row("SELECT COUNT(*) FROM games", [], |r| r.get::<_, i64>(0))? as u64,
            ..Default::default()
        };
        // 累计时长（G-04「废寝忘食」/ G-05「游戏人生」）与统计页「总游玩时长」同口径：
        // 删除游戏只移除库内条目，玩家已经玩过的小时数不该因此缩水，否则被锁成就的进度条会随删除倒退。
        s.total_play_time = self.get_total_play_time()?;
        // 会话数取日汇总累加值：短会话按规则不独立成条，不计入
        s.total_sessions = self.conn.query_row(
            "SELECT COALESCE(SUM(session_count),0) FROM play_stats_daily", [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.completed_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE status='completed'", [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.favorite_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE is_favorite=1", [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.cover_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE cover_local IS NOT NULL OR cover_url IS NOT NULL",
            [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.save_paths_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE save_paths IS NOT NULL AND save_paths != '' AND save_paths != '[]'",
            [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.llm_filled_count = self.get_llm_filled_count()?;
        s.max_session_duration = self.conn.query_row(
            "SELECT COALESCE(MAX(max_duration),0) FROM play_stats_daily", [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.night_session = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM play_stats_daily WHERE night_seconds > 0 LIMIT 1)",
            [], |r| r.get::<_, i64>(0),
        )? != 0;
        s.dawn_session = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM play_stats_daily WHERE dawn_seconds > 0 LIMIT 1)",
            [], |r| r.get::<_, i64>(0),
        )? != 0;
        // day 为本地日期纯文本，strftime 对其无时区歧义；日汇总表行数很小，开销可忽略
        s.weekend_total = self.conn.query_row(
            "SELECT COALESCE(SUM(total_seconds),0) FROM play_stats_daily WHERE strftime('%w', day) IN ('0','6')",
            [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.hltb_completed_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE hltb_completionist IS NOT NULL AND play_time_seconds >= hltb_completionist * 60",
            [], |r| r.get::<_, i64>(0),
        )? as u64;
        // 弃坑后重玩判定：以 abandoned_at（最近一次弃坑时间）为准，
        // 不能用 updated_at——它会被任何无关操作刷新，且会话落库时与 last_played 同时写入导致恒等
        s.abandoned_replayed = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE status='abandoned' AND last_played IS NOT NULL AND abandoned_at IS NOT NULL AND last_played > abandoned_at",
            [], |r| r.get::<_, i64>(0),
        )? as u64;
        // 日汇总主键为 (day, game_id)，每游戏每天至多一行，COUNT(*) 即当天不同游戏数
        s.max_distinct_games_per_day = self.conn.query_row(
            "SELECT COALESCE(MAX(cnt),0) FROM (SELECT COUNT(*) cnt FROM play_stats_daily GROUP BY day)",
            [], |r| r.get::<_, i64>(0),
        )? as u64;

        // ===== 第二批成就新增统计 =====
        s.unplayed_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE play_time_seconds = 0", [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.played_under_1h_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE play_time_seconds > 0 AND play_time_seconds < 3600", [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.over_main_not_completed_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE hltb_main_story IS NOT NULL AND play_time_seconds >= hltb_main_story * 60 AND status != 'completed'", [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.games_over_100h_count = self.conn.query_row(
            "SELECT COUNT(*) FROM games WHERE play_time_seconds >= 360000", [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.max_day_seconds = self.conn.query_row(
            "SELECT COALESCE(MAX(total),0) FROM (SELECT SUM(total_seconds) total FROM play_stats_daily GROUP BY day)",
            [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.max_weekend_total = self.conn.query_row(
            "SELECT COALESCE(MAX(total),0) FROM (SELECT SUM(total_seconds) total FROM play_stats_daily \
             WHERE strftime('%w', day) IN ('0','6') GROUP BY day)",
            [], |r| r.get::<_, i64>(0),
        )? as u64;
        // 归并键取「该日期所属 ISO 周的周四」——同一 ISO 周七天必得同一个键，跨年不错位
        s.max_distinct_games_per_week = self.conn.query_row(
            &format!(
                "SELECT COALESCE(MAX(cnt),0) FROM (SELECT COUNT(DISTINCT game_id) cnt FROM play_stats_daily \
                 GROUP BY {})",
                ISO_WEEK_KEY_SQL
            ),
            [], |r| r.get::<_, i64>(0),
        )? as u64;
        s.day_night_same_day = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM (\
             SELECT day, MAX(night_seconds) n, MAX(daytime_seconds) d \
             FROM play_stats_daily GROUP BY day) WHERE n > 0 AND d > 0)",
            [], |r| r.get::<_, i64>(0),
        )? != 0;
        s.has_full_week = self.conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM (SELECT {} wk, COUNT(DISTINCT day) dcnt \
                 FROM play_stats_daily GROUP BY wk) WHERE dcnt >= 7)",
                ISO_WEEK_KEY_SQL
            ),
            [], |r| r.get::<_, i64>(0),
        )? != 0;

        // 老游戏计数（release_date 取年份，≤ 当前年份 - 20）
        {
            let current_year = chrono::Utc::now().year();
            let mut old_count = 0u64;
            let mut stmt = self.conn.prepare("SELECT release_date FROM games WHERE release_date IS NOT NULL")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                let Ok(rd) = row else { continue; };
                if let Some(y) = rd.split('-').next().and_then(|s| s.trim().parse::<i32>().ok()) {
                    if y > 0 && y <= current_year - 20 {
                        old_count += 1;
                    }
                }
            }
            s.old_game_count = old_count;
        }

        // 去重游戏类型数
        {
            let mut genre_set = std::collections::HashSet::new();
            let mut stmt = self.conn.prepare("SELECT genres FROM games")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                let Ok(g) = row else { continue; };
                let genres: Vec<String> = serde_json::from_str(&g).unwrap_or_default();
                for genre in genres {
                    if !genre.is_empty() {
                        genre_set.insert(genre);
                    }
                }
            }
            s.distinct_genre_count = genre_set.len() as u64;
        }

        // 同一开发商最多游戏数
        {
            let mut dev_map: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
            let mut stmt = self.conn.prepare("SELECT developer FROM games WHERE developer IS NOT NULL AND developer != ''")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                let Ok(d) = row else { continue; };
                *dev_map.entry(d).or_insert(0) += 1;
            }
            s.max_dev_count = dev_map.values().copied().max().unwrap_or(0);
        }

        // 手账评价计数（成就 G-40 用）：review 字段非空且非空串
        s.review_written_count = self.conn.query_row(
            "SELECT COUNT(*) FROM reviews WHERE review IS NOT NULL AND review != ''",
            [], |r| r.get::<_, i64>(0),
        )? as u64;

        // 连续凌晨（0–5 点）游玩天数：窗口函数下推，
        // julianday(day) - ROW_NUMBER() 在连续日期段内恒等，按段计数取最大即最长连续天数
        s.night_streak = self.conn.query_row(
            "WITH d AS (SELECT DISTINCT day FROM play_stats_daily WHERE night_seconds > 0), \
             g AS (SELECT julianday(day) - ROW_NUMBER() OVER (ORDER BY day) AS grp FROM d), \
             c AS (SELECT COUNT(*) AS cnt FROM g GROUP BY grp) \
             SELECT COALESCE(MAX(cnt), 0) FROM c",
            [], |r| r.get::<_, i64>(0),
        )? as u64;

        // 某游戏间隔 ≥ 180 天后重玩：相邻两次游玩日期差由 LAG 窗口直接在 SQL 判定
        s.long_gap_replay = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM (\
               SELECT LAG(day) OVER (PARTITION BY game_id ORDER BY day) AS prev, day \
               FROM play_stats_daily) \
             WHERE prev IS NOT NULL AND julianday(day) - julianday(prev) >= 180)",
            [], |r| r.get::<_, i64>(0),
        )? != 0;

        // 库龄（首款入库）与距最后一次游玩的天数
        {
            let now = chrono::Utc::now();
            let first_add: Option<String> = self.conn.query_row(
                "SELECT MIN(added_at) FROM games", [], |r| r.get(0),
            )?;
            s.days_since_first_add = first_add
                .and_then(|v| chrono::DateTime::parse_from_rfc3339(&v).ok())
                .map(|t| (now - t.with_timezone(&chrono::Utc)).num_days().max(0) as u64)
                .unwrap_or(0);
            // 取汇总表最近一次「会话结束」时刻，比开始时刻更能代表真正的最后游玩时间
            let last_play: Option<String> = self.conn.query_row(
                "SELECT MAX(last_end) FROM play_stats_daily", [], |r| r.get(0),
            )?;
            s.days_since_last_play = last_play
                .and_then(|v| chrono::DateTime::parse_from_rfc3339(&v).ok())
                .map(|t| (now - t.with_timezone(&chrono::Utc)).num_days().max(0) as u64)
                .unwrap_or(0);
        }

        // 全局最长连续游玩天数（所有游戏日期的并集）：与 night_streak 同款的窗口函数下推
        s.longest_streak = self.conn.query_row(
            "WITH d AS (SELECT DISTINCT day FROM play_stats_daily), \
             g AS (SELECT julianday(day) - ROW_NUMBER() OVER (ORDER BY day) AS grp FROM d), \
             c AS (SELECT COUNT(*) AS cnt FROM g GROUP BY grp) \
             SELECT COALESCE(MAX(cnt), 0) FROM c",
            [], |r| r.get::<_, i64>(0),
        )? as u64;

        Ok(s)
    }

    /// 聚合每个游戏的成就检测统计
    ///
    /// **在库条目 + 已删除留档条目**一并纳入（2026-09-24 修订）。此前只扫 `games` 表，
    /// 于是被删除的游戏（其成就解锁记录与每日时长汇总都按设计留档）根本进不了返回集，
    /// 成就页既看不到它们、整体「已解锁」计数也漏算——表现得就像「删游戏把成就删了」。
    /// 与 `delete_game` / `insert_tombstone` / `reclaim_game_totals` 的「删除只移除库内条目、
    /// 历史与成就留档」语义对齐，这里补上消费端。
    ///
    /// 已删条目的名称与 HLTB 从**手账条目**（同名或英文名相同）回填——手账是独立模块、
    /// 不随游戏删除蒸发，故最可靠；手账也没有时退回墓碑里留档的原名。
    /// 已删条目 `status` 一律置 `"removed"`：它已不在库中，P-07「通关者」等依赖状态的成就
    /// 不应再对它结算，但它此前**已解锁**的记录照旧保留、照旧展示在成就页。
    pub fn get_per_game_achievement_stats(&self) -> Result<Vec<PerGameStats>> {
        // 0. 手账条目快照：给已删除游戏回填名称与 HLTB（按名字 / 英文名匹配，与
        //    find_review_id_by_game_name 同口径）。手账为空时照样走下面的兜底。
        let mut review_by_name: std::collections::HashMap<String, (String, Option<u64>, Option<u64>)> =
            std::collections::HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT name, name_en, hltb_main_story, hltb_completionist FROM reviews",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<i64>>(2)?.map(|v| v.max(0) as u64),
                    row.get::<_, Option<i64>>(3)?.map(|v| v.max(0) as u64),
                ))
            })?;
            for row in rows {
                let (name, name_en, hltb_main, hltb_comp) = row?;
                let entry = (name.clone(), hltb_main, hltb_comp);
                review_by_name.insert(crate::core::screenshot::match_key(&name), entry.clone());
                if let Some(en) = name_en.filter(|e| !e.trim().is_empty()) {
                    review_by_name.insert(crate::core::screenshot::match_key(&en), entry);
                }
            }
        }

        // 1. 游戏基本信息（在库）
        let mut stats_map: std::collections::HashMap<String, PerGameStats> = std::collections::HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, status, play_time_seconds, play_count, hltb_main_story, hltb_completionist, abandoned_at, last_played FROM games",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3).unwrap_or(0).max(0) as u64,
                    row.get::<_, i64>(4).unwrap_or(0).max(0) as u64,
                    row.get::<_, Option<i64>>(5)?.map(|v| v.max(0) as u64),
                    row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                ))
            })?;
            for row in rows {
                let (id, name, status, play_time, play_count, hltb_main, hltb_comp, abandoned_at, last_played) = row?;
                // RFC3339 同格式字符串可直接比较（弃坑后是否有新游玩）
                // 以 abandoned_at（最近一次弃坑时间）为准；不能用 updated_at（会被无关操作刷新）
                let replayed = status == "abandoned"
                    && last_played.is_some()
                    && abandoned_at.is_some()
                    && last_played.as_deref() > abandoned_at.as_deref();
                stats_map.insert(id.clone(), PerGameStats {
                    game_id: id,
                    game_name: name,
                    status,
                    play_time_seconds: play_time,
                    play_count,
                    hltb_main_story: hltb_main,
                    hltb_completionist: hltb_comp,
                    replayed_after_abandon: replayed,
                    ..Default::default()
                });
            }
        }

        // 1.5 已删除留档条目（墓碑）：补进统计集，让「删除不删成就」在界面上真正成立。
        //     ① 名称/HLTB 优先取自手账（不随游戏删除消失），退回墓碑原名；
        //     ② 累计时长/次数从 play_stats_daily 回填（games 行已不存在，取其当时累计值
        //        之来源即每日汇总），避免 P-02..P-05/P-16 这类时长成就的进度凭空归零；
        //     ③ 只补**确实留下痕迹**的条目：有时长汇总、或有成就解锁记录。
        //        纯墓碑（装过又删、从未玩过）不必出现在成就页，否则成就页会被空壳塞满。
        {
            let mut with_traces: std::collections::HashSet<String> = std::collections::HashSet::new();
            for table in ["play_history", "achievement_unlocks"] {
                // achievement_unlocks 的全局成就 game_id 为空串，天然被排除
                let mut stmt = self.conn.prepare(&format!(
                    "SELECT DISTINCT game_id FROM {} WHERE game_id <> ''",
                    table
                ))?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows {
                    with_traces.insert(row?);
                }
            }

            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.name,
                        (SELECT COALESCE(SUM(total_seconds), 0) FROM play_history d WHERE d.game_id = t.id),
                        (SELECT COALESCE(SUM(session_count), 0)  FROM play_history d WHERE d.game_id = t.id)
                 FROM game_tombstones t",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2).unwrap_or(0).max(0) as u64,
                    row.get::<_, i64>(3).unwrap_or(0).max(0) as u64,
                ))
            })?;
            for row in rows {
                let (id, tomb_name, total_seconds, session_count) = row?;
                if !with_traces.contains(&id) {
                    continue; // 装过又删、从未玩过、也无成就——留档但不占成就页
                }
                let review = review_by_name.get(&crate::core::screenshot::match_key(&tomb_name));
                let game_name = review
                    .map(|(n, _, _)| n.clone())
                    .unwrap_or_else(|| tomb_name.clone());
                let (hltb_main, hltb_comp) = review
                    .map(|(_, m, c)| (*m, *c))
                    .unwrap_or((None, None));
                stats_map.insert(id.clone(), PerGameStats {
                    game_id: id,
                    game_name,
                    status: GAME_STATUS_REMOVED.to_string(),
                    removed: true,
                    play_time_seconds: total_seconds,
                    play_count: session_count,
                    hltb_main_story: hltb_main,
                    hltb_completionist: hltb_comp,
                    ..Default::default()
                });
            }
        }

        // 2. 会话聚合：启动次数、单次最长（日汇总的 session_count/max_duration）
        {
            let mut stmt = self.conn.prepare(
                "SELECT game_id, COALESCE(SUM(session_count),0), COALESCE(MAX(max_duration),0) \
                 FROM play_stats_daily GROUP BY game_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1).unwrap_or(0).max(0) as u64,
                    row.get::<_, i64>(2).unwrap_or(0).max(0) as u64,
                ))
            })?;
            for row in rows {
                let (gid, count, max_dur) = row?;
                if let Some(stats) = stats_map.get_mut(&gid) {
                    stats.sessions_count = count;
                    stats.max_session_duration = max_dur;
                }
            }
        }

        // 3. 每日聚合：不同游玩日期、单日最长、最长连续
        {
            let mut stmt = self.conn.prepare(
                "SELECT game_id, day, SUM(total_seconds) as total \
                 FROM play_stats_daily GROUP BY game_id, day",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2).unwrap_or(0).max(0) as u64,
                ))
            })?;
            let mut day_map: std::collections::HashMap<String, Vec<(String, u64)>> = std::collections::HashMap::new();
            for row in rows {
                let (gid, day, total) = row?;
                day_map.entry(gid).or_default().push((day, total));
            }
            for (gid, mut days) in day_map {
                if let Some(stats) = stats_map.get_mut(&gid) {
                    days.sort();
                    stats.distinct_days = days.len() as u64;
                    stats.max_day_seconds = days.iter().map(|(_, t)| *t).max().unwrap_or(0);
                    let refs: Vec<&str> = days.iter().map(|(d, _)| d.as_str()).collect();
                    stats.longest_streak = Self::longest_streak(&refs);
                }
            }
        }

        // 4. 凌晨会话（0:00-4:59）游戏集合（night_seconds > 0 即当日存在凌晨游玩）
        {
            let mut stmt = self.conn.prepare(
                "SELECT DISTINCT game_id FROM play_stats_daily WHERE night_seconds > 0",
            )?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                let Ok(gid) = row else { continue; };
                if let Some(stats) = stats_map.get_mut(&gid) {
                    stats.night_session = true;
                }
            }
        }

        let mut result: Vec<PerGameStats> = stats_map.into_values().collect();
        result.sort_by(|a, b| a.game_id.cmp(&b.game_id));
        Ok(result)
    }

    /// 迁移：添加 HLTB 字段到旧数据库
    fn migrate_add_hltb_columns(&self) -> Result<()> {
        let columns_to_add = [
            ("hltb_main_story", "INTEGER"),
            ("hltb_main_extra", "INTEGER"),
            ("hltb_completionist", "INTEGER"),
        ];

        for (col_name, col_type) in &columns_to_add {
            if !self.has_column("games", col_name)? {
                tracing::info!("{} 字段不存在，正在添加...", col_name);
                self.conn.execute(
                    &format!("ALTER TABLE games ADD COLUMN {} {}", col_name, col_type),
                    [],
                )?;
                tracing::info!("已添加 {} 字段到 games 表", col_name);
            }
        }

        Ok(())
    }

    /// 迁移：添加 save_paths 字段到旧数据库
    fn migrate_add_save_paths_column(&self) -> Result<()> {
        if !self.has_column("games", "save_paths")? {
            tracing::info!("save_paths 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN save_paths TEXT DEFAULT '[]'",
                [],
            )?;
            tracing::info!("已添加 save_paths 字段到 games 表");
        }

        Ok(())
    }

    /// 迁移：添加 exe_version 字段到旧数据库
    fn migrate_add_exe_version_column(&self) -> Result<()> {
        if !self.has_column("games", "exe_version")? {
            tracing::info!("exe_version 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN exe_version TEXT",
                [],
            )?;
            tracing::info!("已添加 exe_version 字段到 games 表");
        }

        Ok(())
    }

    /// 迁移：添加 abandoned_at 字段到旧数据库
    /// 记录最近一次被标记为「弃坑」的时间，用于判断弃坑后是否重新游玩
    fn migrate_add_abandoned_at_column(&self) -> Result<()> {
        if !self.has_column("games", "abandoned_at")? {
            tracing::info!("abandoned_at 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN abandoned_at TEXT",
                [],
            )?;
            tracing::info!("已添加 abandoned_at 字段到 games 表");
        }
        Ok(())
    }

    /// 迁移：添加 exe 文件元数据缓存字段到旧数据库
    fn migrate_add_exe_metadata_columns(&self) -> Result<()> {
        if !self.has_column("games", "exe_modified_at")? {
            tracing::info!("exe_modified_at 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN exe_modified_at INTEGER",
                [],
            )?;
            tracing::info!("已添加 exe_modified_at 字段到 games 表");
        }

        if !self.has_column("games", "exe_file_size")? {
            tracing::info!("exe_file_size 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN exe_file_size INTEGER",
                [],
            )?;
            tracing::info!("已添加 exe_file_size 字段到 games 表");
        }

        Ok(())
    }

    /// 迁移：添加来源平台字段到旧数据库
    ///
    /// `platform` 决定启动方式与截图策略（local=直接 spawn / steam·epic=URI 交由客户端拉起），
    /// `platform_id` 存平台侧标识（Steam=appid，Epic=`CatalogNamespace:CatalogItemId:AppName`）。
    ///
    /// 默认 `'local'`，保证既有条目语义不变——老库升级后行为与升级前完全一致。
    fn migrate_add_platform_columns(&self) -> Result<()> {
        if !self.has_column("games", "platform")? {
            tracing::info!("platform 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN platform TEXT DEFAULT 'local'",
                [],
            )?;
            tracing::info!("已添加 platform 字段到 games 表");
        }

        if !self.has_column("games", "platform_id")? {
            tracing::info!("platform_id 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN platform_id TEXT",
                [],
            )?;
            tracing::info!("已添加 platform_id 字段到 games 表");
        }

        // 防御性回填：ALTER ADD COLUMN 的 DEFAULT 只对后续插入生效，
        // 显式补齐历史行的 NULL/空值，避免下游按空串走错分支。
        self.conn.execute(
            "UPDATE games SET platform = 'local' WHERE platform IS NULL OR platform = ''",
            [],
        )?;

        Ok(())
    }

    /// 迁移：添加自定义启动参数字段到旧数据库（0.8.3）
    ///
    /// 起因：《寂静岭 f》这类游戏必须带 `-savetouserdir` 才能启动（让存档写进用户目录），
    /// 而 bat 启动器能跑、Game Vault 直接 spawn exe 会失败——只差这一个开关。
    ///
    /// 不设 DEFAULT：NULL 与空串在 `core::launcher` 侧统一按「无参数」处理，
    /// 老库升级后启动行为与升级前逐字节一致（此列只影响显式填过参数的条目）。
    fn migrate_add_launch_args_column(&self) -> Result<()> {
        if !self.has_column("games", "launch_args")? {
            tracing::info!("launch_args 字段不存在，正在添加...");
            self.conn.execute(
                "ALTER TABLE games ADD COLUMN launch_args TEXT",
                [],
            )?;
            tracing::info!("已添加 launch_args 字段到 games 表");
        }
        Ok(())
    }

    /// 迁移：启用 WAL 日志模式
    /// journal_mode 是数据库的持久属性（写入文件头），重复执行无副作用。
    /// 意义：清理过期明细等批量写操作不再独占写锁阻塞前台统计查询。
    fn migrate_enable_wal(&self) -> Result<()> {
        let mode: String = self.conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        tracing::info!("数据库日志模式: {}", mode);
        // NORMAL：崩溃时最多丢失最后一个 checkpoint 之后的写入，
        // 但免去每次提交 fsync，写入频繁时明显更快（游玩时长不值得用 fsync 换）
        let _ = self.conn.execute("PRAGMA synchronous = NORMAL", [])?;
        Ok(())
    }

    /// 迁移：拆掉 play_sessions 的外键级联（0.7.7）
    ///
    /// 旧表带 `ON DELETE CASCADE`（且 `PRAGMA foreign_keys=ON` 常开），删游戏时数据库会
    /// **连带删掉该游戏的全部逐场明细**——与「删除游戏不删记录」的语义冲突，也让
    /// `get_play_sessions`（游玩记录）在删除后凭空少掉一截。
    /// SQLite 不能 ALTER 外键，只能重建表：新建无外键同构表 → 复制行 → 换名 → 重建索引。
    /// 幂等：以 `pragma_foreign_key_list` 为准，无外键即返回；另记 settings 标记便于排查。
    fn migrate_detach_session_fk(&self) -> Result<()> {
        const FLAG: &str = "session_detach_v1_done";
        let has_fk: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM pragma_foreign_key_list('play_sessions')",
            [],
            |r| r.get(0),
        )?;
        if has_fk == 0 {
            return Ok(());
        }

        // 注意：PRAGMA foreign_keys 在事务内是 no-op，必须在 BEGIN 之前切换。
        //
        // 用 RAII 事务替代原先手写的 BEGIN/COMMIT（2026-09-23）：原写法把
        // "关外键 → 建表 → 换名 → 提交 → 开外键"整段塞进一个 execute_batch，
        // 中途失败时**既不回滚、也不恢复 PRAGMA**，连接会停在外键关闭 + 事务未提交的
        // 脏状态 —— 此后所有写入都被卷进那个未决事务里，行为不可预期。
        self.conn.execute_batch("PRAGMA foreign_keys = OFF;")?;

        let migrated = self.with_transaction(|| {
            self.conn.execute_batch(
                "CREATE TABLE play_sessions_detached (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     game_id TEXT NOT NULL,
                     start_time TEXT NOT NULL,
                     end_time TEXT,
                     duration_seconds INTEGER NOT NULL
                 );
                 INSERT INTO play_sessions_detached (id, game_id, start_time, end_time, duration_seconds)
                     SELECT id, game_id, start_time, end_time, duration_seconds FROM play_sessions;
                 DROP TABLE play_sessions;
                 ALTER TABLE play_sessions_detached RENAME TO play_sessions;
                 CREATE INDEX IF NOT EXISTS idx_play_sessions_game_id ON play_sessions(game_id);
                 CREATE INDEX IF NOT EXISTS idx_play_sessions_start_time ON play_sessions(start_time);",
            )?;
            Ok(())
        });

        // 无论成败都必须把外键开关恢复原状（PRAGMA 无法在事务内切换，故置于事务之外）
        let restored = self.conn.execute_batch("PRAGMA foreign_keys = ON;");
        migrated?;
        restored?;

        let kept: i64 = self.conn.query_row("SELECT COUNT(*) FROM play_sessions", [], |r| r.get(0))?;
        tracing::info!(
            "已拆除逐场明细的外键级联：保留 {} 条明细，此后删除游戏不再连明细一起删",
            kept
        );
        self.set_setting(FLAG, "1")?;
        Ok(())
    }

    /// 迁移：创建游玩时长预聚合表
    /// - play_stats_daily：日粒度，统计页 / 热力图 / 成就的历史底座，永久保留
    /// - play_stats_hourly：时段粒度（游戏 × 小时 × 星期），供时段热力图与深夜类成就
    ///
    /// 两张表均按「会话开始时刻」整段归入对应桶，与原有 DATE(start_time) 口径完全一致
    fn migrate_create_play_stats_tables(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS play_stats_daily (
                day             TEXT NOT NULL,
                game_id         TEXT NOT NULL,
                total_seconds   INTEGER NOT NULL DEFAULT 0,
                dropped_seconds INTEGER NOT NULL DEFAULT 0,
                session_count   INTEGER NOT NULL DEFAULT 0,
                max_duration    INTEGER NOT NULL DEFAULT 0,
                night_seconds   INTEGER NOT NULL DEFAULT 0,
                dawn_seconds    INTEGER NOT NULL DEFAULT 0,
                daytime_seconds INTEGER NOT NULL DEFAULT 0,
                first_start     TEXT,
                last_end        TEXT,
                PRIMARY KEY (day, game_id)
            ) WITHOUT ROWID;

            CREATE TABLE IF NOT EXISTS play_stats_hourly (
                game_id       TEXT NOT NULL,
                hour          INTEGER NOT NULL,
                weekday       INTEGER NOT NULL,
                total_seconds INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (game_id, hour, weekday)
            ) WITHOUT ROWID;

            CREATE INDEX IF NOT EXISTS idx_play_stats_daily_day ON play_stats_daily(day);
            CREATE INDEX IF NOT EXISTS idx_play_stats_hourly_slot ON play_stats_hourly(hour, weekday);",
        )?;
        Ok(())
    }

    /// 一次性迁移：历史明细按现行规则重分级（短会话合并或清除）
    ///
    /// 规则落地前的旧数据里短会话都是独立成行的，会污染 play_count 与统计。
    /// 本迁移按时间正序重放全部明细：
    /// - 时长 ≥ 阈值：保留
    /// - 时长不足且距保留列表中同游戏最近一条结束 ≤ 合并窗口：并入该条，删除自身
    /// - 其余：删除自身
    ///
    /// 被并入/删除的时长仍累计进日汇总（dropped_seconds），保证
    /// SUM(play_stats_daily.total_seconds) 与 SUM(games.play_time_seconds) 恒等。
    /// 通过 settings 表标记，只执行一次；之后新写入的数据本就走新规则。
    fn migrate_regrade_historical_sessions(&self) -> Result<()> {
        const FLAG_KEY: &str = "session_regrade_v1_done";
        if self.get_setting(FLAG_KEY)?.is_some() {
            return Ok(());
        }

        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch("DELETE FROM play_stats_daily; DELETE FROM play_stats_hourly;")?;

        // 拉取全部明细按时间正序，重放合并/丢弃判定
        let mut stmt = tx.prepare(
            "SELECT id, game_id, start_time, end_time, duration_seconds \
             FROM play_sessions ORDER BY start_time ASC, id ASC",
        )?;
        let rows: Vec<(i64, String, String, Option<String>, i64)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        // 保留列表中同游戏最近一条：id、end_time、duration（合并时累加并更新）
        let mut kept: std::collections::HashMap<String, (i64, String, u64)> =
            std::collections::HashMap::new();

        for (row_id, game_id, start_time, end_time, duration) in rows {
            let dur = duration.max(0) as u64;
            let end = end_time.unwrap_or_else(|| start_time.clone());
            let buckets = SessionBuckets::from_rfc3339(&start_time);

            if dur >= SESSION_MIN_DURATION_SECS {
                // 达标会话：原样保留并计入汇总
                if let Some(b) = &buckets {
                    Self::apply_to_daily(&tx, b, &b.day, &game_id, dur, 0, 1, dur, &start_time, &end)?;
                    Self::apply_to_hourly(&tx, &game_id, b.hour, b.weekday, dur)?;
                }
                kept.insert(game_id, (row_id, end, dur));
                continue;
            }

            // 短会话：尝试并入同游戏最近一条已保留会话
            let mut merged = false;
            if let Some((kept_id, kept_end, kept_dur)) = kept.get(&game_id) {
                let gap = chrono::DateTime::parse_from_rfc3339(&start_time)
                    .ok()
                    .and_then(|s| {
                        chrono::DateTime::parse_from_rfc3339(kept_end)
                            .ok()
                            .map(|e| (s - e).num_seconds())
                    })
                    .unwrap_or(i64::MAX);
                if (0..=SESSION_MERGE_WINDOW_SECS).contains(&gap) {
                    let new_total = *kept_dur + dur;
                    tx.execute(
                        "UPDATE play_sessions SET duration_seconds = ?1, end_time = ?2 WHERE id = ?3",
                        params![new_total as i64, end, kept_id],
                    )?;
                    // 汇总：时长并入（dropped 标记），单次最长按合并后总时长刷新
                    if let Some(b) = &buckets {
                        Self::apply_to_daily(
                            &tx, b, &b.day, &game_id, dur, dur, 0, new_total, &start_time, &end,
                        )?;
                        Self::apply_to_hourly(&tx, &game_id, b.hour, b.weekday, dur)?;
                    }
                    kept.insert(game_id.clone(), (*kept_id, end.clone(), new_total));
                    merged = true;
                }
            }

            if !merged {
                // 无法并入：清除明细，但时长仍计入当日汇总（dropped）
                if let Some(b) = &buckets {
                    Self::apply_to_daily(
                        &tx, b, &b.day, &game_id, dur, dur, 0, 0, &start_time, &end,
                    )?;
                    Self::apply_to_hourly(&tx, &game_id, b.hour, b.weekday, dur)?;
                }
            }
            tx.execute("DELETE FROM play_sessions WHERE id = ?1", params![row_id])?;
        }

        // play_count 与保留明细行数对齐（历史每行都曾 +1，删行后需同步回减）
        tx.execute_batch(
            "UPDATE games SET play_count = (SELECT COUNT(*) FROM play_sessions \
             WHERE play_sessions.game_id = games.id)",
        )?;

        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, '1') ON CONFLICT(key) DO UPDATE SET value = '1'",
            params![FLAG_KEY],
        )?;
        tx.commit()?;
        tracing::info!("历史游玩明细已按现行规则重分级（合并/清除短会话）");
        Ok(())
    }

    /// 预聚合表为空时从明细全量回填（建表后的首次初始化）
    /// 失败只记日志、不阻断启动——预聚合表损坏不影响主流程，可用 rebuild_play_stats 重来
    fn rebuild_play_stats_if_empty(&self) -> Result<()> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM play_stats_daily", [], |r| r.get(0),
        )?;
        if count == 0 {
            match self.rebuild_play_stats() {
                Ok(()) => tracing::info!("预聚合表已从历史明细初始化"),
                Err(e) => tracing::error!("预聚合表初始化失败（不影响启动）: {}", e),
            }
        }
        Ok(())
    }

    /// 从 play_sessions 全量重算预聚合表
    /// 注意：明细被保留策略清理后，超出保留期的历史无法再由此重算
    pub fn rebuild_play_stats(&self) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch("DELETE FROM play_stats_daily; DELETE FROM play_stats_hourly;")?;

        let mut stmt = tx.prepare(
            "SELECT game_id, start_time, end_time, duration_seconds FROM play_sessions ORDER BY start_time",
        )?;
        let rows: Vec<(String, String, Option<String>, i64)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        for (game_id, start_time, end_time, duration) in rows {
            let dur = duration.max(0) as u64;
            if let Some(b) = SessionBuckets::from_rfc3339(&start_time) {
                let end = end_time.unwrap_or_else(|| start_time.clone());
                // 回填时全部视为独立会话：历史数据无法还原哪些短会话曾被合并
                Self::apply_to_daily(
                    &tx, &b, &b.day, &game_id, dur, 0, 1, dur, &start_time, &end,
                )?;
                Self::apply_to_hourly(&tx, &game_id, b.hour, b.weekday, dur)?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// 把一次会话累加进日粒度汇总表
    /// total 含被合并/丢弃的短会话时长，session_count 只记独立成条的会话，
    /// dropped 记录未独立成条的时长，用于核对 total 与 games.play_time_seconds 的一致性。
    /// bucket 由调用方解析好传入（调用方同时还要用它决定是否跳过写汇总），避免重复解析时间。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_to_daily(
        conn: &Connection,
        bucket: &SessionBuckets,
        day: &str,
        game_id: &str,
        total: u64,
        dropped: u64,
        sessions: u32,
        max_duration: u64,
        start_time: &str,
        end_time: &str,
    ) -> rusqlite::Result<()> {
        // 会话整段归入开始时刻所处时段，与原有成就判定口径一致
        let (night, dawn, daytime) = (
            if bucket.is_night { total } else { 0 },
            if bucket.is_dawn { total } else { 0 },
            if bucket.is_daytime { total } else { 0 },
        );
        conn.execute(
            "INSERT INTO play_stats_daily \
             (day, game_id, total_seconds, dropped_seconds, session_count, max_duration, \
              night_seconds, dawn_seconds, daytime_seconds, first_start, last_end) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
             ON CONFLICT(day, game_id) DO UPDATE SET \
               total_seconds   = total_seconds + excluded.total_seconds, \
               dropped_seconds = dropped_seconds + excluded.dropped_seconds, \
               session_count   = session_count + excluded.session_count, \
               max_duration    = MAX(max_duration, excluded.max_duration), \
               night_seconds   = night_seconds + excluded.night_seconds, \
               dawn_seconds    = dawn_seconds + excluded.dawn_seconds, \
               daytime_seconds = daytime_seconds + excluded.daytime_seconds, \
               first_start     = COALESCE(MIN(first_start, excluded.first_start), excluded.first_start), \
               last_end        = COALESCE(MAX(last_end, excluded.last_end), excluded.last_end)",
            params![
                day,
                game_id,
                total as i64,
                dropped as i64,
                sessions as i64,
                max_duration as i64,
                night as i64,
                dawn as i64,
                daytime as i64,
                start_time,
                end_time,
            ],
        )?;
        Ok(())
    }

    /// 把一次会话累加进时段粒度汇总表
    pub(crate) fn apply_to_hourly(
        conn: &Connection,
        game_id: &str,
        hour: u32,
        weekday: u32,
        total: u64,
    ) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT INTO play_stats_hourly (game_id, hour, weekday, total_seconds) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(game_id, hour, weekday) DO UPDATE SET \
               total_seconds = total_seconds + excluded.total_seconds",
            params![game_id, hour as i64, weekday as i64, total as i64],
        )?;
        Ok(())
    }
}

/// 会话在各统计维度上的归属（本地时区；口径与原有 strftime 系列 SQL 一致）
pub struct SessionBuckets {
    /// 本地日期 YYYY-MM-DD
    pub day: String,
    /// 本地小时 0-23
    pub hour: u32,
    /// 0=周日 … 6=周六（与 SQLite strftime('%w') 一致）
    pub weekday: u32,
    /// 深夜：0-4 点
    pub is_night: bool,
    /// 清晨：5-7 点
    pub is_dawn: bool,
    /// 白天：9-17 点
    pub is_daytime: bool,
}

impl SessionBuckets {
    /// 从 RFC3339 时间戳解析；解析失败返回 None，调用方应跳过统计而非写入脏数据
    pub fn from_rfc3339(start_time: &str) -> Option<Self> {
        let dt = chrono::DateTime::parse_from_rfc3339(start_time).ok()?;
        let local = dt.with_timezone(&chrono::Local);
        let hour = local.hour();
        Some(Self {
            day: local.format("%Y-%m-%d").to_string(),
            hour,
            weekday: local.weekday().num_days_from_sunday(),
            is_night: hour <= 4,
            is_dawn: (5..=7).contains(&hour),
            is_daytime: (9..=17).contains(&hour),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 平台字段（0.8.0）：默认 local、平台条目写入/读回往返、列存在、迁移幂等、历史 NULL 回填。
    #[test]
    fn platform_columns_roundtrip_and_default() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // 1. 迁移后列必须存在（老库升级路径的基石）
        assert!(db.has_column("games", "platform").unwrap(), "platform 列缺失");
        assert!(db.has_column("games", "platform_id").unwrap(), "platform_id 列缺失");

        // 2. Game::new 默认必须是 local（既有行为不变）
        let mut local = Game::new("Celeste".to_string());
        local.id = "g-local".to_string();
        local.install_path = Some("H:\\Celeste".to_string());
        db.upsert_game(&local).unwrap();
        let got = db.get_game_by_id("g-local").unwrap().expect("local 条目应存在");
        assert_eq!(got.platform, "local");
        assert!(got.platform_id.is_none());

        // 3. Epic 条目写入 → 读回（走 GAME_COLUMNS，索引对齐一并验证）
        let epic_id = "g-epic";
        let epic_pid = "45e7cf3c49054f2fb20b673d9b0ae69e:f08663635fd84c33bfc62ea3bac000e6:818447bb519b46d48d365d5753362796";
        let mut epic = Game::new("Sonic Mania".to_string());
        epic.id = epic_id.to_string();
        epic.platform = "epic".to_string();
        epic.platform_id = Some(epic_pid.to_string());
        epic.install_path = Some("H:\\SonicMania".to_string());
        db.upsert_game(&epic).unwrap();
        let got = db.get_game_by_id(epic_id).unwrap().expect("epic 条目应存在");
        assert_eq!(got.platform, "epic");
        assert_eq!(got.platform_id.as_deref(), Some(epic_pid));

        // 4. get_games 列表查询同样带上平台字段
        let all = db.get_games(&GameFilter::default()).unwrap();
        let listed = all.iter().find(|g| g.id == epic_id).expect("列表应含 epic 条目");
        assert_eq!(listed.platform, "epic");

        // 5. update_game 往返（改名不改平台）
        let mut renamed = got.clone();
        renamed.name = "Sonic Mania Plus".to_string();
        db.update_game(&renamed).unwrap();
        let after = db.get_game_by_id(epic_id).unwrap().unwrap();
        assert_eq!(after.name, "Sonic Mania Plus");
        assert_eq!(after.platform, "epic");
        assert_eq!(after.platform_id.as_deref(), Some(epic_pid));

        // 6. 迁移幂等：重复执行无副作用
        db.migrate_add_platform_columns().unwrap();
        db.migrate_add_platform_columns().unwrap();
        assert!(db.has_column("games", "platform").unwrap());
    }

    /// 启动参数（0.8.3）：默认 None、写入/读回往返、空白串归一、
    /// update_game 清空、upsert 的 COALESCE 不抹掉手填值、迁移幂等。
    ///
    /// 重点在**列对齐**：launch_args 是 GAME_COLUMNS 的最后一列（索引 28），
    /// 一旦列顺序或占位符写错，这里会立刻炸，而不是等到线上点启动才发现。
    #[test]
    fn launch_args_roundtrip_and_coalesce() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // 1. 迁移后列必须存在（老库升级路径的基石）
        assert!(db.has_column("games", "launch_args").unwrap(), "launch_args 列缺失");

        // 2. Game::new 默认无参数 —— 既有游戏启动行为不变的保证
        let mut game = Game::new("SILENT HILL f".to_string());
        game.id = "g-shf".to_string();
        game.exe_path = Some("G:\\SHF\\SHf.exe".to_string());
        db.upsert_game(&game).unwrap();
        let got = db.get_game_by_id("g-shf").unwrap().expect("条目应存在");
        assert!(got.launch_args.is_none(), "新条目不应带启动参数");

        // 3. 写入 → 读回（get_game_by_id 走 GAME_COLUMNS，验证索引对齐）
        let mut with_args = got.clone();
        with_args.launch_args = Some("-savetouserdir".to_string());
        db.update_game(&with_args).unwrap();
        assert_eq!(
            db.get_game_by_id("g-shf").unwrap().unwrap().launch_args.as_deref(),
            Some("-savetouserdir")
        );

        // 4. 列表查询同样带出（与 get_game_by_id 共用 GAME_COLUMNS）
        let listed = db.get_games(&GameFilter::default()).unwrap();
        let row = listed.iter().find(|g| g.id == "g-shf").expect("列表应含该条目");
        assert_eq!(row.launch_args.as_deref(), Some("-savetouserdir"));

        // 5. update_game 传 None 可清空 —— 前端清空输入框的落库路径
        let mut cleared = with_args.clone();
        cleared.launch_args = None;
        db.update_game(&cleared).unwrap();
        assert!(db.get_game_by_id("g-shf").unwrap().unwrap().launch_args.is_none());

        // 6. upsert 的 COALESCE：平台扫描重导入（不带参数）不得抹掉手填参数
        db.update_game(&with_args).unwrap();
        let mut rescan = Game::new("SILENT HILL f".to_string());
        rescan.id = "g-shf".to_string();
        rescan.exe_path = Some("G:\\SHF\\SHf.exe".to_string());
        rescan.platform = "steam".to_string();
        db.upsert_game(&rescan).unwrap();
        assert_eq!(
            db.get_game_by_id("g-shf").unwrap().unwrap().launch_args.as_deref(),
            Some("-savetouserdir"),
            "upsert 的 COALESCE 应保留已有启动参数"
        );

        // 7. 空白串在读取侧归一为 None（老库或手工 SQL 写进的 ""/"  " 一律按无参数处理）
        db.conn
            .execute("UPDATE games SET launch_args = '   ' WHERE id = 'g-shf'", [])
            .unwrap();
        assert!(db.get_game_by_id("g-shf").unwrap().unwrap().launch_args.is_none());

        // 8. 迁移幂等
        db.migrate_add_launch_args_column().unwrap();
        db.migrate_add_launch_args_column().unwrap();
        assert!(db.has_column("games", "launch_args").unwrap());
    }

    /// 平台迁移回填：历史行 platform 为 NULL/空串时必须被补齐为 'local'，
    /// 否则下游会按空串走错分支（既非 local 也非平台）。
    #[test]
    fn platform_backfill_null_and_empty_to_local() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        db.conn
            .execute(
                "INSERT INTO games (id, name, added_at, platform) VALUES ('n1', 'NullGame', '2026-01-01', NULL)",
                [],
            )
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO games (id, name, added_at, platform) VALUES ('n2', 'EmptyGame', '2026-01-01', '')",
                [],
            )
            .unwrap();

        db.migrate_add_platform_columns().unwrap();

        for id in ["n1", "n2"] {
            let p: String = db
                .conn
                .query_row("SELECT platform FROM games WHERE id = ?1", params![id], |r| r.get(0))
                .unwrap();
            assert_eq!(p, "local", "历史行 {} 应回填为 local", id);
        }
    }

    /// 墓碑认领闭环（2026-09-06）：删除留档 → 按 名字+exe文件名（大小写/空格不敏感）命中 →
    /// 复用旧 id 入库 → 从预聚合回填累计时长/次数；exe 文件名不同则防误接；认领后墓碑清除。
    #[test]
    fn tombstone_reclaim_roundtrip() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // 造一个"已删除"的游戏：先入库再删除（delete_game 只删 games 行，汇总留档）
        let old_id = uuid::Uuid::new_v4().to_string();
        let mut game = Game::new("The Witcher 3".to_string());
        game.id = old_id.clone();
        game.exe_name = Some("witcher3.exe".to_string());
        db.upsert_game(&game).unwrap();
        db.delete_game(&old_id).unwrap();

        // 历史汇总留档（模拟该游戏玩过 7200 秒 / 3 次）
        db.conn
            .execute_batch(&format!(
                "INSERT INTO play_stats_daily (day, game_id, total_seconds, session_count)
                 VALUES ('2026-09-01', '{}', 7200, 3);",
                old_id
            ))
            .unwrap();

        // 删除时写墓碑（命令层在 delete_game 中调用，此处直调）
        db.insert_tombstone(
            &old_id,
            &game.name,
            game.name_en.as_deref(),
            game.exe_name.as_deref(),
            "2026-09-06T00:00:00Z",
        )
        .unwrap();

        // 重装命中：名字大小写/首尾空格不同也应认领
        let found = db
            .find_tombstone_for_reclaim("  the witcher 3 ", Some("WITCHER3.EXE"))
            .unwrap();
        assert_eq!(found.as_deref(), Some(old_id.as_str()));

        // 误接防御：同名但 exe 文件名不同 → 双键不命中（兜底是否可用由命令层按「库中无同名」判定）
        let wrong = db
            .find_tombstone_for_reclaim("The Witcher 3", Some("other.exe"))
            .unwrap();
        assert!(wrong.is_none(), "同名不同 exe 不应认领，防止偷走历史");

        // 认领：复用旧 id 入库 + 从预聚合回填累计
        let mut new_game = Game::new("The Witcher 3".to_string());
        new_game.id = old_id.clone(); // 模拟命令层认领赋值
        new_game.exe_name = Some("witcher3.exe".to_string());
        db.upsert_game(&new_game).unwrap();
        // 与命令层 add_game_manual 认领分支一一对应：认领成功即清墓碑，防止下次重装误接同一份历史
        db.remove_tombstone(&old_id).unwrap();
        db.reclaim_game_totals(&old_id).unwrap();

        let (seconds, count): (u64, u32) = db
            .conn
            .query_row(
                "SELECT play_time_seconds, play_count FROM games WHERE id = ?1",
                params![old_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(seconds, 7200, "累计时长应从预聚合回填");
        assert_eq!(count, 3, "游玩次数应从预聚合回填");

        // 认领后墓碑已清除，再次查找应落空
        let again = db
            .find_tombstone_for_reclaim("The Witcher 3", Some("witcher3.exe"))
            .unwrap();
        assert!(again.is_none(), "认领成功后墓碑应被清除");
    }

    /// 删除游戏不删成就（2026-09-24）：条目移除后，其历史解锁必须仍能从统计集里读到。
    ///
    /// 修复前 `get_per_game_achievement_stats` 只扫 `games` 表，被删游戏的 id 根本不在
    /// 返回集里 → 成就页看不到它、整体「已解锁」计数也漏算，表现得就像「删游戏把成就删了」。
    /// 本测试钉住三条：① 已删条目进得了统计集且带 removed 标记；
    /// ② 名称/HLTB 从手账（含英文名）回填，手账缺失时退回墓碑原名；
    /// ③ 从未玩过、也无解锁痕迹的纯墓碑不进统计集（否则成就页被空壳塞满）。
    #[test]
    fn deleted_game_achievements_stay_visible() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // ── 已删游戏 A：有成就 + 有时长，手账里有同名条目（HLTB 应回填）
        let a_id = uuid::Uuid::new_v4().to_string();
        let mut game_a = Game::new("Mafia: The Old Country".to_string());
        game_a.id = a_id.clone();
        db.upsert_game(&game_a).unwrap();
        db.delete_game(&a_id).unwrap();
        db.insert_tombstone(&a_id, &game_a.name, None, None, "2026-09-10T00:00:00Z")
            .unwrap();
        db.conn
            .execute_batch(&format!(
                "INSERT INTO play_stats_daily (day, game_id, total_seconds, session_count, max_duration)
                     VALUES ('2026-09-01', '{0}', 7200, 3, 3600);
                 INSERT INTO achievement_unlocks (achievement_id, game_id, unlocked_at)
                     VALUES ('p01_1', '{0}', '2026-09-01T00:00:00Z');",
                a_id
            ))
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO reviews (id, name, name_en, hltb_main_story, hltb_completionist, added_at)
                 VALUES ('rv-a', '四海兄弟：故乡', 'Mafia: The Old Country', 780, 1560, '2026-08-01')",
                [],
            )
            .unwrap();

        // ── 已删游戏 B：只有纯墓碑（从没玩过、无成就）→ 不应进统计集
        let b_id = uuid::Uuid::new_v4().to_string();
        let mut game_b = Game::new("Never Played Removed".to_string());
        game_b.id = b_id.clone();
        db.upsert_game(&game_b).unwrap();
        db.delete_game(&b_id).unwrap();
        db.insert_tombstone(&b_id, &game_b.name, None, None, "2026-09-10T00:00:00Z")
            .unwrap();

        // ── 在库游戏 C：回归保障，别把在库条目弄丢
        let c_id = uuid::Uuid::new_v4().to_string();
        let mut game_c = Game::new("Still In Library".to_string());
        game_c.id = c_id.clone();
        db.upsert_game(&game_c).unwrap();

        let stats = db.get_per_game_achievement_stats().unwrap();
        let find = |id: &str| stats.iter().find(|s| s.game_id == id);

        // ① 已删 A 进得了统计集，且标记为 removed
        let a = find(&a_id).expect("已删除游戏的成就统计必须仍在返回集里（删除不删成就）");
        assert!(a.removed, "已删除条目应带 removed 标记");
        assert_eq!(a.status, GAME_STATUS_REMOVED);
        assert_eq!(a.play_time_seconds, 7200, "累计时长应从每日汇总回填");
        assert_eq!(a.sessions_count, 3);
        assert_eq!(a.max_session_duration, 3600);

        // ② 名称走手账中文名，HLTB 从手账回填（成就页 P-08/P-09 的目标值才有意义）
        assert_eq!(a.game_name, "四海兄弟：故乡", "名称应优先取手账条目");
        assert_eq!(a.hltb_main_story, Some(780));
        assert_eq!(a.hltb_completionist, Some(1560));

        // ③ 纯墓碑不进统计集；在库条目照旧在
        assert!(find(&b_id).is_none(), "从未玩过、无痕迹的纯墓碑不应占成就页");
        assert!(find(&c_id).is_some(), "在库条目不得被误伤");

        // 汇总层：已删条目的解锁照旧计入，成就页因此不再漏算
        let summary = crate::core::AchievementEngine::get_summary(&db).unwrap();
        let a_summary = summary
            .per_game
            .iter()
            .find(|g| g.game_id == a_id)
            .expect("已删除条目应出现在成就汇总里");
        assert!(a_summary.removed, "汇总里的已删条目要带 removed 标记给前端");
        assert!(
            a_summary.achievements.iter().any(|x| x.unlocked),
            "已删除条目此前解锁的成就必须仍显示为已解锁"
        );

        // ④ 已删条目不再参与结算：直接调 evaluate 不应补发新解锁
        let before = db.get_achievement_unlocks().unwrap().len();
        let events = crate::core::AchievementEngine::evaluate(&db).unwrap();
        let new_for_a = events.iter().any(|e| e.game_id.as_deref() == Some(a_id.as_str()));
        assert!(!new_for_a, "已删除条目不应被补发新成就（时长是从汇总回填的展示值）");
        let _ = before;
    }

    /// 删除游戏不删记录（2026-09-10）：条目移除后历史不得从统计里消失。
    /// ① 时长排行仍列出它（名字走墓碑还原，is_removed=true）；
    /// ② 总时长不随删除缩水，且不缺明细的库内条目也不会被少算（双账本取大）；
    /// ③ 无墓碑的孤儿历史（老数据）也要在榜上，绝不静默丢时长；
    /// ④ 重装认领（id 回库 + 墓碑清除）后由活条目分支供应，不得重复计数。
    #[test]
    fn removed_game_history_survives_deletion() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // 库内活条目：1 小时，走正常写入链路（games 与 play_stats_daily 同事务双写）
        let alive_id = uuid::Uuid::new_v4().to_string();
        let mut alive = Game::new("在库游戏".to_string());
        alive.id = alive_id.clone();
        alive.exe_name = Some("alive.exe".to_string());
        db.upsert_game(&alive).unwrap();
        db.add_play_session(&alive_id, "2026-09-05T20:00:00+08:00", 3600).unwrap();

        // 已删除条目：games 无行，历史留档在 play_stats_daily，名字靠墓碑记住
        let gone_id = uuid::Uuid::new_v4().to_string();
        db.conn
            .execute_batch(&format!(
                "INSERT INTO play_stats_daily
                    (day, game_id, total_seconds, session_count, last_end)
                 VALUES ('2026-09-05', '{gone_id}', 46754, 17,
                         '2026-09-06T04:53:45.540138500+00:00');"
            ))
            .unwrap();
        db.insert_tombstone(
            &gone_id,
            "Mafia: The Old Country",
            None,
            Some("MafiaTheOldCountry.exe"),
            "2026-09-10T00:00:00Z",
        )
        .unwrap();

        // 只存在于 games 的累计值（备份导入的老条目，预聚合表里没有明细）
        let imported_id = uuid::Uuid::new_v4().to_string();
        let mut imported = Game::new("备份导入的游戏".to_string());
        imported.id = imported_id.clone();
        imported.play_time_seconds = 900;
        db.upsert_game(&imported).unwrap();

        let stats = db.get_play_stats(20).unwrap();
        assert_eq!(stats.len(), 3, "已移除条目仍应在榜上（与两个在库条目并列）");
        assert_eq!(stats[0].game_id, gone_id, "13 小时应排第一");
        assert_eq!(stats[0].game_name, "Mafia: The Old Country", "名字应从墓碑还原");
        assert_eq!(stats[0].total_seconds, 46754);
        assert_eq!(stats[0].play_count, 17);
        assert!(stats[0].is_removed, "已移除条目应带标记");
        assert_eq!(stats[1].game_id, alive_id);
        assert!(!stats[1].is_removed, "库内活条目不应带标记");
        assert_eq!(stats[1].total_seconds, 3600);
        assert_eq!(stats[2].game_id, imported_id, "只在 games 有累计值的条目按库内累计上榜");
        assert_eq!(stats[2].total_seconds, 900);

        assert_eq!(
            db.get_total_play_time().unwrap(),
            3600 + 46754 + 900,
            "总时长不随删除缩水，也不漏算只在 games 有累计值的条目"
        );

        // 无墓碑的孤儿历史（墓碑机制上线前的删除）同样保留，用兜底名
        let legacy_id = uuid::Uuid::new_v4().to_string();
        db.conn
            .execute_batch(&format!(
                "INSERT INTO play_stats_daily (day, game_id, total_seconds, session_count)
                 VALUES ('2026-08-01', '{legacy_id}', 1800, 1);"
            ))
            .unwrap();
        let stats = db.get_play_stats(20).unwrap();
        let legacy = stats
            .iter()
            .find(|s| s.game_id == legacy_id)
            .expect("无墓碑的孤儿历史也应上榜");
        assert_eq!(legacy.game_name, "已移除的游戏");
        assert!(legacy.is_removed);

        // 重装认领：id 回库 + 墓碑清除 → 由活条目分支供应，旧历史原样续接且不重复计数
        let mut reclaimed = Game::new("Mafia: The Old Country".to_string());
        reclaimed.id = gone_id.clone();
        reclaimed.exe_name = Some("MafiaTheOldCountry.exe".to_string());
        db.upsert_game(&reclaimed).unwrap();
        db.remove_tombstone(&gone_id).unwrap();
        db.reclaim_game_totals(&gone_id).unwrap();

        let stats = db.get_play_stats(20).unwrap();
        assert_eq!(
            stats.iter().filter(|s| s.game_id == gone_id).count(),
            1,
            "认领后不得重复计数"
        );
        let hit = stats.iter().find(|s| s.game_id == gone_id).unwrap();
        assert!(!hit.is_removed, "回到库内后不再标记为已移除");
        assert_eq!(hit.total_seconds, 46754, "认领回填的历史时长应完整");
        assert_eq!(
            db.get_total_play_time().unwrap(),
            3600 + 46754 + 1800 + 900,
            "总时长口径：每款游戏双账本取大后求和"
        );
    }

    /// 删除游戏不删明细（2026-09-10 拆级联）：
    /// 逐场明细必须留档，「游玩记录」里仍能看到已移除游戏的场次（名字走墓碑还原）。
    #[test]
    fn session_details_survive_game_deletion() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");
        let fk: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('play_sessions')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fk, 0, "play_sessions 不应再有外键（删除游戏不删明细）");

        let id = uuid::Uuid::new_v4().to_string();
        let mut game = Game::new("Mafia: The Old Country".to_string());
        game.id = id.clone();
        game.exe_name = Some("MafiaTheOldCountry.exe".to_string());
        db.upsert_game(&game).unwrap();
        db.add_play_session(&id, "2026-09-05T20:00:00+08:00", 3600).unwrap();
        db.add_play_session(&id, "2026-09-06T21:00:00+08:00", 1800).unwrap();
        assert_eq!(db.get_play_sessions(Some(&id), 10, 0).unwrap().len(), 2);

        // 走真实删除链路：写墓碑 → 删 games 行
        db.insert_tombstone(
            &id,
            &game.name,
            game.name_en.as_deref(),
            game.exe_name.as_deref(),
            "2026-09-10T00:00:00Z",
        )
        .unwrap();
        db.delete_game(&id).unwrap();

        let sessions = db.get_play_sessions(None, 10, 0).unwrap();
        let mine: Vec<_> = sessions.iter().filter(|s| s.game_id == id).collect();
        assert_eq!(mine.len(), 2, "删除游戏后逐场明细必须保留");
        assert!(
            mine.iter().all(|s| s.game_name == "Mafia: The Old Country"),
            "名字应从墓碑还原"
        );
        // 汇总账本不受影响
        assert_eq!(db.get_total_play_time().unwrap(), 3600 + 1800);
    }

    /// 老库拆级联迁移：重建表后逐场明细一行不少，且幂等
    #[test]
    fn detach_session_fk_migration_preserves_rows() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // 手工还原 0.7.6 之前的表结构（带 ON DELETE CASCADE）
        db.conn
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 DROP TABLE play_sessions;
                 CREATE TABLE play_sessions (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     game_id TEXT NOT NULL,
                     start_time TEXT NOT NULL,
                     end_time TEXT,
                     duration_seconds INTEGER NOT NULL,
                     FOREIGN KEY (game_id) REFERENCES games(id) ON DELETE CASCADE
                 );
                 INSERT INTO play_sessions (game_id, start_time, end_time, duration_seconds)
                     VALUES ('gone-game', '2026-08-01T20:00:00+08:00',
                             '2026-08-01T21:00:00+08:00', 3600);
                 PRAGMA foreign_keys = ON;",
            )
            .unwrap();
        let fk_before: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('play_sessions')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fk_before, 1, "前置条件：老表确实带外键");

        db.migrate_detach_session_fk().unwrap();

        let fk_after: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('play_sessions')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fk_after, 0, "迁移后外键应已拆除");
        let (n, sum): (i64, i64) = db
            .conn
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(duration_seconds), 0) FROM play_sessions",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((n, sum), (1, 3600), "明细行必须原样保留");

        // 幂等：再跑一次不报错也不丢数据
        db.migrate_detach_session_fk().unwrap();
        let n_again: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM play_sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n_again, 1);
    }

    /// 改名后重装仍能认领历史（2026-10-09）：
    /// 墓碑同时留档 `name`（可能已被 LLM/用户改成中文）与 `name_en`（官方英文原名），
    /// 认领（与截图目录的 exe 借用）在名字键上比 `name` 或 `name_en` 任一命中即可。
    ///
    /// 不这么做的话，「中文名条目被删 → 重装导入英文原名」会因名字对不上而认领失败，
    /// 留档的 play_stats_daily / achievement_unlocks 全部接不回来 —— 这正是墓碑存在的理由。
    #[test]
    fn tombstone_reclaim_survives_rename() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // 已刷过 LLM 的游戏：name 是中文、name_en 留官方英文名
        let id = uuid::Uuid::new_v4().to_string();
        db.insert_tombstone(
            &id,
            "战神",
            Some("God of War"),
            Some("GoW.exe"),
            "2026-10-09T00:00:00Z",
        )
        .unwrap();

        // ① 重装导入带的是英文原名（Steam 物品名）→ 靠 name_en 命中
        assert_eq!(
            db.find_tombstone_for_reclaim("God of War", None).unwrap().as_deref(),
            Some(id.as_str()),
            "英文原名必须能通过墓碑 name_en 认领"
        );

        // ② 中文名一样能命中（两个方向都兜住）
        assert_eq!(
            db.find_tombstone_for_reclaim("战神", None).unwrap().as_deref(),
            Some(id.as_str()),
            "中文名必须能通过墓碑 name 认领"
        );

        // ③ exe 双键路径同样认 name_en：exe 一致 + 英文原名 → 命中
        assert_eq!(
            db.find_tombstone_for_reclaim("God of War", Some("GoW.exe"))
                .unwrap()
                .as_deref(),
            Some(id.as_str())
        );
        // ④ exe 不一致仍然不命中（防同名不同游戏误接）
        assert!(
            db.find_tombstone_for_reclaim("God of War", Some("Other.exe"))
                .unwrap()
                .is_none()
        );

        // ⑤ 截图目录借用 exe 名：改名后拿中文名来问，也得给回 GoW.exe
        assert_eq!(
            db.find_tombstone_exe_by_name("战神").unwrap().as_deref(),
            Some("GoW.exe")
        );
        assert_eq!(
            db.find_tombstone_exe_by_name("God of War").unwrap().as_deref(),
            Some("GoW.exe")
        );

        // ⑥ 无关名字不该被吸进来
        assert!(
            db.find_tombstone_for_reclaim("God of War Ragnarök", None)
                .unwrap()
                .is_none()
        );
    }

    /// 名字兜底认领语义（2026-09-12 修订）：**换 exe 名重装也能接回历史**。
    ///
    /// ① `Some(exe)` 走名字 + exe 双键，能区分同名不同游戏，exe 对不上则双键不命中；
    /// ② `None` 是名字兜底：不限 exe 名，取最近删除的一条同名墓碑——正是 Steam 版删了
    ///    装 GOG 版这类换了安装程序的重装场景；前置条件（库中无同名活条目）由命令层把关。
    #[test]
    fn tombstone_name_fallback_covers_renamed_exe() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // 一条带 exe 的墓碑（原为 Steam 版）
        let exe_id = uuid::Uuid::new_v4().to_string();
        db.insert_tombstone(&exe_id, "叙事驱动小品", None, Some("story.exe"), "2026-09-06T01:00:00Z")
            .unwrap();

        // 双键：exe 对得上 → 命中；对不上 → 不命中（交给名字兜底）
        assert_eq!(
            db.find_tombstone_for_reclaim("叙事驱动小品", Some("story.exe"))
                .unwrap()
                .as_deref(),
            Some(exe_id.as_str()),
            "带 exe 重装应认领自己的 exe 墓碑"
        );
        assert!(
            db.find_tombstone_for_reclaim("叙事驱动小品", Some("other.exe"))
                .unwrap()
                .is_none(),
            "exe 不一致时双键不应命中"
        );

        // 名字兜底：换成 GOG 版 exe（story_gog.exe）也能领回历史
        assert_eq!(
            db.find_tombstone_for_reclaim("叙事驱动小品", None)
                .unwrap()
                .as_deref(),
            Some(exe_id.as_str()),
            "换 exe 名重装必须能按名字领回历史"
        );

        // 同名多条墓碑（无 exe 的那条更早删）→ 取最近删除的一条
        let no_exe_id = uuid::Uuid::new_v4().to_string();
        db.insert_tombstone(&no_exe_id, "叙事驱动小品", None, None, "2026-09-05T00:00:00Z")
            .unwrap();
        assert_eq!(
            db.find_tombstone_for_reclaim("叙事驱动小品", None)
                .unwrap()
                .as_deref(),
            Some(exe_id.as_str()),
            "同名多条应取最近删除的一条"
        );
        // 名字两端空白与大小写不敏感
        assert_eq!(
            db.find_tombstone_for_reclaim("  叙事驱动小品 ", None)
                .unwrap()
                .as_deref(),
            Some(exe_id.as_str())
        );

        // 兜底的前置条件由命令层把关：库中有同名活条目时不得再按名兜底
        assert_eq!(db.count_games_by_name("叙事驱动小品").unwrap(), 0);
        let mut alive = Game::new("叙事驱动小品".to_string());
        alive.exe_name = Some("story_gog.exe".to_string());
        db.upsert_game(&alive).unwrap();
        assert_eq!(db.count_games_by_name("叙事驱动小品").unwrap(), 1);
    }

    /// 手账英文名存量回填（2026-09-06）：纯 ASCII 名且 name_en 空/空白 → 补 name_en；
    /// 中文名与已有 name_en 的条目不触碰；幂等（跑两次不产生新变更）。
    #[test]
    fn backfill_review_name_en_roundtrip() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");
        // 注意：Database::new 已把迁移在空库上跑过一遍并置位 FLAG，
        // 这里先清掉 FLAG，才能模拟「老库升级 + 已有存量数据 + 未迁移」的真实起点。
        db.conn
            .execute(
                "DELETE FROM settings WHERE key = 'review_name_en_backfill_v1_done'",
                [],
            )
            .unwrap();
        let rows = [
            ("r1", "Mafia: The Old Country", None),
            ("r2", "Hollow Knight", Some("")),
            ("r3", "空洞骑士", None),
            ("r4", "Celeste", Some("Celeste")),
            ("r5", "Portal 2", Some("   ")),
        ];
        for (id, name, name_en) in rows {
            db.conn
                .execute(
                    "INSERT INTO reviews (id, name, name_en, added_at) VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z')",
                    params![id, name, name_en],
                )
                .unwrap();
        }

        db.migrate_backfill_review_name_en().unwrap();

        let name_en_of = |id: &str| -> Option<String> {
            db.conn
                .query_row(
                    "SELECT name_en FROM reviews WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(
            name_en_of("r1").as_deref(),
            Some("Mafia: The Old Country"),
            "NULL name_en 的纯英文名应回填"
        );
        assert_eq!(
            name_en_of("r2").as_deref(),
            Some("Hollow Knight"),
            "空串 name_en 的纯英文名应回填"
        );
        assert_eq!(
            name_en_of("r5").as_deref(),
            Some("Portal 2"),
            "纯空白 name_en 的纯英文名应回填"
        );
        assert_eq!(name_en_of("r3"), None, "中文名不填 name_en");
        assert_eq!(
            name_en_of("r4").as_deref(),
            Some("Celeste"),
            "已有 name_en 不被覆盖"
        );

        // 幂等：重跑不再产生变更（FLAG 已置位，直接 return）
        db.migrate_backfill_review_name_en().unwrap();
        assert_eq!(
            db.get_setting("review_name_en_backfill_v1_done").unwrap().as_deref(),
            Some("1")
        );
    }

    /// 测试临时目录守卫：Drop 时清理，断言失败也不留垃圾
    struct TempDirGuard(std::path::PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 手账截图目录存量回填（2026-09-12）：游戏从游戏库删除（只留墓碑）后手账截图库仍可定位。
    ///
    /// 覆盖四条判定：墓碑 exe 命中 / 活条目 exe 指向空目录时退名称匹配 / 名称唯一命中 /
    /// 同键多目录歧义不猜 / 无候选留空。
    #[test]
    fn backfill_review_screenshot_dir_roundtrip() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");

        // 造真实文件布局：GoW 是空目录（模拟游戏库 exe 名与实际截图目录名不一致的残留）
        let root = std::env::temp_dir().join(format!("gv_shot_test_{}", uuid::Uuid::new_v4()));
        let mk = |name: &str, files: &[&str]| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            for f in files {
                std::fs::write(d.join(f), b"x").unwrap();
            }
        };
        mk("MafiaTheOldCountry", &["a.png"]);
        mk("GoW", &[]);
        mk("God of War", &["a.png", "b.jpg"]);
        mk("Alan Wake 2", &["a.png"]);
        mk("AmbiguousA", &["a.png"]);
        mk("Ambiguous A", &["a.png"]);
        let _guard = TempDirGuard(root.clone());

        // 活条目：God of War，exe 指向空的 GoW 目录
        let mut gow = Game::new("God of War".to_string());
        gow.exe_name = Some("GoW.exe".to_string());
        db.upsert_game(&gow).unwrap();
        // 墓碑：Mafia 已从游戏库删除
        db.insert_tombstone(
            &uuid::Uuid::new_v4().to_string(),
            "Mafia: The Old Country",
            None,
            Some("MafiaTheOldCountry.exe"),
            "2026-09-10T13:26:02Z",
        )
        .unwrap();

        let rows = [
            ("r1", "Mafia: The Old Country", Some("Mafia: The Old Country")),
            ("r2", "God of War", Some("God of War")),
            ("r3", "心灵杀手2", Some("Alan Wake 2")),
            ("r4", "Ambiguous A", Some("AmbiguousA")),
            ("r5", "Bulletstorm", None),
        ];
        for (id, name, name_en) in rows {
            db.conn
                .execute(
                    "INSERT INTO reviews (id, name, name_en, added_at) VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z')",
                    params![id, name, name_en],
                )
                .unwrap();
        }

        let subdirs = crate::core::screenshot::list_image_subdirs(&root);
        // 空目录 GoW 不应出现在候选里
        assert!(!subdirs.iter().any(|(n, _)| n == "GoW"));

        let filled = db.backfill_review_screenshot_dirs(&subdirs).unwrap();
        assert_eq!(filled.len(), 3, "仅 3 条能确定目录: {:?}", filled);

        let shot_of = |id: &str| -> Option<String> {
            db.conn
                .query_row(
                    "SELECT screenshot_dir FROM reviews WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(
            shot_of("r1").as_deref(),
            Some("MafiaTheOldCountry"),
            "游戏已删除 → 借墓碑 exe 定位"
        );
        assert_eq!(
            shot_of("r2").as_deref(),
            Some("God of War"),
            "活条目 exe 指向空目录 → 退名称唯一匹配，指向真正有图的目录"
        );
        assert_eq!(
            shot_of("r3").as_deref(),
            Some("Alan Wake 2"),
            "中文名 + 英文名 → 英文名唯一命中"
        );
        assert_eq!(shot_of("r4"), None, "同键多目录必须放弃，不猜");
        assert_eq!(shot_of("r5"), None, "无候选留空，交给手动指定");

        // 二次运行：已有值不覆盖、无新增（幂等）
        assert!(db
            .backfill_review_screenshot_dirs(&subdirs)
            .unwrap()
            .is_empty());

        // 手动指定值不被回填覆盖
        db.conn
            .execute(
                "UPDATE reviews SET screenshot_dir = '手工指定' WHERE id = 'r1'",
                [],
            )
            .unwrap();
        db.backfill_review_screenshot_dirs(&subdirs).unwrap();
        assert_eq!(shot_of("r1").as_deref(), Some("手工指定"));
    }

    /// 真实数据演练（默认忽略，**只跑副本**）：
    /// ```text
    /// GV_DRYRUN_DB=<db 副本路径> cargo test --lib review_screenshot_dir_real_data_dryrun -- --ignored --nocapture
    /// ```
    /// 上线前验证截图目录回填结果，全程不触碰用户真实数据。
    #[test]
    #[ignore]
    fn review_screenshot_dir_real_data_dryrun() {
        let Ok(db_path) = std::env::var("GV_DRYRUN_DB") else {
            eprintln!("未设置 GV_DRYRUN_DB，跳过");
            return;
        };
        // Database::new 会在打开副本时跑完全部迁移（含截图目录回填）
        let db = Database::new(std::path::Path::new(&db_path)).expect("打开副本库失败");

        let root = db.screenshot_root_dir();
        println!("截图根目录: {:?}", root);

        let rows: Vec<(String, String, Option<String>, Option<String>)> = db
            .conn
            .prepare("SELECT id, name, name_en, screenshot_dir FROM reviews ORDER BY name")
            .unwrap()
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();

        println!("共 {} 条手账，回填结果：", rows.len());
        for (_id, name, name_en, dir) in rows {
            match dir {
                None => println!("  ✗ 《{}》 未回填（需手动指定）", name),
                Some(dir) => {
                    let path = root.as_ref().map(|r| r.join(&dir));
                    let count = path
                        .as_deref()
                        .map(crate::core::screenshot::count_images)
                        .unwrap_or(0);
                    println!(
                        "  ✓ 《{}》(name_en={:?}) → '{}'  {} 张",
                        name, name_en, dir, count
                    );
                }
            }
        }
    }

    // ==================== 2026-09-23：事务化改造的回归防线 ====================

    /// 批量设置写入必须是**原子**的，且 `with_transaction` 必须**可重入**。
    ///
    /// 可重入这一点有实际后果：导入备份时是"游戏 + 设置 + 密钥"一个大事务，
    /// 里面会再调 `set_settings_batch`；若它无条件开事务，就会撞上 SQLite 的
    /// "cannot start a transaction within a transaction"。
    #[test]
    fn settings_batch_is_atomic_and_reentrant() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");
        db.set_setting("probe", "initial").unwrap();

        // 可重入：外层事务里再调批量方法，必须成功而不是报嵌套错误
        let nested = db.with_transaction(|| {
            db.set_settings_batch(&[("probe", "outer"), ("probe2", "added")])?;
            Ok(())
        });
        assert!(nested.is_ok(), "嵌套调用必须成功: {:?}", nested.err());
        assert_eq!(db.get_setting("probe").unwrap().as_deref(), Some("outer"));
        assert_eq!(db.get_setting("probe2").unwrap().as_deref(), Some("added"));

        // 回滚：闭包返回 Err 时，事务内已写入的内容必须整体不生效
        let failed = db.with_transaction(|| -> anyhow::Result<()> {
            db.set_setting("rollback_probe", "should-not-persist")?;
            anyhow::bail!("模拟中途失败");
        });
        assert!(failed.is_err(), "闭包返回 Err 时 with_transaction 必须一并返回 Err");
        assert_eq!(
            db.get_setting("rollback_probe").unwrap(),
            None,
            "失败的事务必须整体回滚，不能留下半套配置"
        );
        // 回滚不应影响事务之前已提交的值
        assert_eq!(db.get_setting("probe").unwrap().as_deref(), Some("outer"));
    }

    /// ISO 周归并键必须把**跨年那一周**当成一个完整的周（2026-10-06 修）。
    ///
    /// 2025-12-29(周一) ~ 2026-01-04(周日) 属同一 ISO 周。旧的 `strftime('%Y-%W')` 会把它
    /// 拆成 `2025-52` + `2026-00` 两个桶 → G-33 不同游戏数被低估、G-37「一周七天都玩过」
    /// 在那周永远不成立。这条测试直接钉住"七天必须落进同一个桶"。
    #[test]
    fn iso_week_key_merges_year_crossing_week() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");
        // 跨年周：g1 在上一年那几天，g2 在次年那几天 —— 同一周的"不同游戏数"应记为 2
        for (d, g) in [
            ("2025-12-29", "g1"),
            ("2025-12-30", "g1"),
            ("2025-12-31", "g1"),
            ("2026-01-01", "g2"),
            ("2026-01-02", "g2"),
            ("2026-01-03", "g2"),
            ("2026-01-04", "g2"),
        ] {
            db.conn
                .execute(
                    "INSERT INTO play_stats_daily (day, game_id, total_seconds, session_count) \
                     VALUES (?1, ?2, 60, 1)",
                    params![d, g],
                )
                .unwrap();
        }

        let s = db.get_achievement_global_stats().unwrap();
        assert!(
            s.has_full_week,
            "跨年的一周必须能被算作完整一周（7 个不同日期）"
        );
        assert_eq!(
            s.max_distinct_games_per_week, 2,
            "跨年周的周内不同游戏数必须合并统计"
        );

        // 反向证明（防止本测试变成空转）：旧口径 `strftime('%Y-%W')` 确实会把这一周
        // 拆成两个桶 —— 这正是被修的 bug。若哪天有人把实现改回去，上面两条断言会挂。
        let old_bucket_count: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(DISTINCT strftime('%Y-%W', day)) FROM play_stats_daily",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            old_bucket_count, 2,
            "旧口径把跨年周拆成 2 个桶（本测试的鉴别力来源）"
        );
        let new_bucket_count: i64 = db
            .conn
            .query_row(
                &format!(
                    "SELECT COUNT(DISTINCT {}) FROM play_stats_daily",
                    ISO_WEEK_KEY_SQL
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(new_bucket_count, 1, "新口径必须把跨年周归成 1 个桶");

        // 反例：同一 ISO 周只有 6 天时不得算完整
        let db2 = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");
        for d in [
            "2026-03-02",
            "2026-03-03",
            "2026-03-04",
            "2026-03-05",
            "2026-03-06",
            "2026-03-07",
        ] {
            db2.conn
                .execute(
                    "INSERT INTO play_stats_daily (day, game_id, total_seconds, session_count) \
                     VALUES (?1, 'g1', 60, 1)",
                    params![d],
                )
                .unwrap();
        }
        assert!(
            !db2.get_achievement_global_stats().unwrap().has_full_week,
            "只有 6 天不得算完整一周"
        );
    }

    // ==================== find_game_by_any_name（手账认领游戏库取 Steam appid） ====================

    fn seed_named(db: &Database, id: &str, name: &str, name_en: Option<&str>) {
        let mut g = Game::new(name.to_string());
        g.id = id.to_string();
        g.name_en = name_en.map(|s| s.to_string());
        db.upsert_game(&g).unwrap();
    }

    /// 2×2 交叉：手账传来的 key 撞 `games.name` 或 `games.name_en` 任一都算同一款游戏
    #[test]
    fn find_game_by_any_name_crosses_both_fields() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");
        seed_named(&db, "g1", "空洞骑士", Some("Hollow Knight"));

        // 中文名命中 games.name
        let hit = db.find_game_by_any_name(&["空洞骑士".to_string()]).unwrap();
        assert_eq!(hit.map(|g| g.id), Some("g1".to_string()));

        // 英文名命中 games.name_en
        let hit = db.find_game_by_any_name(&["Hollow Knight".to_string()]).unwrap();
        assert_eq!(hit.map(|g| g.id), Some("g1".to_string()));

        // 手账 name 被 LLM 改成别名时，第一个 key 打空、第二个 key 仍能认领
        let hit = db
            .find_game_by_any_name(&["空之骑士".to_string(), "hollow knight".to_string()])
            .unwrap();
        assert_eq!(hit.map(|g| g.id), Some("g1".to_string()));
    }

    /// 大小写/首尾空格不敏感；空 key 一律跳过 —— 已删游戏的孤儿历史名字会被还原成空串，
    /// 若空串能命中，任何手账条目都会误挂到库里第一条游戏上（同 pick_play_time 那条防线）
    #[test]
    fn find_game_by_any_name_ignores_blank_and_case() {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");
        seed_named(&db, "g1", "Hollow Knight", None);

        assert_eq!(
            db.find_game_by_any_name(&["  hollow KNIGHT  ".to_string()])
                .unwrap()
                .map(|g| g.id),
            Some("g1".to_string())
        );
        assert!(db
            .find_game_by_any_name(&["".to_string(), "   ".to_string()])
            .unwrap()
            .is_none());
        assert!(db
            .find_game_by_any_name(&["Sekiro".to_string()])
            .unwrap()
            .is_none());
    }
}
