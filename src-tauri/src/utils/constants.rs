/// 全局常量 — 集中管理所有魔法值
/// 修改超时时间、阈值等只需改这里
// ==================== 封面文件 ====================
/// 封面图片最小有效文件大小（字节）
/// 低于此值视为损坏/占位文件
pub const COVER_MIN_FILE_SIZE: u64 = 100;

/// 封面图片最大可接受大小（字节）—— 下载阶段的**硬性截断阈值**
///
/// 超过此值即中断下载，不把响应体读完。取 20MB：远超任何正常封面原图
/// （SteamGridDB 的 1024×1024 PNG 约 1~3MB，4K 封面罕有超过 10MB），
/// 但足以挡住「服务端持续输出、客户端无限缓冲」导致的内存耗尽。
/// 注意服务端可以不声明 `Content-Length`，故限制必须落在**读取环节**而非仅预检。
pub const COVER_MAX_FILE_SIZE: u64 = 20 * 1024 * 1024;

// ==================== 进程监控 ====================

/// 后台进程检测轮询间隔（秒）—— **存在活跃会话或待命会话时**
///
/// 注意：该间隔**不影响时长精度**——本地直启取 spawn 时刻，平台委托取进程现身时刻；
/// 轮询间隔只决定"游戏退出后多久被察觉"（时长偏大而非偏小，且不跨会话累积）。
///
/// 2026-09-19 由 10 秒收紧到 1 秒。前提是扫描方式同步改成了分层（见 `core/tracker.rs`）：
/// - **计时期**只对已知 PID 做单点查询（实测约 0.4 微秒/次），不再刷新全表；
/// - **待命期**才做全表刷新，且口径降为「仅 exe」（实测约 4.4 毫秒，比旧口径省 36%）；
/// - 全表三级判定只在「点查报死」或「待命转正」时按需触发。
///
/// 因此间隔虽缩短 10 倍，稳态（游戏运行中）的每秒开销反而比旧版低约三个数量级；
/// 只有待命窗口（通常几十秒）出现 1 秒一拍的全表刷新。
pub const PROCESS_POLL_INTERVAL_SECS: u64 = 1;

/// 空闲时的兜底唤醒间隔（秒）—— 无活跃会话也无待命会话时
///
/// 空闲期线程用条件变量等待，`launch_game` 插入会话时会立刻唤醒，
/// 故该值只作为「唤醒信号万一丢失」的兜底，不参与检测响应速度。
/// 保持 10 秒是为了让空闲期开销与旧版持平（旧版即 10 秒一次空转检查）。
pub const PROCESS_POLL_IDLE_SECS: u64 = 10;

/// 点查失效会话的「全表确认冷却」（秒）
///
/// 点查报死、全表确认却仍活着的会话（句柄打不开的受保护进程），
/// 在此时长内不再理会点查结果，避免每拍都触发一次全表刷新。
/// 代价是该类会话的退出检测最坏滞后这么多秒——远小于旧版固定 10 秒。
///
/// 【2026-10-20 由 3 秒提到 10 秒】幽灵会话（游戏已退出但被残留进程顶住）期间，
/// 该冷却会以「每 3 秒一次全表刷新 + 两行日志」的节奏持续数十分钟
/// （实测《猛鬼追魂》一次 52 分钟刷出 2071 行）。10 秒把开销压到三分之一，
/// 且这类会话本就处于「全表口径仍在运行」的稳态，迟几秒发现退出无实害。
pub const POLL_FALLBACK_COOLDOWN_SECS: u64 = 10;

/// 挂死观察的 CPU 采样间隔（秒）
///
/// 进程树还活着、但 CPU 时间完全不再增长的会话，按每分钟一次抽样足够；
/// 采样本身要一次全表刷新（~3ms）+ 每进程一次带 CPU 的增量刷新，每分钟一次可忽略。
pub const HANG_CPU_SAMPLE_SECS: u64 = 60;

/// 挂死判定的阈值（秒）：进程树 CPU 连续这么久毫无活动**且已无可视窗口**才判「退出挂起」
///
/// 背景（2026-10-20）：UE5 游戏退出时常见「存档写完、窗口消失、进程却挂在关机流程里」，
/// 进程仍在 ⇒ 时长一直计，UI 永远显示「游玩中」。真实游玩必然持续消耗 CPU，
/// 挂死进程则恒为 0；而「最小化 / 后台挂机」虽然也可能近乎零 CPU，但窗口仍在，
/// 由 `tracker::any_visible_window` 兜住，故两个条件必须同时成立。
pub const HANG_CPU_IDLE_SECS: u64 = 600;

/// 同树/同目录里**不是游戏本体**的伴随进程名（小写、不含扩展名、按前缀匹配）
///
/// 这些进程会活过游戏本体，把它们算作「游戏还在跑」正是幽灵会话的成因之一。
/// 只放心收录「绝无可能是可玩游戏进程」的名字，宁可漏也不能误杀真游戏。
pub const GAME_SIBLING_HELPERS: &[&str] = &[
    // UE 的崩溃上报器（随引擎一起躺在 Engine\Binaries\Win64 下，路径前缀过滤拦不住；
    // 前缀匹配一并覆盖 CrashReportClientEditor.exe）
    "crashreportclient",
    // Epic 在线服务 / 覆盖层
    "eosoverlayrenderer",
    "epicwebhelper",
    // Steam 客户端自身的渲染进程
    "steamwebhelper",
];

/// 安装 / 更新 / 分发 / 反作弊类进程名（小写、不含扩展名、按子串匹配）
///
/// 用于**待命转正**时的身份闸门：这些进程同样躺在游戏安装目录下，
/// 只靠 `install_path` 前缀会被误当成游戏本体（Steam 更新期尤其常见）。
/// 名单刻意只收「绝无可能是可玩游戏主程序」的名字，宁可漏也不能误杀：
/// 诸如 `Launcher.exe` / `PlayRDR2.exe` 这类游戏自带的启动壳**不在**其中。
pub const GAME_SETUP_HELPERS: &[&str] = &[
    "vcredist", "vc_redist", "dxsetup", "dxwebsetup", "dotnet", "oalinst",
    "physx", "redist", "setup", "unins", "install", "installer",
    "updater", "update", "patcher", "crashreport", "crashhandler", "crashpad",
    "werfault", "easyanticheat", "eac_", "battleye", "beservice", "be_service",
];

/// 安装 / 分发类**子目录名**（小写，按路径段精确匹配）
///
/// 【2026-12-09 新增，GTA4 现场】名字名单（`GAME_SETUP_HELPERS`）挡不住所有安装器：
/// Steam 更新后跑 InstallScript 时，`Redistributables\Rockstar-Games-Launcher.exe`
/// 这类**安装器**躺在安装目录下，stem 里既没有 `setup` 也没有 `installer`
/// （只有 `Social-Club-Setup.exe` 那种才撞得上名单），于是被 `classify`
/// 按 install_path 前缀判成 `Game`，待命转正把它当锚点，2 秒后它一退出
/// 会话立刻结算 —— 真游戏此后才现身，整段游玩不被追踪、截图也因
/// 「本库没有任何会话」被忽略。
///
/// 按**路径段**拦比按名字拦稳得多：安装目录下的 `Redistributables\` /
/// `_CommonRedist\` 等目录里放的永远是运行库与安装器，绝无可能是游戏本体。
/// 判定见 `tracker::is_under_setup_dir`。
pub const GAME_SETUP_DIRS: &[&str] = &[
    "redistributables", "redistributable", "_commonredist", "commonredist",
    "redist", "redists", "installer", "installers",
];

/// 转正锚点「短命」判定阈值（秒）—— 命中即**退回待命**而非结算
///
/// 【2026-12-09 新增，兜底】主修法是 `GAME_SETUP_DIRS` 路径闸门；本阈值只兜住
/// 闸门漏网的情形：锚点转正后不到这么久就退出、且全表裁决确认「无任何存活可信
/// 子孙」时，说明转正多半选中了一个跑完就退的过客（安装器 / 校验壳），此时
/// 待命窗口还没用完，**回退待命**让它继续找真身，而不是把会话草草结算掉。
///
/// 只对「待命转正而来」的会话生效（本地直启拿得到真 PID，不该回退）。
/// 10 秒远大于过客型进程的典型寿命（实测 R 星安装器 6~8 秒），又远小于真人
/// 启动后立刻退出的情形，属保守取值 —— 阈值本身不可靠，故仅作兜底。
pub const ARM_REVERT_SECS: i64 = 10;

/// 「锚点短命 → 退回待命」的最大回退次数
///
/// 【2026-12-09 新增】回退能救回「转正选错过客」，但不能无限退：若一个游戏真的
/// 反复启动失败（每次都只有过客进程冒出来），无上限回退会让待命窗口一直续命、
/// 永远不结算。封顶后照常结算，行为回到旧口径。
/// 3 次足以覆盖「安装器 → 启动器校验 → 真身」这类多段过客链。
pub const ARM_REVERT_MAX: u32 = 3;

/// 平台游戏「待命窗口」（秒）
///
/// 从 Game Vault 发起 `steam://` / `com.epicgames.launcher://` 启动请求后，
/// 游戏进程由客户端异步拉起（还要过 DRM 校验、云存档同步，慢加载数见不鲜），
/// 因此不能立即计时，而要在此期限内等待进程出现：命中即转正式会话，
/// 超时视为未启动（用户取消了 / 客户端未登录 / 没有更新信号的长等待）。
///
/// 【2026-11-04】不再是「一刀切 5 分钟」：Steam 明确报告 `Updating=1` 时，
/// 待命按 `STEAM_ARM_RENEW_SECS` 续期，直到更新结束再给一个宽限期。
/// 固定窗口只作为「没有客户端状态信号」时的兜底。
/// 另：转正的起始时刻改为**进程现身那一刻**，等待期（更新 / 排队 / 登录）不计入时长。
pub const PLATFORM_ARM_WINDOW_SECS: i64 = 300;

/// Steam 报告「正在更新」时，每次给待命续多久（秒）
///
/// 每拍都会查一次注册表（HKCU 只读，微秒级），只要 `Updating=1` 就续期，
/// 因此大版本更新几十分钟也不会把待命丢掉；更新一结束，最多再等这么久
/// 仍无进程现身即判超时。Epic 没有等价状态信号，仍走固定窗口。
pub const STEAM_ARM_RENEW_SECS: i64 = 60;

/// 待命会话自「点击启动」起的**绝对**上限（秒，2026-11-08 新增）。
///
/// `Updating=1` 时每拍续期本是为了覆盖几十分钟的大版本更新，但 Steam 客户端
/// 崩溃 / 强杀后 `HKCU\...\Apps\<appid>\Updating` 可能残留为 1 且 `Running=0`，
/// 此时 `decide_pending` 会无限 `Renew`：连进程表都不查、deadline 永远推后，
/// 游戏真跑起来也不计时，前端一直卡「更新中」。给一个绝对天花板；到点后
/// 只用来「不再信任 Updating 信号」，**不是**直接判死：
/// 超上限后恢复进程探测，游戏真被拉起照样能转正计时，只有确实没进程才结算。
/// 2 小时覆盖 100GB 级更新；旧版 30 分钟直接 Timeout，会把「更新完才启动」
/// 的整段时长确定性丢掉。
pub const STEAM_ARM_MAX_RENEW_SECS: i64 = 7200;


// ==================== HTTP 超时 ====================

/// 建连（含 TCP + TLS 握手）超时（秒）。
///
/// **必须与总超时分开**：2026-10-18 实测，本机到 Cloudflare 的 TLS 握手约有
/// 21% 的概率直接卡死（TCP 通、ClientHello 无响应）。旧实现只有一个 30 秒的
/// 总超时，一次卡死就烧掉整整 30 秒才进入下一次尝试；掐到 8 秒才能快速失败重试。
pub const COVER_CONNECT_TIMEOUT_SECS: u64 = 8;

/// SteamGridDB API **单次尝试**的总超时（秒，含建连、响应头、响应体）
pub const COVER_FETCH_TIMEOUT_SECS: u64 = 20;

/// 单次读取超时（秒）：两次收到数据之间的最长间隔。
///
/// 图床在"慢但不断"的状态下（实测一次成功下载耗时 41 秒）不该被总超时掐死，
/// 但"卡住不动"要能尽快判死。两者靠这个值分开。
pub const COVER_READ_TIMEOUT_SECS: u64 = 12;

/// 封面图片下载**单次尝试**的总超时（秒）。
///
/// 必须小于总预算 `COVER_TOTAL_BUDGET_SECS`，否则这个值永远取不到：
/// `budget_timeout` 取的是「本值」与「剩余预算」的较小者，预算 40s 时永远赢。
/// 旧值 45 就是一例死配置（连同上面注释里「成功下载耗时 41 秒」的说法一起作废——
/// 41 秒在 40s 预算下必然被掐断）。
pub const COVER_DOWNLOAD_TIMEOUT_SECS: u64 = 38;

/// **单次抓取的总预算（秒）**——这是"不卡死"的唯一保证。
///
/// 没有它的时候：3 个候选图 × 3 次重试 × 每次 25 秒 ≈ 3.5 分钟，
/// 老爷看到的就是"点了刷新一直转圈"（2026-10-18 实测日志：13:45:27 → 13:48:54）。
/// 预算靠**逐请求缩短超时**实现：每次发请求前把 timeout 压到
/// `min(原超时, 剩余预算)`，因此实际总耗时不会超出这个数太多。
pub const COVER_TOTAL_BUDGET_SECS: u64 = 40;

/// 「更换封面」弹窗取列表的预算（秒）：用户正盯着弹窗，要比后台抓取更紧
pub const COVER_OPTIONS_BUDGET_SECS: u64 = 25;

/// 网络请求重试次数（含首次）。
///
/// 握手卡死是概率事件：单次成功率 80% 时，3 次尝试的成功率约 99.2%。
pub const COVER_RETRY_ATTEMPTS: u32 = 3;

/// 重试退避基数（毫秒）
pub const COVER_RETRY_BACKOFF_MS: u64 = 400;

/// 一次检索里最多尝试下载几张候选图（第一张失败还有后备）
pub const COVER_DOWNLOAD_CANDIDATES: usize = 3;

/// 批量抓封面时每个游戏之间的间隔（毫秒），避免撞 SteamGridDB 免费层限流。
///
/// 每个游戏最多打 2 次 API（autocomplete + grids）+ 1~3 次图床下载，图床多走
/// Akamai（Steam）或 SGDB CDN，不计入 API 配额。故 2s 间隔 ≈ 1 次 API/秒，
/// 与免费层限流对齐；50 个游戏约 100 秒，只在缺封面时触发，可接受。
/// 旧值 250ms（≈4~8 req/s）与这里写明的 1 req/s 自相矛盾，实测容易叠出 429。
pub const COVER_BATCH_INTERVAL_MS: u64 = 2000;

/// 撞到 429 后歇多久再抓下一款（毫秒）。
///
/// 限流不是致命错误：换一款游戏往往就能成，不该让整批收工。
pub const COVER_RATE_LIMIT_BACKOFF_MS: u64 = 3000;

/// `reg query` 子进程的硬超时（秒，2026-11-08 新增）。
///
/// `Command::output()` 没有等待上限：杀软挂钩 / 注册表服务忙时会永久挂住
/// 调用线程。正常一次查询几十毫秒，3 秒足够覆盖异常抖动；超时按「读不到」
/// 退化（代理直连、Steam 根目录交给其它路径兜底），比整条命令卡死好。
pub const REG_QUERY_TIMEOUT_SECS: u64 = 3;

/// API / JSON 响应体的硬上限（字节，2026-11-08 新增）。
///
/// `fetch_bytes_with_retry` 用流式读取逐 chunk 累加，超过即停止并报错。
/// 正常 storesearch / SGDB 响应几十 KB ~ 几百 KB，4MB 留足余量；
/// 图片下载另走 `COVER_MAX_FILE_SIZE`(20MB) 的独立防线。
pub const API_MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// LLM 请求超时（秒）— 工具调用循环可能需要更长时间
pub const LLM_REQUEST_TIMEOUT_SECS: u64 = 120;

/// 网络搜索超时（秒）
pub const WEB_SEARCH_TIMEOUT_SECS: u64 = 15;

// ==================== LLM ====================

/// LLM 工具调用最大循环次数（防止无限循环）
pub const LLM_MAX_TOOL_ITERATIONS: u32 = 5;

/// LLM 最大输出 token 数（需要容纳完整游戏信息 + 存档路径）
pub const LLM_MAX_TOKENS: u32 = 2048;

// ==================== 网络搜索 ====================

/// SearXNG 公开实例列表（按优先级排序，依次尝试）
pub const SEARCH_ENGINE_INSTANCES: &[&str] = &[
    "https://searxng.site",
    "https://search.sapti.me",
    "https://searx.tiekoetter.com",
];

/// 搜索结果最大返回条数
pub const SEARCH_RESULT_LIMIT: usize = 5;

// ==================== 文件 I/O ====================

/// 读取 EXE 版本号时的最大读取字节数（1MB）
/// PE 头 + 节表 + 资源目录通常在前几百 KB 内
pub const EXE_VERSION_READ_LIMIT: u64 = 1024 * 1024;

// ==================== 游玩会话记录 ====================

/// 会话独立成条的最短时长（秒）
/// 低于此值不生成明细行、不计入 play_count，仅把时长累加到总时长与日汇总
pub const SESSION_MIN_DURATION_SECS: u64 = 600;

/// 会话合并窗口（秒）
/// 短会话距「同一游戏上一条会话结束」不超过此值时，并入上一条而非丢弃
pub const SESSION_MERGE_WINDOW_SECS: i64 = 300;

/// 明细保留期（天）：超过此天数的 play_sessions 行会被清理
/// 统计已改由 play_stats_daily / play_stats_hourly 供数，删明细不影响历史统计
pub const SESSION_RETENTION_DAYS: i64 = 365;

/// 启动后延迟执行明细清理的秒数（避开启动高峰，避免拖慢首屏）
pub const SESSION_CLEANUP_DELAY_SECS: u64 = 30;

// ==================== 启动守卫（WebView 黑屏自愈） ====================

/// 前端「报到」超时（秒）。
///
/// 窗口创建后，正常启动会在数百毫秒内完成前端挂载并报到（含 cold start）。
/// 超过此值仍无报到，判定 `WebView` 创建失败（0x8007139F 一类静默失败），
/// 触发自动重启。放得足够宽（正常值的数十倍）以免误杀慢盘/开机高峰。
pub const FRONTEND_READY_TIMEOUT_SECS: u64 = 20;

/// 连续自动重启的最大次数。超过则不再重启（避免无限重启循环），
/// 改为弹窗告知用户手动处理。计数在「前端成功报到」时清零。
pub const MAX_BOOT_RESTART_ATTEMPTS: u32 = 2;

/// 看门狗轮询间隔（毫秒）。采用轮询而非一次性 sleep，
/// 以便前端报到后立即退出线程，不空占资源。
pub const BOOT_WATCHDOG_POLL_MS: u64 = 250;
