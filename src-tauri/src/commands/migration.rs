//! 迁移包只包含数据，不从包里执行 SQL。表名与字段名来自本机。
use super::{
    games::{export_saves_backup_sync, is_reparse_point},
    lock_or_recover,
    memories::{image, photos, root},
};
use crate::{
    core::{Database, PlayTimeTracker},
    models::game::GameFilter,
    utils::path::{get_app_data_dir, get_covers_dir},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::State;
use uuid::Uuid;
use zip::{write::FileOptions, ZipArchive, ZipWriter};

type Db = Arc<Mutex<Database>>;
const TABLES: &[&str] = &[
    "games",
    "reviews",
    "game_tombstones",
    "play_sessions",
    "play_stats_daily",
    "play_stats_hourly",
    "play_baseline",
    "session_parts",
    "session_notes",
    "milestones",
    "achievement_unlocks",
    "shot_notes",
    "covers",
    "settings",
];
fn columns(db: &Database, t: &str) -> Result<Vec<String>> {
    let mut q = db.conn.prepare(&format!("PRAGMA table_info({t})"))?;
    let names = q
        .query_map([], |r| r.get(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    ensure!(!names.is_empty(), "缺少表 {t}");
    Ok(names)
}
fn snapshot(db: &Database, light: bool) -> Result<Value> {
    let mut data = json!({});
    for &t in TABLES {
        let fields = columns(db, t)?
            .iter()
            .map(|k| format!("'{k}',\"{k}\""))
            .collect::<Vec<_>>()
            .join(",");
        let filter = if t == "settings" {
            "WHERE key NOT IN ('llm_api_key','steamgriddb_api_key')"
        } else if light && t == "covers" {
            "WHERE 0"
        } else {
            ""
        };
        let sql = format!("SELECT json_group_array(json_object({fields})) FROM {t} {filter}");
        data[t] = serde_json::from_str(&db.conn.query_row(&sql, [], |r| r.get::<_, String>(0))?)?;
    }
    Ok(data)
}
fn apply(
    db: &Database,
    data: &Value,
    cover_base: &Path,
    shots: Option<&Path>,
    remap: Option<(&str, &str)>,
) -> Result<()> {
    let old_url = db.get_setting("llm_base_url")?;
    db.with_transaction(|| apply_rows(db, data, cover_base, shots, remap, old_url))
}
fn apply_rows(
    db: &Database,
    data: &Value,
    cover_base: &Path,
    shots: Option<&Path>,
    remap: Option<(&str, &str)>,
    old_url: Option<String>,
) -> Result<()> {
    for &t in TABLES {
        let rows = data[t].as_array().context("缺少数据表")?;
        let names = columns(db, t)?;
        let fields = names
            .iter()
            .map(|k| format!("\"{k}\""))
            .collect::<Vec<_>>()
            .join(",");
        let values = names
            .iter()
            .map(|k| format!("json_extract(value,'$.{k}')"))
            .collect::<Vec<_>>()
            .join(",");
        if t == "settings" {
            ensure!(
                rows.iter()
                    .all(|r| r["key"] != "llm_api_key" && r["key"] != "steamgriddb_api_key"),
                "不允许导入密钥"
            );
            db.conn.execute(
                "DELETE FROM settings WHERE key NOT IN ('llm_api_key','steamgriddb_api_key')",
                [],
            )?;
        } else {
            db.conn.execute(&format!("DELETE FROM {t}"), [])?;
        }
        db.conn.execute(
            &format!("INSERT INTO {t}({fields}) SELECT {values} FROM json_each(?1)"),
            [serde_json::to_string(rows)?],
        )?;
    }
    if db.get_setting("llm_base_url")? != old_url
        && db
            .get_setting("llm_api_key")?
            .is_some_and(|s| !s.is_empty())
    {
        db.set_setting(
            "llm_base_url",
            &old_url.unwrap_or_else(|| crate::models::settings::DEFAULT_LLM_BASE_URL.into()),
        )?;
        db.set_setting("llm_enabled", "false")?;
    }
    if let Some(path) = shots {
        db.set_setting("screenshot_dir", &path.display().to_string())?;
    }
    for (t, kind) in [("games", "game"), ("reviews", "review")] {
        db.conn.execute(&format!("UPDATE {t} SET cover_local=(SELECT ?1 || rel_path FROM covers WHERE owner_kind=?2 AND owner_id={t}.id AND kind='main')"),rusqlite::params![format!("{}\\",cover_base.display()),kind])?;
    }
    if let Some((from, to)) = remap {
        ensure!(
            !from.is_empty() && Path::new(to).is_absolute(),
            "无效的路径映射"
        );
        let from = from.trim_end_matches(['/', '\\']);
        let to = to.trim_end_matches(['/', '\\']);
        ensure!(!from.is_empty() && !to.is_empty(), "缺少路径前缀");
        for field in ["install_path", "exe_path"] {
            db.conn.execute(&format!("UPDATE games SET {field}=?1 || substr({field},length(?2)+1) WHERE lower(substr({field},1,length(?2)))=lower(?2) AND (length({field})=length(?2) OR substr({field},length(?2)+1,1) IN ('/','\\') OR substr(?2,-1) IN ('/','\\'))"),[to,from])?;
        }
    }
    Ok(())
}
fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.split('/').all(|s| {
            !s.is_empty()
                && !s.ends_with(['.', ' '])
                && !s.contains(['\\', ':', '\0'])
                && !matches!(
                    s.split('.')
                        .next()
                        .unwrap_or("")
                        .to_ascii_uppercase()
                        .as_str(),
                    "CON" | "NUL" | "PRN" | "AUX"
                )
        })
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn transfer(mut source: impl Read, mut dest: impl Write, limit: u64) -> Result<String> {
    let mut sha = Sha256::new();
    let mut n = 0u64;
    let mut buf = [0; 65536];
    loop {
        let len = source.read(&mut buf)?;
        if len == 0 {
            break;
        }
        n += len as u64;
        ensure!(n <= limit, "文件超过大小限制");
        sha.update(&buf[..len]);
        dest.write_all(&buf[..len])?;
    }
    Ok(format!("{:x}", sha.finalize()))
}
fn export(db: &Db, target: &Path, mode: &str, include_saves: bool) -> Result<()> {
    ensure!(matches!(mode, "light" | "standard" | "full"), "未知模式");
    ensure!(
        target
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("gamevault")),
        "请使用 .gamevault 后缀"
    );
    let (data, games, shots) = {
        let db = lock_or_recover(db);
        (
            snapshot(&db, mode == "light")?,
            db.get_games(&GameFilter::default())?,
            if mode == "full" {
                Some(root(&db)?)
            } else {
                None
            },
        )
    };
    let tmp = Temp(target.with_extension(format!("{}.tmp", Uuid::new_v4())));
    let saves = Temp(std::env::temp_dir().join(format!("{}.zip", Uuid::new_v4())));
    let mut files = BTreeMap::new();
    if include_saves && mode != "light" && games.iter().any(|g| !g.save_paths.is_empty()) {
        export_saves_backup_sync(&games, saves.0.to_str().context("路径错误")?)
            .map_err(anyhow::Error::msg)?;
        files.insert("saves.zip".to_string(), saves.0.clone());
    }
    for row in data["covers"].as_array().unwrap() {
        let rel = row["rel_path"].as_str().context("封面路径缺失")?;
        ensure!(valid(rel) && image(Path::new(rel)), "无效的封面路径");
        files.insert(format!("covers/{rel}"), get_covers_dir().join(rel));
    }
    if let Some(dir) = shots {
        for p in photos(&dir)? {
            let rel = p.strip_prefix(&dir)?.to_string_lossy().replace('\\', "/");
            ensure!(valid(&rel), "无效截图路径");
            files.insert(format!("screenshots/{rel}"), p);
        }
    }
    let mut zip = ZipWriter::new(File::create_new(&tmp.0)?);
    let opts = FileOptions::default().large_file(true);
    ensure!(files.len() < 200000, "文件数量超过迁移上限");
    let mut hashes = BTreeMap::new();
    zip.start_file("library.json", opts)?;
    hashes.insert(
        "library.json".to_string(),
        transfer(&serde_json::to_vec(&data)?[..], &mut zip, 512 << 20)?,
    );
    for (name, path) in files {
        ensure!(!is_reparse_point(&path), "跳过链接 {}", path.display());
        zip.start_file(
            &name,
            opts.compression_method(zip::CompressionMethod::Stored),
        )?;
        hashes.insert(
            name,
            transfer(
                File::open(&path).with_context(|| format!("读取失败 {}", path.display()))?,
                &mut zip,
                1 << 40,
            )?,
        );
    }
    zip.start_file("manifest.json", opts)?;
    serde_json::to_writer(
        &mut zip,
        &json!({"format":1,"mode":mode,"at":chrono::Utc::now().to_rfc3339(),"hashes":hashes}),
    )?;
    zip.finish()?.sync_all()?;
    drop(zip);
    fs::rename(&tmp.0, target)?;
    Ok(())
}
struct Stage(PathBuf, bool);
impl Drop for Stage {
    fn drop(&mut self) {
        if !self.1 {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
fn inspect(
    path: &str,
    app_data: &Path,
    restore: Option<(
        &Db,
        &Arc<Mutex<PlayTimeTracker>>,
        &str,
        Option<(&str, &str)>,
    )>,
) -> Result<Value> {
    let mut zip = ZipArchive::new(File::open(path)?)?;
    let mut buf = vec![];
    zip.by_name("manifest.json")?
        .take(32 << 20)
        .read_to_end(&mut buf)?;
    let token = format!("{:x}", Sha256::digest(&buf));
    let meta: Value = serde_json::from_slice(&buf)?;
    let hashes = meta["hashes"].as_object().context("缺少校验清单")?;
    ensure!(
        meta["format"] == 1 && hashes.len() + 1 == zip.len() && hashes.len() <= 200000,
        "不支持或不完整的迁移包"
    );
    if let Some((_, _, expected, _)) = restore {
        ensure!(expected == token, "文件已变化，请重新预览");
    }
    let id = Uuid::new_v4().to_string();
    let dir = app_data.join("imports").join(&id);
    let mut stage = None;
    if restore.is_some() {
        fs::create_dir_all(dir.parent().unwrap())?;
        fs::create_dir(&dir)?;
        stage = Some(Stage(dir.clone(), false));
    }
    let mut total = 0;
    let mut raw = vec![];
    let mut photos = 0;
    for (name, digest) in hashes {
        ensure!(valid(name), "无效路径");
        let mut file = zip.by_name(name)?;
        total += file.size().min(1 << 41);
        ensure!(total <= 1 << 40, "迁移包过大");
        let actual = if name == "library.json" {
            transfer(&mut file, &mut raw, 512 << 20)?
        } else {
            ensure!(
                name == "saves.zip"
                    || ((name.starts_with("screenshots/") || name.starts_with("covers/"))
                        && image(Path::new(name))),
                "不支持的文件"
            );
            if name.starts_with("screenshots/") {
                photos += 1;
            }
            if restore.is_some() {
                let dest = dir.join(name);
                fs::create_dir_all(dest.parent().unwrap())?;
                let size = file.size();
                transfer(file, File::create_new(dest)?, size)?
            } else {
                continue;
            }
        };
        ensure!(digest == &actual, "校验失败 {name}");
    }
    let mut data: Value = serde_json::from_slice(&raw)?;
    for t in TABLES {
        ensure!(data[*t].is_array(), "缺少 {t}");
    }
    let mut summary = json!({"token":token,"mode":meta["mode"],"at":meta["at"],"games":data["games"].as_array().unwrap().len(),"reviews":data["reviews"].as_array().unwrap().len(),"sessions":data["play_sessions"].as_array().unwrap().len(),"photos":photos,"bytes":total,"saves":hashes.contains_key("saves.zip")});
    if let Some((db, tracker, _, remap)) = restore {
        for t in ["games", "reviews", "game_tombstones"] {
            for row in data[t].as_array().unwrap() {
                Uuid::parse_str(row["id"].as_str().context("无效 ID")?)?;
            }
        }
        let covers = app_data.join("covers");
        for row in data["covers"].as_array_mut().unwrap() {
            let rel = row["rel_path"].as_str().context("缺少封面路径")?;
            ensure!(
                valid(rel) && hashes.contains_key(&format!("covers/{rel}")),
                "封面缺失"
            );
            row["rel_path"] = json!(format!("{id}/{rel}"));
        }
        let photos_dir = dir.join("screenshots");
        if meta["mode"] == "full" {
            fs::create_dir_all(&photos_dir)?;
        }
        // 库提交前再检查一次，避免在解包过程中启动了游戏。
        let tracker = lock_or_recover(tracker);
        ensure!(tracker.snapshot().is_empty(), "请先停止游戏计时与待命");
        let db = lock_or_recover(db);
        let rollback = dir.join("before.sqlite");
        db.conn
            .execute("VACUUM INTO ?1", [rollback.display().to_string()])?;
        let has_covers = dir.join("covers").exists();
        if has_covers {
            fs::create_dir_all(&covers)?;
            fs::rename(dir.join("covers"), covers.join(&id))?;
        }
        if let Err(e) = apply(
            &db,
            &data,
            &covers,
            (meta["mode"] == "full").then_some(photos_dir.as_path()),
            remap,
        ) {
            if has_covers {
                let _ = fs::rename(covers.join(&id), dir.join("covers"));
            }
            return Err(e);
        }
        stage.as_mut().unwrap().1 = true;
        summary["rollback"] = json!(rollback);
        if hashes.contains_key("saves.zip") {
            summary["savePath"] = json!(dir.join("saves.zip"));
        }
    }
    Ok(summary)
}
#[tauri::command]
pub async fn export_vault(
    db: State<'_, Db>,
    path: String,
    mode: String,
    saves: bool,
) -> Result<(), String> {
    let db = db.inner().clone();
    tauri::async_runtime::spawn_blocking(move || export(&db, Path::new(&path), &mode, saves))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}
#[tauri::command]
pub async fn preview_vault(path: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || inspect(&path, &get_app_data_dir(), None))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}
#[tauri::command]
pub async fn restore_vault(
    db: State<'_, Db>,
    tracker: State<'_, Arc<Mutex<PlayTimeTracker>>>,
    path: String,
    token: String,
    from: String,
    to: String,
) -> Result<Value, String> {
    let db = db.inner().clone();
    let tracker = tracker.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        inspect(
            &path,
            &get_app_data_dir(),
            Some((
                &db,
                &tracker,
                &token,
                (!from.is_empty()).then_some((from.as_str(), to.as_str())),
            )),
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_restore_with_rollback_and_saves() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let _temp = Stage(dir.clone(), false);
        let shots = dir.join("shots");
        fs::create_dir(&shots).unwrap();
        fs::write(shots.join("a.png"), b"photo").unwrap();
        let save = dir.join("progress.dat");
        fs::write(&save, b"progress").unwrap();
        let mut game = crate::models::Game::new("Test".into());
        game.save_paths.push(save.display().to_string());
        let db = Arc::new(Mutex::new(Database::new(Path::new(":memory:")).unwrap()));
        let tracker = Arc::new(Mutex::new(PlayTimeTracker::new()));
        {
            let db = lock_or_recover(&db);
            db.set_setting("screenshot_dir", shots.to_str().unwrap())
                .unwrap();
            db.upsert_game(&game).unwrap();
        }
        let package = dir.join("archive.gamevault");
        export(&db, &package, "full", true).unwrap();
        let path = package.to_str().unwrap();
        let preview = inspect(path, &dir, None).unwrap();
        assert_eq!(preview["photos"], 1);
        lock_or_recover(&db).delete_game(&game.id).unwrap();
        assert!(inspect(path, &dir, Some((&db, &tracker, "bad token", None))).is_err());
        let result = inspect(
            path,
            &dir,
            Some((&db, &tracker, preview["token"].as_str().unwrap(), None)),
        )
        .unwrap();
        let old = rusqlite::Connection::open(result["rollback"].as_str().unwrap()).unwrap();
        assert_eq!(
            old.query_row("SELECT count(*) FROM games", [], |r| r.get::<_, u32>(0))
                .unwrap(),
            0
        );
        assert!(Path::new(result["savePath"].as_str().unwrap()).exists());
        let db = lock_or_recover(&db);
        assert_eq!(db.get_game_count().unwrap(), 1);
        let new_root = root(&db).unwrap();
        assert_ne!(new_root, shots);
        assert_eq!(fs::read(new_root.join("a.png")).unwrap(), b"photo");
    }
    #[test]
    fn portable_round_trip() {
        let db = Arc::new(Mutex::new(Database::new(Path::new(":memory:")).unwrap()));
        let t = Temp(std::env::temp_dir().join(format!("{}.gamevault", Uuid::new_v4())));
        let mut game = crate::models::Game::new("跨平台迁移".into());
        game.exe_path = Some(r"D:\Steam\Example\a.exe".into());
        {
            let db = lock_or_recover(&db);
            db.upsert_game(&game).unwrap();
            db.add_play_session(&game.id, "2024-09-08T12:01:02Z", 3600)
                .unwrap();
            db.set_setting("llm_api_key", "KEEP-PRIVATE").unwrap();
        }
        export(&db, &t.0, "light", false).unwrap();
        let info = inspect(t.0.to_str().unwrap(), &std::env::temp_dir(), None).unwrap();
        assert_eq!(info["sessions"], 1);
        let mut zip = ZipArchive::new(File::open(&t.0).unwrap()).unwrap();
        let mut raw = String::new();
        zip.by_name("library.json")
            .unwrap()
            .read_to_string(&mut raw)
            .unwrap();
        assert!(!raw.contains("KEEP-PRIVATE"));
        let db = lock_or_recover(&db);
        db.delete_game(&game.id).unwrap();
        apply(
            &db,
            &serde_json::from_str(&raw).unwrap(),
            Path::new("covers"),
            None,
            Some((r"D:\Steam", r"E:\Games")),
        )
        .unwrap();
        assert_eq!(
            db.get_setting("llm_api_key").unwrap().unwrap(),
            "KEEP-PRIVATE"
        );
        assert_eq!(
            db.get_game_by_id(&game.id)
                .unwrap()
                .unwrap()
                .exe_path
                .unwrap(),
            r"E:\Games\Example\a.exe"
        );
        assert_eq!(db.get_total_play_time().unwrap(), 3600);
    }
}
