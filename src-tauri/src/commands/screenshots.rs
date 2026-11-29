//! 截图相关 Tauri 命令：热键触发的截图入口 + 打开截图文件夹。

use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use tauri::{Emitter, State};
use windows_capture::window::Window;

use crate::core::tonemap::ToneMapPath;
use crate::core::{Database, PlayTimeTracker};
use crate::core::screenshot;
use crate::models::Game;
use crate::models::settings::Settings;
use super::lock_or_recover;

/// 截图处理防抖闸门：截图在独立线程里做（避免 WGC 最长 8s 阻塞 tauri 主事件循环
/// 导致整个应用 UI 假死），用此标志忽略处理期间的重按，与 Steam 的连按行为一致。
///
/// 它同时承担**双通道去重**：桌面场景下键盘钩子与注册热键会在同一瞬间各触发一次，
/// 先到者占闸门截图、后到者被丢弃（见 `dispatch_screenshot_async`）。
static SHOT_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// 截图触发结果（序列化给前端用于提示）
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ScreenshotOutcome {
    /// 成功截图
    Captured {
        path: String,
        process_name: String,
        width: u32,
        height: u32,
        tone_map_path: String,
    },
    /// 没有从本库启动的游戏在运行，忽略
    NoActiveGame,
    /// 前台窗口不是从本库启动的游戏，忽略
    ForegroundMismatch,
    /// **系统当前没有前台窗口**（`GetForegroundWindow()` 返回空），无法判断游戏，未截图。
    ///
    /// 【为什么不并入 `ForegroundMismatch`】二者的用户可操作性完全不同：`ForegroundMismatch`
    /// 是"你此刻在别的程序里"，用户切回游戏即可；本项是**系统层面取不到前台窗口**
    /// （全屏独占切换期、UAC 桌面、锁屏等瞬态），用户往往什么都没做错 —— 提示语必须能区分，
    /// 否则真三国无双3重制版那类"按了没反应"的故障又会被一句含糊的
    /// 「前台窗口不是从本库启动的游戏」掩盖过去（2026-10-06 实机教训）。
    NoForegroundWindow,
    /// 截图失败
    Failed { message: String },
}

fn tone_path_str(p: ToneMapPath) -> &'static str {
    match p {
        ToneMapPath::DirectSrgb => "direct_srgb",
        ToneMapPath::DivideWhiteLevel => "divide_white_level",
        // 2026-10-24 起扩展范围走 Khronos PBR Neutral 压缩，不再是 Reinhard。
        // 该字符串只进日志与前端字段（前端未消费），改名不影响契约。
        ToneMapPath::ExtendedRange => "extended_range",
    }
}

/// 组装某游戏的**落盘候选名**与**手账指定目录**（写入与查看两条路共用）。
///
/// 【为什么要共用，2026-09-14 实机教训】截图实际写进哪个目录（`trigger_screenshot`）与
/// 界面显示/打开哪个目录（`resolve_screenshot_dir`）必须永远同口径。此前写入侧已改成
/// 「手账指定 → 标题既有目录 → 标题新建」，而查看侧仍按 `games.exe_name` 定位 —— 于是
/// `God of War`（exe 名 `GoW.exe`）出现"图截进了 `God of War`（569 张），详情页却盯着空的
/// `GoW` 显示暂无截图"，用户再次以为没截上。
///
/// 候选顺序即命中优先级：**手账英文名 → 库内题名 → 安装程序名 → 安装目录名**。
/// 后两个是兜底：用户盘上的目录常按其一命名（`GhostOfTsushima.exe`、`Mafia The Old Country`），
/// 而库里若只有中文题名（如《死亡搁浅：导演剪辑版》），中文键永远对不上英文目录。
/// 兜底候选只在"候选目录确实含图片"时才会被采用（见 `screenshot::pick_existing_dir`），
/// 因此不会把 `GoW` 这种空壳目录重新激活。
fn capture_target_inputs(db: &Database, game: &Game) -> (Vec<String>, Option<String>) {
    let review = db
        .find_review_id_by_game_name(&game.name)
        .ok()
        .flatten()
        .and_then(|id| db.get_review_by_id(&id).ok().flatten());

    let journal_dir = review.as_ref().and_then(|r| r.screenshot_dir.clone());

    let mut candidates: Vec<String> = Vec::new();
    if let Some(en) = review
        .as_ref()
        .and_then(|r| r.name_en.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        candidates.push(en.to_string());
    }
    candidates.extend(game_side_candidates(game));
    (candidates, journal_dir)
}

/// 游戏条目**自身的**候选名：库内题名 → 安装程序名 → 安装目录名（末级）。
///
/// 【为什么抽出来，2026-11-29 实机】手账详情页此前只从同名游戏借 `exe_name`，而 Steam 条目
/// 常常没有 exe 名（《影之刃零》`exe_name` 为空、`install_path = L:\SteamLibrary\steamapps\common\PBZ`，
/// 截图全在 `H:\GameCapture\PBZ`）：游戏详情页凭"安装目录名"这一档能看见 121 张，手账却按英文题名
/// 另建 `Phantom Blade Zero` 空目录，同一款游戏成了两摊截图库。
/// 现在手账认领到游戏库条目后直接复用这里的候选，与写入侧 / 游戏详情页同口径。
///
/// 后两档是兜底：用户盘上的目录常按其一命名（`GhostOfTsushima.exe`、`Mafia The Old Country`），
/// 而库里若只有中文题名（如《死亡搁浅：导演剪辑版》），中文键永远对不上英文目录。
/// 兜底候选只在"候选目录确实含图片"时才会被采用（见 `screenshot::pick_existing_dir`），
/// 因此不会把 `GoW` 这种空壳目录重新激活。
fn game_side_candidates(game: &Game) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    if !game.name.trim().is_empty() {
        candidates.push(game.name.clone());
    }
    if let Some(exe) = game.exe_name.as_deref() {
        let stem = screenshot::process_stem(exe);
        if !stem.is_empty() {
            candidates.push(stem);
        }
    }
    if let Some(install) = game.install_path.as_deref() {
        let trimmed = install.trim_end_matches(['\\', '/']);
        if let Some(base) = std::path::Path::new(trimmed)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
        {
            let base = base.trim();
            if !base.is_empty() {
                if is_generic_dir_name(base) {
                    // 安装路径末级常是 `...\Binaries\Win32` 这类技术目录名，而截图根目录下
                    // 恰有同名目录（用户库里 `Content` 123 张、`Common` 51 张），一旦命中就会把
                    // 图截进无关目录 —— 这类名字不作为候选。
                    tracing::debug!("[截图] 安装目录名 '{}' 属技术性通用名，不作为候选", base);
                } else {
                    candidates.push(base.to_string());
                }
            }
        }
    }
    candidates
}

/// 明显是技术性/通用名的目录名（安装路径的末级常见形态），不得当作截图目录候选：
/// 截图根目录是人工整理的，理论上不会有这类名字的**游戏**目录，但可能残留同名目录
/// （实机：`Content` 123 张、`Common` 51 张），误命中就会把截图落进无关目录。
fn is_generic_dir_name(name: &str) -> bool {
    const GENERIC: &[&str] = &[
        "win32", "win64", "windows", "bin", "binaries", "x64", "x86", "x86_64", "content",
        "common", "data", "game", "games", "system", "shipping", "retail", "build", "dist",
        "app", "src", "assets", "engine", "support", "installer",
    ];
    GENERIC.contains(&name.trim().to_ascii_lowercase().as_str())
}

/// 前台窗口是不是本库正在追踪的游戏窗口（供温会话预建使用）。
///
/// 命中时返回其 `game_id`（未命中返回 `None`）。之所以要带出 game_id 而不只是 bool：
/// 调用方需要据此查 `platform`，对 **Steam 游戏跳过 WGC 预建**（见 `maybe_prime_warm_session`
/// 的"Steam 不建截图链路"说明），故这里必须把身份交出去。
///
/// 【与 `trigger_screenshot` 的关系】判定口径一致（进程名精确 → 进程路径落在安装目录下，
/// 活跃会话优先、待命会话兜底），但刻意保持一份独立的轻量实现：预建跑在后台线程、
/// 失败要静默返回，不该复用截图路径里"失败要播提示音 / 每个分支都要写日志"的那套重逻辑。
/// 代价是**两处逻辑必须同步改**，日后调整会话匹配口径时两处都要过一遍。
///
/// 【入参为什么传前台窗口】调用方（`maybe_prime_warm_session`）已经拿到过前台窗口，
/// 传进来省一次查询，也避免两次取前台之间窗口恰好切换。
fn foreground_tracked_game_id(
    tracker: &Arc<Mutex<PlayTimeTracker>>,
    foreground: &Window,
) -> Option<String> {
    let pid = foreground.process_id().ok()?;

    let mut guard = lock_or_recover(tracker);
    let (n_active, n_pending) = guard.session_counts();
    if n_active == 0 && n_pending == 0 {
        return None;
    }

    let full_path = guard.process_path(pid);
    let process_name = match foreground.process_name() {
        Ok(n) => n,
        Err(_) => full_path
            .as_deref()
            .and_then(|p| p.rsplit(['\\', '/']).next())
            .filter(|s| !s.is_empty())?
            .to_string(),
    };

    guard
        .find_active_game_by_process(&process_name, full_path.as_deref())
        .or_else(|| guard.find_pending_game_by_process(&process_name, full_path.as_deref()))
}

/// 若前台是被追踪的游戏，就在后台预建截图温会话（见 `capture::prime_warm_session`）。
///
/// 【所有平台一视同仁（2026-10-09 拍板，改前必读）】
/// 本函数对所有被追踪游戏一律预建 WGC 温会话：Steam / Epic / 本地不再有任何区别。
/// 此前 Steam 曾被"不建截图链路"豁免（Steam 自带截图 + 默认热键同为 F12；且会话常驻会与
/// Steam Overlay / EA IGO Overlay 抢同一条 DX11 SwapChain，实测致《泰坦陨落 2》在温会话
/// 重建后数分钟内崩两次）。老爷 2026-10-09 决定取消该豁免，让 Steam 游戏与其它平台完全同权，
/// 截图体验一致（首张即为温的 ~11ms）。
/// 【须知】豁免取消意味着上述 SwapChain 争抢风险重新暴露于 DX11 + 多 Overlay 游戏——
/// 这是老爷知悉并接受的取舍；若日后同类游戏再现崩溃，第一嫌疑点即在此。
///
/// 本函数被追踪循环**每拍调用**（见 `lib.rs` 阶段 3），因此刻意做成三级漏斗，越往后越贵：
/// 1. 取前台 hwnd —— 纯 Win32 查询，**不碰任何锁**；
/// 2. 查温会话挂在哪个窗口 —— `try_lock`，同样**不碰 tracker 锁**；
///    命中"已经挂在这个窗口上"就直接收工（绝大多数拍都停在这一步）；
/// 3. 判定"前台是不是被追踪的游戏"——这一步要持 **tracker 锁**并做一次进程路径查询，
///    而 tracker 锁正是截图关键路径第 2 步也要拿的锁。能用前两步挡掉就别抢它，
///    免得给"按键 → 画面到手"那条十几毫秒的链路掺入抖动。
///
/// 实际建会话与等首帧都在后台线程做，绝不阻塞追踪循环。预建失败是常态允许情况
/// （游戏还在启动、窗口最小化），静默即可。
pub fn maybe_prime_warm_session(tracker: &Arc<Mutex<PlayTimeTracker>>) {
    use crate::core::capture::WarmTarget;

    // ① 前台 hwnd：纯 Win32 查询，不持锁
    let Ok(foreground) = Window::foreground() else {
        return;
    };
    let hwnd = foreground.as_raw_hwnd() as isize;

    // ② 温会话状态：try_lock，不持 tracker 锁
    match crate::core::capture::warm_session_target() {
        // 会话已经挂在这个窗口上 → 无事可做
        WarmTarget::Window(h) if h == hwnd => return,
        // 槽位正忙（别的线程正在建/销毁会话）→ 已经有人在干活，本拍不必插手
        WarmTarget::Busy => return,
        // 没有会话 / 挂在别的窗口上 → 才需要往下判定
        _ => {}
    }

    // ③ 昂贵判定：前台是不是被追踪的游戏（持 tracker 锁）。未命中即返回，本节无额外代价。
    //    命中后所有平台一律照常预建，不再有 Steam 分支。
    if foreground_tracked_game_id(tracker, &foreground).is_none() {
        return;
    }

    if let Err(e) = std::thread::Builder::new()
        .name("gv-wgc-prime".to_string())
        .spawn(move || crate::core::capture::prime_warm_session(hwnd))
    {
        tracing::warn!("[截图] 无法创建温会话预建线程: {e}");
    }
}

/// 解析「当前要截图的窗口」：正常走 `Window::foreground()`，失败时走兜底链路。
///
/// 返回值两态（见 `ForegroundProbe`），对应 `trigger_screenshot` 里两种处置：
/// - `Resolved(window)`：正常拿到前台窗口（**绝大多数情况走这条，零额外开销**）；
/// - `Absent`：连"当前有没有前台窗口"都取不到 —— 已经过兜底仍为空，属系统层面的前台
///   句柄缺失，与"人在别的程序里"是两回事，故映射到独立的 `NoForegroundWindow` 提示语。
///
/// 【为什么抽成函数】把"取窗口"这一件事与 `trigger_screenshot` 的主体分开，一是让
/// 「成功路径一次返回、零额外开销」这条不变量在代码上一目了然（能在返回值里读出），
/// 二是兜底的两条分支（温会话窗口 / 直查重试）与 `capture::foreground_hwnd_fallback`
/// 的职责划分更清晰。每条失败分支照旧留日志（可观测性铁律）。
///
/// 【兜底为什么必要（2026-10-06，真三国无双3重制版）】详见
/// `capture::foreground_hwnd_fallback` 的文档：UE 启动器壳 + 真身双进程在全屏独占下，
/// `GetForegroundWindow()` 会间歇性返回 NULL，旧实现就此放弃 → 截图键表现为彻底失灵。
fn resolve_foreground_window() -> ForegroundProbe {
    match Window::foreground() {
        Ok(w) => ForegroundProbe::Resolved(w),
        Err(e) => match crate::core::capture::foreground_hwnd_fallback() {
            Some(hwnd) => {
                tracing::warn!("[截图] 取前台窗口失败({e:?})，兜底命中窗口 {hwnd:#x}，继续截图");
                ForegroundProbe::Resolved(Window::from_raw_hwnd(hwnd as *mut std::ffi::c_void))
            }
            None => {
                tracing::warn!(
                    "[截图] 当前无前台窗口（直查与重试均返回空），放弃: {e:?}"
                );
                ForegroundProbe::Absent
            }
        },
    }
}

/// `resolve_foreground_window` 的结果：拿到窗口 / 系统层面前台窗口为空。
enum ForegroundProbe {
    /// 成功解析出前台窗口
    Resolved(Window),
    /// 系统当前没有前台窗口（`GetForegroundWindow()` 为空，且兜底重试也未命中）
    Absent,
}

/// 截图执行体（由 `dispatch_screenshot_async` 在独立线程里调用）。
///
/// 逻辑（与 Steam 对齐，仅限从本库启动的游戏）：
/// 1. 取前台窗口 + PID；进程名读取失败时退化为"路径的文件名"（提权进程读不到模块名）；
/// 2. 本库没有任何会话（活跃 + 待命都为 0）→ 忽略；
/// 3. 按「进程名匹配 **或** 进程路径落在安装目录下」反查游戏；活跃会话不中再试**待命**会话
///    （平台游戏进程已现身但 10 秒轮询尚未转正的窗口期，游戏就在眼前，照常截图）；
/// 4. WGC 抓屏（HDR 源 → tonemap → PNG），按**会话 exe 名**归档（与手账/详情页同口径）。
///
/// 【所有平台一视同仁（2026-10-09）】不再对 Steam 游戏静默退让：Steam / Epic / 本地走完全
/// 相同的链路，按键即截。
///
/// 每条返回分支都会写日志，见下方"可观测性铁律"。
pub fn trigger_screenshot(
    db: &Arc<Mutex<Database>>,
    tracker: &Arc<Mutex<PlayTimeTracker>>,
) -> Option<ScreenshotOutcome> {
    // 全程计时起点：用来量"按键 → 画面到手"这一关键路径（日志里给老爷看实测值）。
    let t_start = std::time::Instant::now();

    // 1. 取前台窗口 + PID + 进程名
    //
    // 【可观测性铁律】本函数每条失败分支都必须留下日志。此前 4 条分支只播个提示音就返回，
    // 而提示音在游戏里未必听得见、toast 又藏在应用窗口里，导致"按了 F9 毫无反应"类问题
    // 完全没有线索（排查 Epic 截图失效时被迫用外部探针反推）。任何新增分支同理。
    //
    // 【兜底：NoActiveWindow 不再直接放弃（2026-10-06，真三国无双3重制版实机）】
    // 该游戏（UE 启动器壳 + 真身双进程）在全屏独占下，`GetForegroundWindow()` 会**间歇性**
    // 返回 NULL —— 同一窗口的温会话彼时还挂得好好的（预建成功过），说明是系统前台句柄的
    // 瞬态抖动，不是窗口不存在。旧实现在这里直接 return，等于把"抖了一下"当"没有游戏在跑"，
    // 四次按键四次失败，用户看到的是截图键彻底失灵。
    // 现改为：`Window::foreground()` 失败时先走 `foreground_hwnd_fallback()`（直查前台窗口
    // 并极短重试 → 仍为空才退用温会话已挂的 hwnd），只有全部落空才按原样放弃。
    // **成功路径完全不变**：能取到前台窗口就一次返回，不引入任何额外查询或延迟。
    let foreground = match resolve_foreground_window() {
        ForegroundProbe::Resolved(w) => w,
        ForegroundProbe::Absent => {
            screenshot::play_feedback(screenshot::FeedbackTone::Notice);
            return Some(ScreenshotOutcome::NoForegroundWindow);
        }
    };
    // PID 先行：即使后续取名失败，日志里也要有 pid 可追
    let pid = match foreground.process_id() {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("[截图] 取前台窗口 PID 失败（进程可能已退出），放弃: {e:?}");
            screenshot::play_feedback(screenshot::FeedbackTone::Notice);
            return Some(ScreenshotOutcome::ForegroundMismatch);
        }
    };
    let hwnd = foreground.as_raw_hwnd() as isize;

    // 2. 识别前台游戏（取路径 + 取进程名 + 匹配活跃/待命会话，一次持锁完成）
    // 返回值：matched_game_id = 命中的游戏；archive_name = 截图归档用的 exe 名（会话 exe_name，
    // 与手账/详情页同口径），二者与"前台进程名"是三件不同的事，勿混用。
    let (matched_game_id, archive_name) = {
        let mut tracker_guard = lock_or_recover(tracker);

        // 进程完整路径：sysinfo 走 PROCESS_QUERY_LIMITED_INFORMATION，跨完整性级别也能读，
        // 是"进程名对不上"场景（Epic 启动器壳 / Steam 无 exe 名 / 提权游戏）的唯一依据。
        let full_path = tracker_guard.process_path(pid);

        // 进程名：windows-capture 走 GetModuleBaseNameW，需要 PROCESS_VM_READ ——
        // 对提权/受保护进程会返回 ACCESS_DENIED（实测本机 325 个进程里 139 个打不开）。
        // 以前这里直接放弃（静默失配），现改为退化成"路径的文件名"：路径来自 LIMITED 查询，
        // 拿到的同样是 exe 文件名，足以完成匹配与目录命名。
        let process_name = match foreground.process_name() {
            Ok(n) => n,
            Err(e) => {
                let from_path = full_path
                    .as_deref()
                    .and_then(|p| p.rsplit(['\\', '/']).next())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                match from_path {
                    Some(name) => {
                        tracing::warn!(
                            "[截图] 读进程名失败(pid {pid}: {e:?})，改用路径文件名 {name}"
                        );
                        name
                    }
                    None => {
                        tracing::warn!(
                            "[截图] 读进程名失败且取不到进程路径 (pid {pid}: {e:?})，放弃"
                        );
                        screenshot::play_feedback(screenshot::FeedbackTone::Notice);
                        return Some(ScreenshotOutcome::ForegroundMismatch);
                    }
                }
            }
        };

        let (n_active, n_pending) = tracker_guard.session_counts();
        if n_active == 0 && n_pending == 0 {
            tracing::info!("[截图] 前台 {process_name} (pid {pid})，但本库没有任何会话，忽略");
            screenshot::play_feedback(screenshot::FeedbackTone::Notice);
            return Some(ScreenshotOutcome::NoActiveGame);
        }

        let id = match tracker_guard.find_active_game_by_process(&process_name, full_path.as_deref()) {
            Some(id) => {
                tracing::info!(
                    "[截图] 前台命中游戏 {id}（进程 {process_name} pid {pid} 路径 {full_path:?}）"
                );
                id
            }
            None => {
                // 待命期兜底：平台游戏进程已现身但 10 秒轮询尚未转正时，
                // 用户看到画面就会按截图键——此时进程确凿在跑，照常截图。
                match tracker_guard
                    .find_pending_game_by_process(&process_name, full_path.as_deref())
                {
                    Some(id) => {
                        tracing::info!(
                            "[截图] 前台命中**待命**会话 {id}（进程 {process_name} pid {pid} \
                             路径 {full_path:?}；尚未转正，先截图、不计时）"
                        );
                        id
                    }
                    None => {
                        tracing::warn!(
                            "[截图] 前台进程与会话均不匹配，忽略（进程 {process_name} pid {pid} \
                             路径 {full_path:?}，活跃 {n_active} 个 / 待命 {n_pending} 个）"
                        );
                        screenshot::play_feedback(screenshot::FeedbackTone::Notice);
                        return Some(ScreenshotOutcome::ForegroundMismatch);
                    }
                }
            }
        };

        // 归档命名：以**会话的 exe_name** 建目录（即 games.exe_name），与手账、
        // 游戏详情页定位截图目录的口径完全一致；前台进程名只用于"反查是哪款游戏"。
        // 二者在本地游戏上通常相同；平台游戏则可能不同（Epic 启动器壳场景：LaunchExecutable
        // 往往是 Launcher.exe / PlayRDR2.exe），此时按前台进程名建目录会得到 UI 永远找不到的死目录。
        let archive_name = tracker_guard
            .session_exe_name(&id)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| process_name.clone());
        if !archive_name.eq_ignore_ascii_case(&process_name) {
            tracing::info!(
                "[截图] 归档命名取会话 exe 名 {archive_name}（前台进程为 {process_name}）"
            );
        }
        (id, archive_name)
    };

    // 3. 关键路径上只留一次主键查询（微秒级）：把游戏条目查出来，供抓帧后的落盘目录解析使用。
    //
    // 【为什么全压到这里（2026-09-22 链路重排）】旧实现在抓帧**之前**就把
    // 「查游戏 + 读设置 + 查手账 + 解析落盘目录」全做完了，其中解析落盘目录要对截图根目录
    // 做 read_dir + 逐目录计数 —— 实测机械盘冷缓存下 `H:\GameCapture`（190 个子目录）要 **411ms**，
    // 这段时间全压在"按键 → 画面到手"的关键路径上。现在这里只留一次主键查询（微秒级），
    // 读设置 / 查手账 / 解析目录 / tonemap / PNG / 写盘全部后移到抓帧之后。
    //
    // 【2026-10-09 取消 Steam 静默退让】此前这里会按 platform 判定，Steam 游戏直接返回
    // `PlatformExcluded`（不截图、不响快门，让给 Steam 自带截图）。老爷决定所有平台统一支持
    // 截图，故该判定已移除 —— Steam 游戏与 Epic / 本地游戏走完全相同的链路。
    let matched_game = {
        let db_guard = lock_or_recover(db);
        // 【不可用 .ok().flatten() 吞掉错误】那会把「查不到」与「查失败」归并成同一个 None，
        // 数据库故障会被静默成"看起来一切正常"。此处显式区分并记日志（与截图链路既有教训一致）。
        match db_guard.get_game_by_id(&matched_game_id) {
            Ok(g) => g,
            Err(e) => {
                tracing::error!("[截图] 查询游戏条目失败: {e}");
                screenshot::play_feedback(screenshot::FeedbackTone::Error);
                return Some(ScreenshotOutcome::Failed {
                    message: format!("查询游戏失败: {e}"),
                });
            }
        }
    };

    // 4. 【关键路径终点】响快门 + 抓帧
    //
    // 快门音前置（2026-09-22 老爷拍板，与 Steam 行为一致）：受理成立即响，不再等到 PNG 落盘
    // ——旧实现把提示音排在最后，用户听到的那一声就等于整条链路的总时长。
    // 若后续抓帧/落盘失败，错误音会打断它（PlaySound 的异步语义）：最坏情况是"先一声成功、
    // 再一声失败"，这是为响应速度刻意接受的取舍。
    screenshot::play_feedback(screenshot::FeedbackTone::Success);

    let frame = match screenshot::capture_frame(hwnd) {
        Ok(f) => f,
        Err(e) => {
            // 【关键】必须记日志。之前 WGC 失败只发前端 toast，而截图时焦点
            // 在游戏上根本看不到，日志里也一片空白 —— 排查时线索彻底断掉。
            tracing::error!("[截图] WGC 抓屏失败 (pid {pid}, 归档名 {archive_name}): {e}");
            screenshot::play_feedback(screenshot::FeedbackTone::Error);
            return Some(ScreenshotOutcome::Failed { message: e.to_string() });
        }
    };
    tracing::info!(
        "[截图] 按键 → 画面到手 {:.1} ms（归档名 {archive_name}）",
        t_start.elapsed().as_secs_f64() * 1000.0
    );

    // 5. 落盘目标解析 + 色调映射 + 写盘：全部在抓帧之后（画面已经冻结，这里慢不影响体感）
    let t_save = std::time::Instant::now();
    let target = {
        let db_guard = lock_or_recover(db);

        let settings = match Settings::load_from_db(&db_guard) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("[截图] 读取截图目录设置失败: {e}");
                screenshot::play_feedback(screenshot::FeedbackTone::Error);
                return Some(ScreenshotOutcome::Failed { message: format!("读取设置失败: {e}") });
            }
        };

        // 手账条目（含其指定的截图目录与英文题名）与候选名统一由 capture_target_inputs 组装，
        // 与「详情页显示 / 打开截图文件夹」走同一套口径。
        let (candidates, journal_dir) = match matched_game.as_ref() {
            Some(g) => capture_target_inputs(&db_guard, g),
            None => (Vec::new(), None),
        };

        let root = std::path::PathBuf::from(crate::utils::path::expand_env_vars(
            &settings.screenshot_dir,
        ));
        let target = screenshot::resolve_capture_target(
            &root,
            &candidates,
            journal_dir.as_deref(),
            // 兜底：会话 exe 名（题名全空时才用得上）
            &archive_name,
        );
        tracing::info!(
            "[截图] 落盘 {}（命名来源：{}；候选名 {:?}）",
            target.dir.display(),
            target.source.label(),
            candidates
        );
        target
    };

    match screenshot::save_frame(&frame, hwnd, &target.dir, &target.stem) {
        Ok(r) => {
            tracing::info!(
                "[截图] 后处理 + 落盘 {:.1} ms（按键至今合计 {:.1} ms）",
                t_save.elapsed().as_secs_f64() * 1000.0,
                t_start.elapsed().as_secs_f64() * 1000.0
            );
            Some(ScreenshotOutcome::Captured {
                path: r.path,
                process_name: r.process_name,
                width: r.width,
                height: r.height,
                tone_map_path: tone_path_str(r.tone_map_path).to_string(),
            })
        }
        Err(e) => {
            tracing::error!("[截图] 后处理/落盘失败 (pid {pid}, 归档名 {archive_name}): {e}");
            screenshot::play_feedback(screenshot::FeedbackTone::Error);
            Some(ScreenshotOutcome::Failed { message: e.to_string() })
        }
    }
}

/// 截图触发去重闸门的复位守卫。
///
/// 用 Drop 复位而不是在末尾手写 `store(false)`：`trigger_screenshot` 一旦 panic
/// （抓帧/色调映射/PNG 编码里任何一处越界），手写复位就永远执行不到，
/// 闸门卡在"处理中"会让**两个通道一起永久失效**，用户看到的是"截图键彻底不灵了"。
/// 项目未设 `panic = "abort"`，展开会跑 Drop，故守卫足以兜住。
struct ShotInFlightGuard;

impl Drop for ShotInFlightGuard {
    fn drop(&mut self) {
        SHOT_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

/// 截图触发的**唯一入口**（全局热键通道 + 键盘钩子通道共用）。
///
/// 【双通道去重】桌面/窗口化场景下两条通道都会在按下瞬间到达（钩子回调先于 WM_HOTKEY），
/// 由 `SHOT_IN_FLIGHT` 收口：先到者截图，后到者被忽略——效果仍是"一按一张"。
///
/// 【调用约束】`source` 只用于日志；本函数**必须保持轻量**（只做去重与投递）：
/// 键盘钩子回调同步阻塞全系统输入，绝不能在里面做日志、锁或抓屏。
pub fn dispatch_screenshot_async(
    app_handle: tauri::AppHandle,
    db: Arc<Mutex<Database>>,
    tracker: Arc<Mutex<PlayTimeTracker>>,
    source: &'static str,
) {
    if SHOT_IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }
    // 【守卫必须在 spawn 之前构造】`std::thread::spawn` 在线程创建失败时会 panic：
    // 若把 `ShotInFlightGuard` 放在闭包里，闭包就永不执行、守卫永不构造 —— 闸门永久卡在
    // true，全局热键与键盘钩子**两条通道一起失效**，用户看到的是"截图键彻底不灵了"。
    // 守卫提前持有、随闭包 move 进子线程：闭包内 panic、或线程压根没起来（闭包被丢弃），
    // 两种情况都由 Drop 复位。
    let guard = ShotInFlightGuard;
    // 【关键】独立线程执行：trigger_screenshot 里的 WGC 抓帧（最长 8s 超时）
    // + tonemap + PNG 编码都是秒级阻塞操作，热键回调跑在 tauri 主事件循环线程上，
    // 直接执行会让整个应用 UI 假死。
    // 用 `Builder::spawn` 而非 `thread::spawn`：线程创建失败时前者返回 Err（可记日志），
    // 后者直接 panic，而调用方可能是键盘钩子回调 —— 绝不能在那里展开。
    let spawned = std::thread::Builder::new()
        .name("gv-screenshot".to_string())
        .spawn(move || {
            let _guard = guard;
            tracing::info!("[截图] {source} 触发");
            if let Some(outcome) = trigger_screenshot(&db, &tracker) {
                let _ = app_handle.emit("screenshot-taken", &outcome);
            }
        });
    if let Err(e) = spawned {
        // 双保险：Err 时闭包已被丢弃、守卫的 Drop 已复位过；这里再显式复位一次，
        // 保证任何未来的改法都不会让闸门卡死。
        SHOT_IN_FLIGHT.store(false, Ordering::SeqCst);
        tracing::error!("[截图] 无法创建截图线程，本次触发放弃: {e}");
    }
}

/// 注册全局截图热键并绑定处理器（on_shortcut 同时完成注册 + 绑定）。
/// 供启动时与设置变更时复用。
pub fn register_screenshot_hotkey(
    app: &tauri::AppHandle,
    hotkey: &str,
    db: Arc<Mutex<Database>>,
    tracker: Arc<Mutex<PlayTimeTracker>>,
) -> Result<(), String> {
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

    if hotkey.trim().is_empty() {
        tracing::warn!("截图热键为空，跳过注册");
        return Ok(());
    }
    // 供回调内日志使用（闭包需 'static，故取自有 String）
    let hotkey_owned = hotkey.to_string();
    app.global_shortcut()
        .on_shortcut(hotkey, move |app_handle, _shortcut, event| {
            if event.state() == ShortcutState::Pressed {
                // 【可观测性铁律】这行是第一手证据：有它 = 注册热键通道生效；
                // 游戏内按了却没有它、而下面"键盘钩子 触发"有记录 = 走的正是兜底通道。
                tracing::info!("[截图] 全局热键 {} 按下", hotkey_owned);
                dispatch_screenshot_async(
                    app_handle.clone(),
                    db.clone(),
                    tracker.clone(),
                    "全局热键",
                );
            }
        })
        .map_err(|e| e.to_string())
}

/// 截图目录信息（供前端展示路径与已有截图数量）
#[derive(Debug, Clone, serde::Serialize)]
pub struct ScreenshotDirInfo {
    /// 解析后的目录路径（已展开环境变量；未创建也可能返回）
    pub path: String,
    /// 该目录当前是否已在磁盘上存在
    pub exists: bool,
    /// 目录下已有的图片文件数量（仅统计当前层，不递归）
    pub count: usize,
    /// 定位来源："manual"(手账手动指定) | "game"(同名游戏/该游戏的 exe) | "tombstone"(游戏已删除，借墓碑) | "root"(截图根目录)
    pub source: String,
}

/// 截图目录的定位来源（给前端标注用）
const SRC_MANUAL: &str = "manual";
const SRC_GAME: &str = "game";
const SRC_TOMBSTONE: &str = "tombstone";
const SRC_ROOT: &str = "root";

/// 解析截图目录，返回 (目录, 来源标记)。
///
/// **与截图落盘同口径**（2026-09-14 统一）：两条路都经由 `capture_target_inputs` +
/// `screenshot::resolve_capture_target`，即「手账指定（空壳除外）→ 候选名命中的既有含图目录 →
/// 按题名新建」，保证"截图写进哪个目录，界面就看哪个目录"。
///
/// - 传 `Some(game_id)`：候选名依次为 手账英文名 → 库内题名 → exe 名 → 安装目录名；
/// - 传 `Some(review_id)`：候选名依次为 手账英文名 → 手账题名 → 认领到的游戏条目
///   （库内题名 / exe 名 / 安装目录名）→ 墓碑 exe 名（活条目没有 exe 名、或游戏已删除时才借）；
///   候选名与手账指定都取不到时才返回错误，引导用户手动指定目录；
/// - 都不传：直接返回截图根目录（设置页用）。
fn resolve_screenshot_dir(
    db: &Arc<Mutex<Database>>,
    game_id: Option<&str>,
    review_id: Option<&str>,
) -> Result<(std::path::PathBuf, &'static str), String> {
    let db_guard = lock_or_recover(db);
    let settings = Settings::load_from_db(&db_guard).map_err(|e| e.to_string())?;

    let root = || {
        std::path::PathBuf::from(crate::utils::path::expand_env_vars(&settings.screenshot_dir))
    };

    if let Some(review_id) = review_id {
        let review = db_guard
            .get_review_by_id(review_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "手账条目不存在".to_string())?;

        // 候选名与"手账指定目录"按 **截图落盘同一规则** 解析（`resolve_capture_target`）。
        //
        // 旧实现是「手动指定 → 同名游戏 exe 目录 → 同名墓碑 exe 目录」直接把目录返回，
        // 与写入侧的新规则（手账指定 → 标题既有目录 → 标题新建）口径不同：手账指定的目录若已只剩
        // 空壳、或 exe 名目录是空的，界面就会盯着一个永远不会有图的目录，而新截图其实落在按标题
        // 命中的目录里 —— 又是一次"以为没截上"。现在两侧共用同一套解析。
        //
        // 候选名顺序：手账英文名 → 手账题名 → **认领到的游戏库条目**（库内题名 / 安装程序名 /
        // 安装目录名）→ 墓碑 exe 名（活条目自己有 exe 名时不借，避免无谓扩大候选）。
        //
        // 【共享截图库，2026-11-29 实机】此前手账只从同名游戏借 `exe_name`，而 Steam 条目常常
        // 没有 exe 名：《影之刃零》`exe_name` 为空、`install_path = L:\SteamLibrary\steamapps\common\PBZ`，
        // 截图全在 `H:\GameCapture\PBZ`（121 张）。游戏详情页凭"安装目录名"这一档看得见，手账
        // 却按英文题名另建 `Phantom Blade Zero` 空目录 —— 同一款游戏成了两摊截图库。
        // 现在按名认领游戏库条目（`name`/`name_en` 2×2 交叉，与手账时长认领、墓碑认领同口径），
        // 直接并入 `game_side_candidates` 的完整候选，与写入侧 / 游戏详情页永远同口径。
        let mut candidates: Vec<String> = Vec::new();
        if let Some(en) = review
            .name_en
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            candidates.push(en.to_string());
        }
        if !review.name.trim().is_empty() {
            candidates.push(review.name.clone());
        }

        // 名字全空的条目无从认领（更不能让空串"命中"任意条目 —— 与 `pick_play_time` 同一条防线），
        // 保持候选为空，由下方统一报错引导手动指定。
        let mut from_tombstone = false;
        if !review.name.trim().is_empty() {
            let mut keys: Vec<String> = vec![review.name.trim().to_string()];
            if let Some(en) = review
                .name_en
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                keys.push(en.to_string());
            }

            // 活条目的 exe 名是「游戏自己就能定位截图库」的证据。没有它（Steam 条目常为空，
            // 或删掉后手动加回的裸条目）就仍要借墓碑 —— 否则新条目会把老截图挡在门外。
            // 这是旧实现 `has_live_exe` 那条口径的延续：20:10 收紧成「认领不到活条目才借」
            // 时误砍了这条路，2026-11-29 复审补回。
            let mut has_live_exe = false;
            if let Some(game) = db_guard
                .find_game_by_any_name(&keys)
                .map_err(|e| e.to_string())?
            {
                has_live_exe = game
                    .exe_name
                    .as_deref()
                    .map(|exe| !screenshot::process_stem(exe).is_empty())
                    .unwrap_or(false);
                for name in game_side_candidates(&game) {
                    if !candidates.iter().any(|c| c.eq_ignore_ascii_case(&name)) {
                        candidates.push(name);
                    }
                }
            }

            // 墓碑的名字键同样比 name / name_en：手账题名是中文、墓碑里只记了英文原名
            // （或反之）时，先试题名再试英文名。借来的 exe 名排在游戏候选之后，
            // 由 `pick_existing_dir` 按「目录确实含图」决定采不采信。
            if !has_live_exe {
                let mut tomb_exe = db_guard
                    .find_tombstone_exe_by_name(&review.name)
                    .map_err(|e| e.to_string())?;
                if tomb_exe.is_none() {
                    if let Some(en) = review
                        .name_en
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(review.name.trim()))
                    {
                        tomb_exe = db_guard
                            .find_tombstone_exe_by_name(en)
                            .map_err(|e| e.to_string())?;
                    }
                }
                if let Some(exe) = tomb_exe {
                    let stem = screenshot::process_stem(&exe);
                    if !stem.is_empty() {
                        if !candidates.iter().any(|c| c.eq_ignore_ascii_case(&stem)) {
                            candidates.push(stem);
                        }
                        from_tombstone = true;
                    }
                }
            }
        }

        if candidates.is_empty() {
            return Err(format!(
                "未找到《{}》的截图目录，可在下方手动指定截图文件夹",
                review.name
            ));
        }

        // 【锁外枚举】（2026-10-05）`resolve_capture_target` 要 read_dir 截图根目录
        // （Steam/NVIDIA 目录动辄上千子目录，慢盘上游可达数百毫秒）。DB 数据至此已全部取完，
        // 先释放全局库锁再做目录 IO —— 否则每秒一次的时长轮询、成就结算、统计查询全要排队。
        drop(db_guard);
        let target = screenshot::resolve_capture_target(
            &root(),
            &candidates,
            review.screenshot_dir.as_deref(),
            "",
        );
        let source = match target.source {
            screenshot::CaptureDirSource::Journal => SRC_MANUAL,
            _ if from_tombstone => SRC_TOMBSTONE,
            _ => SRC_GAME,
        };
        return Ok((target.dir, source));
    }

    let Some(game_id) = game_id else {
        return Ok((root(), SRC_ROOT));
    };

    let game = db_guard
        .get_game_by_id(game_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "游戏不存在".to_string())?;

    // 【与截图写入同口径】此前这里只按 `games.exe_name` 定位，而写入侧已改成
    // 「手账指定 → 标题既有目录 → 标题新建」：两边一分叉就会出现"图截进了 `God of War`（569 张），
    // 详情页却盯着空的 `GoW` 说暂无截图"（实机案例，2026-09-14）。
    // 现在两侧共用 `capture_target_inputs` + `resolve_capture_target`，写哪里、看哪里永远一致。
    let (candidates, journal_dir) = capture_target_inputs(&db_guard, &game);
    // 同上：目录枚举放到锁外（DB 数据已取齐，这里只差 IO）
    drop(db_guard);
    if !candidates.is_empty() {
        let target = screenshot::resolve_capture_target(
            &root(),
            &candidates,
            journal_dir.as_deref(),
            game.exe_name.as_deref().unwrap_or_default(),
        );
        let source = match target.source {
            screenshot::CaptureDirSource::Journal => SRC_MANUAL,
            _ => SRC_GAME,
        };
        return Ok((target.dir, source));
    }

    // 题名、exe 名、安装目录都取不到（异常数据）→ 退回截图根目录
    Ok((root(), SRC_ROOT))
}

/// 打开截图文件夹（在文件管理器中）
///
/// - 传 `game_id`：打开该游戏的截图目录（无 exe_name 时退回截图根目录）；
/// - 传 `review_id`：打开手账条目的截图目录（手动指定 > 同名游戏 > 同名墓碑）；
/// - 都不传：打开截图根目录（设置页入口）。
///
/// 目录不存在时创建，保证「打开」总能成功。
///
/// `(async)`（2026-10-05）：解析要枚举截图根目录（Steam/NVIDIA 目录动辄上千子目录），
/// 留在主线程会在锁被占时卡住整个 IPC 队列。
#[tauri::command(async)]
pub fn open_screenshot_dir(
    db: State<'_, Arc<Mutex<Database>>>,
    app_handle: tauri::AppHandle,
    game_id: Option<String>,
    review_id: Option<String>,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;

    let (target, _source) = resolve_screenshot_dir(&db, game_id.as_deref(), review_id.as_deref())?;

    // 目录不存在则创建（保证"打开"总能成功）
    std::fs::create_dir_all(&target).map_err(|e| format!("创建截图目录失败: {e}"))?;

    app_handle
        .opener()
        .open_path(target.to_string_lossy(), None::<&str>)
        .map_err(|e| format!("打开截图文件夹失败: {e}"))?;

    Ok(())
}

/// 查询截图目录信息（路径 / 是否存在 / 已有截图数量 / 定位来源），不创建目录。
/// 传 `game_id` 查该游戏目录，传 `review_id` 查手账条目目录，都不传查截图根目录。
///
/// `(async)`（2026-10-05）：**打开游戏详情抽屉即调用**，而 `count_images` 要枚举整个
/// 截图目录（老爷的截图库 3,598+ 张）。留在主线程时开抽屉会有可感知停顿。
#[tauri::command(async)]
pub fn get_screenshot_dir(
    db: State<'_, Arc<Mutex<Database>>>,
    game_id: Option<String>,
    review_id: Option<String>,
) -> Result<ScreenshotDirInfo, String> {
    let (target, source) = resolve_screenshot_dir(&db, game_id.as_deref(), review_id.as_deref())?;
    Ok(ScreenshotDirInfo {
        exists: target.exists(),
        count: screenshot::count_images(&target),
        path: target.to_string_lossy().to_string(),
        source: source.to_string(),
    })
}

/// 截图目录候选（手账「指定截图目录」选择器用）：截图根目录下含图片的子目录
#[derive(Debug, Clone, serde::Serialize)]
pub struct ScreenshotDirOption {
    /// 目录名（相对截图根目录）
    pub name: String,
    /// 目录内截图张数
    pub count: usize,
}

/// 列出可选的截图目录（截图根目录下的子目录，仅含有图目录，按名称排序）
#[tauri::command(async)]
pub fn list_screenshot_dirs(
    db: State<'_, Arc<Mutex<Database>>>,
) -> Result<Vec<ScreenshotDirOption>, String> {
    // 只借锁读设置，随后立刻释放：目录枚举要 read_dir + 逐目录 stat 计数，
    // 大截图库下会让所有其它 DB 命令排队（前端整体卡顿）。
    let root = {
        let db_guard = lock_or_recover(&db);
        let settings = Settings::load_from_db(&db_guard).map_err(|e| e.to_string())?;
        std::path::PathBuf::from(crate::utils::path::expand_env_vars(&settings.screenshot_dir))
    };

    Ok(screenshot::list_image_subdirs(&root)
        .into_iter()
        .map(|(name, count)| ScreenshotDirOption { name, count })
        .collect())
}

/// 查询截图热键注册状态：返回 None 表示注册成功，Some(err) 表示注册失败原因。
/// 前端启动时调用，失败则提示用户快捷键被占用、需更换。
#[tauri::command]
pub fn get_screenshot_hotkey_status(
    hotkey_error: State<'_, Arc<Mutex<Option<String>>>>,
) -> Option<String> {
    hotkey_error
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 开始录制手柄截图键：等待用户完成一次「按下 → 全部松开」的按压序列，
/// 期间同时按下的键即构成组合，结果经 `gamepad-hotkey-recorded` 事件回报；
/// 10 秒内没读到按键、或用户中途取消则回报 `gamepad-hotkey-record-failed`。
///
/// 【为什么录制不受"游戏运行中才轮询"的限制】那条口径是给**截图触发**定的省电规则
/// （不玩游戏不该耗电读手柄）；而录键是用户在设置页发起的显式操作，此时必须能读手柄，
/// 否则"设置手柄截图键"这件事在没开游戏时根本做不成。
#[tauri::command]
pub fn start_gamepad_hotkey_recording() -> Result<(), String> {
    crate::core::gamepad::start_recording()
}

/// 取消手柄截图键录制（用户中途放弃、或离开设置页）
#[tauri::command]
pub fn cancel_gamepad_hotkey_recording() {
    crate::core::gamepad::cancel_recording();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Review;

    fn mem_db(screenshot_dir: &str) -> Arc<Mutex<Database>> {
        let db = Database::new(std::path::Path::new(":memory:")).expect("内存库初始化失败");
        db.set_setting("screenshot_dir", screenshot_dir).unwrap();
        Arc::new(Mutex::new(db))
    }

    fn add_review(db: &Arc<Mutex<Database>>, name: &str, screenshot_dir: Option<&str>) -> String {
        let mut review = Review::new(name.to_string());
        review.screenshot_dir = screenshot_dir.map(|s| s.to_string());
        let id = review.id.clone();
        db.lock().unwrap().insert_review(&review).unwrap();
        id
    }

    /// 测试临时目录守卫：Drop 时清理
    struct TempDirGuard(std::path::PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 手账截图目录解析：**与截图落盘同口径**（2026-09-14 统一）。
    ///
    /// 回归对象一：Mafia: The Old Country 从游戏库删除后（只留墓碑），手账截图库曾整块失效；
    /// 回归对象二：手账里历史自动回填的**空壳目录**会把新截图一直吸走，而界面盯着它显示"暂无截图"。
    ///
    /// 全程在临时目录里造数据，绝不触碰用户真实的 `H:\GameCapture`。
    #[test]
    fn review_screenshot_dir_resolution_priority() {
        let tmp = std::env::temp_dir().join(format!("gv_rev_shot_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let _guard = TempDirGuard(tmp.clone());
        let db = mem_db(&tmp.to_string_lossy());

        let put_pngs = |name: &str, n: usize| {
            let dir = tmp.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for i in 0..n {
                std::fs::write(dir.join(format!("s{i}.png")), b"x").unwrap();
            }
        };

        // 1) 手动指定且该目录确实有图 → 最权威
        put_pngs("MafiaTheOldCountry", 3);
        let manual = add_review(&db, "Mafia: The Old Country", Some("MafiaTheOldCountry"));
        let (path, source) = resolve_screenshot_dir(&db, None, Some(&manual)).unwrap();
        assert_eq!(source, SRC_MANUAL);
        assert_eq!(path, tmp.join("MafiaTheOldCountry"));

        // 2) 游戏已从游戏库删除、仅墓碑留档 → 借墓碑 exe 名对上既有含图目录
        {
            let guard = db.lock().unwrap();
            guard
                .insert_tombstone(
                    &uuid::Uuid::new_v4().to_string(),
                    "四海兄弟：故乡",
                    Some("Mafia: The Old Country"),
                    Some("MafiaTheOldCountry.exe"),
                    "2026-09-10T13:26:02Z",
                )
                .unwrap();
        }
        let tomb = add_review(&db, "四海兄弟：故乡", None);
        let (path, source) = resolve_screenshot_dir(&db, None, Some(&tomb)).unwrap();
        assert_eq!(source, SRC_TOMBSTONE);
        assert_eq!(
            path,
            tmp.join("MafiaTheOldCountry"),
            "墓碑 exe 名要能对上既有目录（去掉 .exe 后缀后比对）"
        );

        // 3) 同名活条目借 exe（优先于墓碑）；题名目录有图 → 命中它，空的 `GoW` 不得被复用
        put_pngs("God of War", 5);
        put_pngs("GoW", 0); // 历史空壳：0 张
        {
            let guard = db.lock().unwrap();
            let mut game = crate::models::Game::new("God of War".to_string());
            game.exe_name = Some("GoW.exe".to_string());
            guard.upsert_game(&game).unwrap();
        }
        let live = add_review(&db, "God of War", None);
        let (path, source) = resolve_screenshot_dir(&db, None, Some(&live)).unwrap();
        assert_eq!(source, SRC_GAME);
        assert_eq!(path, tmp.join("God of War"));

        // 4) 手账指定的目录是空壳 → 视为失效，改按标题落进有图目录（本次修复的核心行为）
        let empty_journal = add_review(&db, "God of War", Some("GoW"));
        let (path, source) = resolve_screenshot_dir(&db, None, Some(&empty_journal)).unwrap();
        assert_ne!(source, SRC_MANUAL, "空壳手账目录不得被采信");
        assert_eq!(path, tmp.join("God of War"));

        // 5) 题名与 exe 名都取不到（名字全空）→ 报错引导手动指定
        let orphan = add_review(&db, "   ", None);
        let err = resolve_screenshot_dir(&db, None, Some(&orphan)).unwrap_err();
        assert!(err.contains("手动指定"), "错误文案应可操作: {}", err);

        // 6) 手动值含路径穿越 → 非法而忽略，改按题名推断，且绝不越出截图根目录
        let evil = add_review(&db, "God of War", Some(r"..\..\Windows"));
        let (path, _) = resolve_screenshot_dir(&db, None, Some(&evil)).unwrap();
        assert!(
            path.starts_with(&tmp),
            "不得越出截图根目录: {}",
            path.display()
        );
    }

    /// 【回归 2026-11-29】手账必须与游戏详情页共享同一份截图库，即便游戏条目没有 exe 名。
    ///
    /// 实机：《影之刃零》`exe_name` 为空、`install_path = L:\SteamLibrary\steamapps\common\PBZ`，
    /// 截图全在 `H:\GameCapture\PBZ`（121 张）。游戏详情页凭"安装目录名"看得见，手账却按英文题名
    /// 另建 `Phantom Blade Zero` 空目录 —— 同一款游戏成了两摊截图库。
    #[test]
    fn review_shares_screenshot_library_with_game_by_install_dir() {
        let tmp = std::env::temp_dir().join(format!("gv_rev_share_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let _guard = TempDirGuard(tmp.clone());
        let db = mem_db(&tmp.to_string_lossy());

        let put_pngs = |name: &str, n: usize| {
            let dir = tmp.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for i in 0..n {
                std::fs::write(dir.join(format!("s{i}.png")), b"x").unwrap();
            }
        };

        put_pngs("PBZ", 4);

        // 游戏：没有 exe 名，只有安装路径末级 `PBZ`
        let mut game = crate::models::Game::new("影之刃零".to_string());
        game.name_en = Some("Phantom Blade Zero".to_string());
        game.install_path = Some(r"L:\SteamLibrary\steamapps\common\PBZ".to_string());
        db.lock().unwrap().upsert_game(&game).unwrap();

        // 手账 1：中文题名 + 英文原名（与游戏 name 相等）
        let mut review = Review::new("影之刃零".to_string());
        review.name_en = Some("Phantom Blade Zero".to_string());
        let review_id = review.id.clone();
        db.lock().unwrap().insert_review(&review).unwrap();

        let (review_path, review_source) =
            resolve_screenshot_dir(&db, None, Some(&review_id)).unwrap();
        let (game_path, game_source) = resolve_screenshot_dir(&db, Some(&game.id), None).unwrap();

        assert_eq!(review_path, tmp.join("PBZ"), "手账应共享游戏详情页那份截图库");
        assert_eq!(review_path, game_path, "手账与游戏两条路必须解析到同一目录");
        assert_eq!(review_source, SRC_GAME);
        assert_eq!(game_source, SRC_GAME);

        // 手账 2：只填了英文名（中文题名与游戏对不上）→ 靠 name_en 交叉认领，同样共享
        let en_only = add_review(&db, "Phantom Blade Zero", None);
        let (path, _) = resolve_screenshot_dir(&db, None, Some(&en_only)).unwrap();
        assert_eq!(path, tmp.join("PBZ"), "靠 name_en 认领的游戏也必须共享截图库");
    }

    /// 【回归 2026-11-29 复审】删了又手动加回的游戏，新条目没有任何路径信息时，
    /// 手账仍要能靠墓碑 exe 名找回老截图库（旧版 `has_live_exe` 为 false 就会借；
    /// 20:10 收紧成「认领不到活条目才借」后曾把这条路砍掉）。
    #[test]
    fn review_falls_back_to_tombstone_when_live_game_has_no_exe() {
        let tmp = std::env::temp_dir().join(format!("gv_rev_tomb_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let _guard = TempDirGuard(tmp.clone());
        let db = mem_db(&tmp.to_string_lossy());

        let shot_dir = tmp.join("OldExeStem");
        std::fs::create_dir_all(&shot_dir).unwrap();
        for i in 0..3 {
            std::fs::write(shot_dir.join(format!("s{i}.png")), b"x").unwrap();
        }

        // 老条目删除后只留墓碑，exe 名是老截图目录的唯一线索
        db.lock()
            .unwrap()
            .insert_tombstone(
                &uuid::Uuid::new_v4().to_string(),
                "老游戏",
                None,
                Some("OldExeStem.exe"),
                "2026-11-01T00:00:00Z",
            )
            .unwrap();

        // 手动加回：名字对得上，但既没有 exe_name 也没有 install_path
        let game = crate::models::Game::new("老游戏".to_string());
        db.lock().unwrap().upsert_game(&game).unwrap();

        let review = add_review(&db, "老游戏", None);
        let (path, source) = resolve_screenshot_dir(&db, None, Some(&review)).unwrap();
        assert_eq!(path, shot_dir, "活条目没有 exe 名时仍应借墓碑找回老截图库");
        assert_eq!(source, SRC_TOMBSTONE);
    }

    /// 安装路径的末级常是技术性通用名，不得作为截图目录候选
    /// （用户截图根目录里确有含图的 `Content`(123) / `Common`(51)，误命中会把图截进无关目录）
    #[test]
    fn generic_install_dir_names_are_rejected() {
        for bad in [
            "Win32", "Binaries", "content", "  Common ", "Data", "Shipping", "x64", "Retail",
            "Support",
        ] {
            assert!(is_generic_dir_name(bad), "{bad} 应判为通用名");
        }
        for good in [
            "Mafia The Old Country",
            "DeathStrandingDC",
            "Red Dead Redemption",
            "H",
            "God of War",
            "MGSDelta",
        ] {
            assert!(!is_generic_dir_name(good), "{good} 不应判为通用名");
        }
    }

}
