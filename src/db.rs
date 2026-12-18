use crate::{
    error::{Error, Result},
    files::{Files, public_index},
    model::{Draft, Site},
};
use chrono::{FixedOffset, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Params, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub fn now() -> String {
    Utc::now()
        .with_timezone(&FixedOffset::east_opt(8 * 3600).unwrap())
        .to_rfc3339_opts(SecondsFormat::Millis, false)
}
pub fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(8))?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    Ok(db)
}
pub fn init(path: &Path) -> anyhow::Result<()> {
    let files = Files::for_db(path);
    let _guard = files.lock(true)?;
    crate::backup::finish_restore(path, &files)?;
    anyhow::ensure!(
        path.exists() || !files.root.exists(),
        "内容目录已存在但索引缺失，请恢复对应数据库"
    );
    let mut db = open(path)?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA secure_delete=ON;")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    anyhow::ensure!(version <= 5, "数据库版本过高");
    files.prepare()?;
    if version == 0 {
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.execute(
            "INSERT INTO site(id,data) VALUES(1,?)",
            [include_str!("../seed/site.json")],
        )?;
    }
    if version < 2 {
        tx.execute_batch(
            "CREATE TABLE home_clicks (
            note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
            visitor TEXT NOT NULL, at INTEGER NOT NULL
        );
        CREATE INDEX home_click_visitor ON home_clicks(note_id, visitor, at DESC);
        PRAGMA user_version=2;",
        )?;
    }
    let migrated = matches!(version, 1 | 2);
    if migrated {
        migrate_content(&tx, &files)?;
    }
    if version < 4 {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS comments (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            body TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS comment_note ON comments(note_id,id DESC);
        PRAGMA user_version=4;",
        )?;
    }
    if version < 5 {
        let mut data = site(&tx)?;
        data.ensure_project_slugs()?;
        save_site(&tx, &data)?;
        tx.pragma_update(None, "user_version", 5)?;
    }
    tx.commit()?;
    if migrated {
        db.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
    }
    files.sweep(&db)?;
    Ok(())
}

fn migrate_content(db: &Connection, files: &Files) -> anyhow::Result<()> {
    db.execute_batch(
        "ALTER TABLE notes RENAME COLUMN draft TO draft_file;
        ALTER TABLE notes RENAME COLUMN published TO published_file;
        ALTER TABLE notes ADD COLUMN public_index TEXT;
        CREATE TABLE new_media(name TEXT PRIMARY KEY, mime TEXT NOT NULL, file TEXT NOT NULL);",
    )?;
    let ids: Vec<String> = rows(db, "SELECT id FROM notes", [], |r| Ok(r.get(0)?))?;
    for id in ids {
        let (draft, published): (Draft, Option<Draft>) = db.query_row(
            "SELECT draft_file,published_file FROM notes WHERE id=?",
            [&id],
            |r| {
                Ok((
                    parse(r.get(0)?)?,
                    r.get::<_, Option<String>>(1)?.map(parse).transpose()?,
                ))
            },
        )?;
        let draft_key = files.save_article(&draft, false)?;
        let published_key = published
            .as_ref()
            .map(|n| files.save_article(n, true))
            .transpose()?;
        anyhow::ensure!(
            files.article(&draft_key)? == draft,
            "草稿迁移校验失败：{id}"
        );
        if let (Some(key), Some(note)) = (&published_key, &published) {
            anyhow::ensure!(files.article(key)? == *note, "发布版迁移校验失败：{id}");
        }
        db.execute(
            "UPDATE notes SET draft_file=?,published_file=?,public_index=? WHERE id=?",
            params![
                draft_key,
                published_key,
                published.as_ref().map(public_index),
                id
            ],
        )?;
    }
    let mut stmt = db.prepare("SELECT name,mime,data FROM media")?;
    let mut images = stmt.query([])?;
    while let Some(row) = images.next()? {
        let name: String = row.get(0)?;
        let mime: String = row.get(1)?;
        let bytes: Vec<u8> = row.get(2)?;
        let key = files.save_image(&name, &bytes)?;
        anyhow::ensure!(files.bytes(&key)? == bytes, "图片迁移校验失败：{name}");
        db.execute(
            "INSERT INTO new_media VALUES(?,?,?)",
            params![name, mime, key],
        )?;
    }
    drop(images);
    drop(stmt);
    db.execute_batch("DROP TABLE media; ALTER TABLE new_media RENAME TO media;")?;
    Ok(())
}

pub async fn with_files<T: Send + 'static>(
    path: PathBuf,
    write: bool,
    op: impl FnOnce(&Connection, &Files) -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let files = Files::for_db(&path);
        let _guard = files.lock(write)?;
        let mut db = open(&path)?;
        let result = transaction(&mut db, write, |tx| op(tx, &files));
        if write {
            // 文件先落盘，索引随后提交。事务回滚或进程退出遗留的文件也能在这里或下次启动时回收。
            if let Err(e) = files.sweep(&db) {
                eprintln!("内容文件清理失败：{e}");
            }
        }
        result
    })
    .await
    .map_err(Error::internal)?
}
pub async fn run<T: Send + 'static>(
    path: PathBuf,
    write: bool,
    op: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let mut db = open(&path)?;
        transaction(&mut db, write, op)
    })
    .await
    .map_err(Error::internal)?
}
fn transaction<T>(
    db: &mut Connection,
    write: bool,
    op: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let mode = if write {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    };
    let tx = db.transaction_with_behavior(mode)?;
    let result = op(&tx)?;
    tx.commit()?;
    Ok(result)
}
pub fn parse<T: DeserializeOwned>(s: String) -> rusqlite::Result<T> {
    serde_json::from_str(&s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}
pub fn rows<T>(
    db: &Connection,
    sql: &str,
    args: impl Params,
    mut map: impl FnMut(&rusqlite::Row<'_>) -> Result<T>,
) -> Result<Vec<T>> {
    let mut statement = db.prepare(sql)?;
    let mut rows = statement.query(args)?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        result.push(map(row)?);
    }
    Ok(result)
}
pub fn site(db: &Connection) -> Result<Site> {
    Ok(db.query_row("SELECT data FROM site WHERE id=1", [], |r| parse(r.get(0)?))?)
}
pub fn save_site(db: &Connection, s: &Site) -> Result<()> {
    db.execute(
        "UPDATE site SET data=? WHERE id=1",
        [serde_json::to_string(s)?],
    )?;
    Ok(())
}
pub fn log(db: &Connection, action: &str) -> Result<()> {
    db.execute(
        "INSERT INTO log(time,action) VALUES(?,?)",
        params![now(), action],
    )?;
    Ok(())
}
pub fn workspace(db: &Connection, files: &Files, media_base: &str) -> Result<Value> {
    let s = site(db)?;
    let entries = rows(
        db,
        "SELECT id,draft_file,published_file,status,updated,previous FROM notes ORDER BY updated DESC,rowid DESC",
        [],
        |r| {
            let mut e = json!({"id":r.get::<_,String>(0)?,"draft":files.article(&r.get::<_,String>(1)?)?,"status":r.get::<_,String>(3)?,"updated":r.get::<_,String>(4)?});
            if let Some(p) = r.get::<_, Option<String>>(2)? {
                e["published"] = serde_json::to_value(files.article(&p)?)?;
            }
            if let Some(p) = r.get::<_, Option<String>>(5)? {
                e["previous"] = Value::String(p);
            }
            Ok(e)
        },
    )?;
    let media = rows(db, "SELECT name FROM media ORDER BY name", [], |r| {
        Ok(crate::media::item(media_base, r.get(0)?))
    })?;
    let log = rows(
        db,
        "SELECT time,action FROM log ORDER BY id DESC LIMIT 200",
        [],
        |r| Ok(json!({"time":r.get::<_,String>(0)?,"action":r.get::<_,String>(1)?})),
    )?;
    Ok(
        json!({"entries":entries,"media":media,"log":log,"projects":s.projects,"profile":s.profile,
        "timeline":s.timeline,"stackGroups":s.stack_groups}),
    )
}
pub fn public_id(db: &Connection, path: &str) -> Result<String> {
    let slug = path.strip_prefix("/notebook/?note=").unwrap_or("");
    db.query_row(
        "SELECT id FROM notes WHERE status='published' AND (path=?1 OR slug=?2)",
        params![path, slug],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(Error::missing)
}
