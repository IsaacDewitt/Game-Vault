use super::{games::is_reparse_point, lock_or_recover};
use crate::{
    core::{database::SessionBuckets, Database},
    models::settings::Settings,
    utils::path::expand_env_vars,
};
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use rusqlite::params;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::{Manager, State};

type Db = Arc<Mutex<Database>>;
fn list(db: &Database, sql: &str) -> Result<Vec<Value>> {
    let mut stmt = db.conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.map(|v| Ok(serde_json::from_str(&v?)?)).collect()
}

fn history(db: &Database) -> Result<Value> {
    let sessions=list(db,"SELECT json_object('id',p.id,'game',p.game_id,'at',p.start_time,'end',p.end_time,'seconds',duration_seconds,'note',coalesce(n.note,''),'source',coalesce(n.source,'自动追踪')) FROM play_sessions p LEFT JOIN session_notes n ON n.id=p.id ORDER BY p.start_time DESC")?;
    let games=list(db,"SELECT json_object('id',id,'name',name,'genres',genres,'removed',0) FROM games UNION ALL SELECT json_object('id',id,'name',name,'removed',1) FROM game_tombstones WHERE id NOT IN (SELECT id FROM games)")?;
    let days=list(db,"SELECT json_object('day',day,'game',game_id,'seconds',total_seconds,'count',session_count,'longest',max_duration,'last',last_end) FROM play_stats_daily WHERE total_seconds>0 ORDER BY day")?;
    let events=list(db,"SELECT json_object('type','手账','at',coalesce(updated_at,added_at),'title',name,'detail',review,'rating',rating) FROM reviews
 UNION ALL SELECT json_object('type','成就','at',unlocked_at,'title',achievement_id,'game',game_id) FROM achievement_unlocks
 UNION ALL SELECT json_object('type','通关','at',at,'game',game_id,'title',title) FROM milestones
 UNION ALL SELECT json_object('type','入库','at',added_at,'game',id,'title',name) FROM games")?;
    Ok(json!({"sessions":sessions,"games":games,"days":days,"events":events}))
}
#[tauri::command(async)]
pub fn memories(db: State<'_, Db>) -> Result<Value, String> {
    history(&lock_or_recover(&db)).map_err(|e| e.to_string())
}

#[derive(serde::Deserialize)]
pub struct Edit {
    id: Option<i64>,
    game: String,
    original: Option<i64>,
    segments: Vec<Segment>,
}
#[derive(serde::Deserialize)]
struct Segment {
    start: String,
    end: String,
    note: String,
}

// 只扣除所选会话的贡献。不能从剩余明细重建整库，旧版本可能已清理过明细。
fn subtract(db: &Database, game: &str, start: &str, dur: i64, part: bool) -> Result<()> {
    let b = SessionBuckets::from_rfc3339(start).ok_or_else(|| anyhow::anyhow!("无效日期"))?;
    let c = &db.conn;
    let msg = "历史汇总与明细不匹配，已取消修改";
    ensure!(c.execute("UPDATE play_stats_hourly SET total_seconds=total_seconds-?4 WHERE game_id=?1 AND hour=?2 AND weekday=?3 AND total_seconds>=?4",params![game,b.hour,b.weekday,dur])?==1,msg);
    ensure!(c.execute("UPDATE play_stats_daily SET total_seconds=total_seconds-?3,session_count=session_count-?4,
 night_seconds=night_seconds-?5,dawn_seconds=dawn_seconds-?6,daytime_seconds=daytime_seconds-?7,dropped_seconds=max(0,dropped_seconds-?8)
 WHERE game_id=?1 AND day=?2 AND total_seconds>=?3 AND session_count>=?4 AND night_seconds>=?5 AND dawn_seconds>=?6 AND daytime_seconds>=?7",
 params![game,b.day,dur,(!part) as i64,b.is_night as i64*dur,b.is_dawn as i64*dur,b.is_daytime as i64*dur,part as i64*dur])?==1,msg);
    c.execute(
        "DELETE FROM play_stats_daily WHERE game_id=?1 AND day=?2 AND total_seconds=0",
        params![game, b.day],
    )?;
    c.execute(
        "DELETE FROM play_stats_hourly WHERE game_id=?1 AND total_seconds=0",
        [game],
    )?;
    c.execute("UPDATE play_stats_daily SET
 max_duration=coalesce((SELECT max(duration_seconds) FROM play_sessions WHERE game_id=?1 AND date(start_time,'localtime')=?2),0),
 first_start=(SELECT min(start_time) FROM play_sessions WHERE game_id=?1 AND date(start_time,'localtime')=?2),
 last_end=(SELECT max(end_time) FROM play_sessions WHERE game_id=?1 AND date(start_time,'localtime')=?2)
 WHERE game_id=?1 AND day=?2 AND session_count=(SELECT count(*) FROM play_sessions WHERE game_id=?1 AND date(start_time,'localtime')=?2)",params![game,b.day])?;
    Ok(())
}
fn edit(db: &Database, edit: Edit) -> Result<()> {
    ensure!(edit.id.is_some() || !edit.segments.is_empty(), "请选择记录");
    ensure!(edit.segments.len() <= 2, "最多拆成两条");
    db.with_transaction(|| edit_rows(db, edit))
}
fn edit_rows(db: &Database, edit: Edit) -> Result<()> {
    let c = &db.conn;
    let g = &edit.game;
    ensure!(c.query_row("SELECT EXISTS(SELECT 1 FROM games WHERE id=?1 UNION ALL SELECT 1 FROM game_tombstones WHERE id=?1 UNION ALL SELECT 1 FROM play_sessions WHERE game_id=?1)",[g],|r|r.get::<_,bool>(0))?,"游戏不存在");
    let mut delta = 0;
    let mut count = 0;
    if let Some(id) = edit.id {
        let (start, dur): (String, i64) = c.query_row(
            "SELECT start_time,duration_seconds FROM play_sessions WHERE id=?1 AND game_id=?2",
            params![id, g],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(Some(dur) == edit.original, "记录已变化，请刷新");
        // 修改备注时保持原始间隔、自动合并分段与时长，避免将停玩间隙算成游戏时间。
        if let [seg] = edit.segments.as_slice() {
            let old_end: Option<String> = c.query_row(
                "SELECT end_time FROM play_sessions WHERE id=?1",
                [id],
                |r| r.get(0),
            )?;
            let millis = |s: &str| DateTime::parse_from_rfc3339(s).map(|v| v.timestamp_millis());
            if millis(&start)? == millis(&seg.start)?
                && old_end.as_deref().map(millis).transpose()? == Some(millis(&seg.end)?)
            {
                c.execute("INSERT INTO session_notes VALUES(?1,?2,'自动追踪') ON CONFLICT(id) DO UPDATE SET note=excluded.note",params![id,seg.note])?;
                return Ok(());
            }
        }
        let mut q = c.prepare("SELECT start,seconds FROM session_parts WHERE id=?1")?;
        let parts = q
            .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        c.execute("DELETE FROM play_sessions WHERE id=?1", [id])?;
        c.execute("DELETE FROM session_notes WHERE id=?1", [id])?;
        c.execute("DELETE FROM session_parts WHERE id=?1", [id])?;
        let base = parts.iter().try_fold(dur, |sum, p| {
            ensure!(p.1 >= 0 && p.1 <= sum, "合并记录时长异常");
            Ok::<_, anyhow::Error>(sum - p.1)
        })?;
        ensure!(base >= 0, "记录时长异常");
        subtract(db, g, &start, base, false)?;
        for (at, n) in parts {
            subtract(db, g, &at, n, true)?;
        }
        delta -= dur;
        count -= 1;
    }
    let mut prev = None;
    for seg in edit.segments {
        let start = DateTime::parse_from_rfc3339(&seg.start)?.with_timezone(&Utc);
        let end = DateTime::parse_from_rfc3339(&seg.end)?.with_timezone(&Utc);
        let dur = (end - start).num_seconds();
        ensure!(
            dur > 0
                && end <= Utc::now() + chrono::Duration::seconds(2)
                && prev.is_none_or(|p| start >= p),
            "请检查起止时间，记录不能重叠或在未来"
        );
        ensure!(!c.query_row("SELECT EXISTS(SELECT 1 FROM play_sessions WHERE game_id=?1 AND julianday(start_time)<julianday(?3) AND julianday(end_time)>julianday(?2))",params![g,start.to_rfc3339(),end.to_rfc3339()],|r|r.get::<_,bool>(0))?,"该游戏已有重叠记录");
        prev = Some(end);
        let (a, z) = (start.to_rfc3339(), end.to_rfc3339());
        let b = SessionBuckets::from_rfc3339(&a).ok_or_else(|| anyhow::anyhow!("日期超出范围"))?;
        c.execute("INSERT INTO play_sessions(game_id,start_time,end_time,duration_seconds) VALUES(?1,?2,?3,?4)",params![g,a,z,dur])?;
        c.execute(
            "INSERT INTO session_notes VALUES(?1,?2,?3)",
            params![
                c.last_insert_rowid(),
                seg.note,
                if edit.id.is_some() {
                    "手动修正"
                } else {
                    "手动补录"
                }
            ],
        )?;
        Database::apply_to_daily(c, &b, &b.day, g, dur as u64, 0, 1, dur as u64, &a, &z)?;
        Database::apply_to_hourly(c, g, b.hour, b.weekday, dur as u64)?;
        delta += dur;
        count += 1;
    }
    c.execute("UPDATE games SET play_time_seconds=max(0,play_time_seconds+?2),play_count=max(0,play_count+?3),last_played=(SELECT max(last_end) FROM play_history WHERE game_id=?1) WHERE id=?1",params![g,delta,count])?;
    Ok(())
}
#[tauri::command(async)]
pub fn edit_session(db: State<'_, Db>, change: Edit) -> Result<(), String> {
    edit(&lock_or_recover(&db), change).map_err(|e| e.to_string())
}

pub(super) fn root(db: &Database) -> Result<PathBuf> {
    let p = PathBuf::from(expand_env_vars(&Settings::load_from_db(db)?.screenshot_dir));
    ensure!(
        p.is_absolute() && p.parent().is_some(),
        "请配置有效截图目录"
    );
    Ok(p)
}
pub(super) fn image(p: &Path) -> bool {
    p.extension().and_then(|v| v.to_str()).is_some_and(|x| {
        matches!(
            x.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif"
        )
    })
}
pub(super) fn photos(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = vec![];
    if !root.exists() {
        return Ok(paths);
    }
    for e in std::fs::read_dir(root)? {
        let dir = e?.path();
        if is_reparse_point(&dir) {
            continue;
        }
        if dir.is_dir() {
            for f in std::fs::read_dir(dir)? {
                let p = f?.path();
                if image(&p) && p.is_file() && !is_reparse_point(&p) {
                    paths.push(p)
                }
            }
        } else if image(&dir) {
            paths.push(dir)
        }
    }
    Ok(paths)
}
fn scan(app: &tauri::AppHandle, db: &Db) -> Result<Vec<Value>> {
    let (base, notes) = {
        let db = lock_or_recover(db);
        let mut stmt = db
            .conn
            .prepare("SELECT path,note,favorite FROM shot_notes")?;
        let notes = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (r.get::<_, String>(1)?, r.get::<_, bool>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<std::collections::HashMap<_, _>>>()?;
        (root(&db)?, notes)
    };
    let mut items = vec![];
    for p in photos(&base)? {
        let rel = p.strip_prefix(&base)?;
        let key = rel.to_string_lossy().replace('\\', "/");
        let folder = rel.parent().unwrap_or(Path::new("")).display().to_string();
        let stem = p.file_stem().unwrap_or_default().to_string_lossy();
        let at = stem
            .char_indices()
            .filter_map(|(i, _)| stem.get(i..i + 19))
            .find_map(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d_%H-%M-%S").ok())
            .and_then(|v| v.and_local_timezone(chrono::Local).earliest())
            .map(|v| v.with_timezone(&Utc))
            .or_else(|| {
                p.metadata()
                    .ok()?
                    .modified()
                    .ok()
                    .map(DateTime::<Utc>::from)
            });
        let Some(at) = at else { continue };
        app.asset_protocol_scope().allow_file(&p)?;
        let (note, favorite) = notes.get(&key).cloned().unwrap_or_default();
        items.push(json!({"key":key,"folder":folder,"path":p,"at":at.to_rfc3339(),"note":note,"favorite":favorite}));
    }
    Ok(items)
}
#[tauri::command]
pub async fn gallery(app: tauri::AppHandle, db: State<'_, Db>) -> Result<Vec<Value>, String> {
    let db = db.inner().clone();
    tauri::async_runtime::spawn_blocking(move || scan(&app, &db))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}
#[tauri::command(async)]
pub fn annotate(
    db: State<'_, Db>,
    key: String,
    note: String,
    favorite: bool,
) -> Result<(), String> {
    lock_or_recover(&db)
        .conn
        .execute(
            "INSERT OR REPLACE INTO shot_notes VALUES(?1,?2,?3)",
            params![key, note, favorite],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub fn save_report(path: String, png: Vec<u8>) -> Result<(), String> {
    let dest = Path::new(&path);
    if !dest
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("png"))
        || !png.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return Err("请选择 PNG 文件".into());
    }
    let temp = dest.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = std::fs::write(&temp, png).and_then(|_| std::fs::rename(&temp, dest));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Game;
    #[test]
    fn split_removes_idle_and_keeps_other_days() {
        let db = Database::new(Path::new(":memory:")).unwrap();
        let g = Game::new("A".into());
        db.upsert_game(&g).unwrap();
        db.add_play_session(&g.id, "2024-02-18T12:30:00Z", 3600)
            .unwrap();
        db.add_play_session(&g.id, "2024-02-19T12:30:00Z", 3600)
            .unwrap();
        db.add_play_session(&g.id, "2024-02-19T13:31:00Z", 120)
            .unwrap();
        let first = history(&db).unwrap();
        let id = first["sessions"][0]["id"].as_i64();
        let seg = |a: &str, b: &str| Segment {
            start: format!("2024-02-19T{a}:00Z"),
            end: format!("2024-02-19T{b}:00Z"),
            note: "".into(),
        };
        edit(
            &db,
            Edit {
                id,
                game: g.id.clone(),
                original: Some(3720),
                segments: vec![seg("12:30", "12:45"), seg("13:15", "13:30")],
            },
        )
        .unwrap();
        assert_eq!(db.get_total_play_time().unwrap(), 5400);
        assert_eq!(
            db.conn
                .query_row(
                    "SELECT SUM(total_seconds) FROM play_stats_hourly",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            5400
        );
        let after = history(&db).unwrap();
        assert_eq!(after["sessions"].as_array().unwrap().len(), 3);
        assert_eq!(after["days"][1]["longest"], 900);
    }
    #[test]
    fn edit_preserves_imported_hours_and_rollback() {
        let db = Database::new(Path::new(":memory:")).unwrap();
        let mut g = Game::new("A".into());
        g.play_time_seconds = 36000;
        db.upsert_game(&g).unwrap();
        let s = || Segment {
            start: "2024-02-17T10:00:00Z".into(),
            end: "2024-02-17T11:00:00Z".into(),
            note: "test".into(),
        };
        edit(
            &db,
            Edit {
                id: None,
                game: g.id.clone(),
                original: None,
                segments: vec![s()],
            },
        )
        .unwrap();
        let first = history(&db).unwrap();
        let id = first["sessions"][0]["id"].as_i64();
        assert!(id.is_some());
        let change = |segments| Edit {
            id,
            game: g.id.clone(),
            original: Some(3600),
            segments,
        };
        assert!(edit(&db, change(vec![s(), s()])).is_err());
        assert_eq!(db.get_total_play_time().unwrap(), 39600);
        db.delete_game(&g.id).unwrap();
        assert_eq!(db.get_total_play_time().unwrap(), 39600);
        edit(&db, change(vec![])).unwrap();
        assert_eq!(db.get_total_play_time().unwrap(), 36000);
        assert_eq!(history(&db).unwrap()["days"], json!([]));
        g.play_time_seconds = 0;
        db.upsert_game(&g).unwrap();
        db.reclaim_game_totals(&g.id).unwrap();
        assert_eq!(
            db.get_game_by_id(&g.id).unwrap().unwrap().play_time_seconds,
            36000
        );
    }
}

#[tauri::command(async)]
pub fn shot_paths(
    app: tauri::AppHandle,
    db: State<'_, Db>,
    keys: Vec<String>,
    game: Option<String>,
) -> Result<Value, String> {
    let (base, keys) = {
        let db = lock_or_recover(&db);
        let refs = if let Some(g) = game {
            db.get_setting(&format!("backdrop:{g}"))
                .map_err(|e| e.to_string())?
                .into_iter()
                .collect()
        } else {
            keys
        };
        (root(&db).map_err(|e| e.to_string())?, refs)
    };
    let mut paths = json!({});
    for k in keys {
        if k.is_empty()
            || k.split('/').count() > 2
            || k.split('/')
                .any(|x| x.is_empty() || x.ends_with(['.', ' ']) || x.contains(['\\', ':', '\0']))
        {
            continue;
        }
        let p = base.join(&k);
        if !image(&p)
            || !p.is_file()
            || is_reparse_point(&p)
            || p.parent().is_some_and(is_reparse_point)
        {
            continue;
        }
        app.asset_protocol_scope()
            .allow_file(&p)
            .map_err(|e| e.to_string())?;
        paths[k] = json!(p);
    }
    Ok(paths)
}
#[tauri::command(async)]
pub fn set_backdrop(db: State<'_, Db>, game: String, key: String) -> Result<(), String> {
    lock_or_recover(&db)
        .set_setting(&format!("backdrop:{game}"), &key)
        .map_err(|e| e.to_string())
}
