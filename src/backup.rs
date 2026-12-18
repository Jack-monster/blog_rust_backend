use crate::{
    App, admin,
    comments::StoredComment,
    db,
    error::{Error, Result},
    files::{Files, public_index},
    media,
    model::{Draft, Site},
};
use axum::{Json, extract::State};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs::File, io::BufReader, path::Path};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    version: u32,
    exported_at: String,
    #[serde(default)]
    media_base: String,
    site: Site,
    notes: Vec<Note>,
    media: Vec<FileData>,
    log: Vec<Log>,
    reads: Vec<Event>,
    likes: Vec<Event>,
    #[serde(default)]
    home_clicks: Vec<Event>,
    #[serde(default)]
    comments: Vec<StoredComment>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    id: String,
    draft: Draft,
    published: Option<Draft>,
    status: String,
    previous: Option<String>,
    path: Option<String>,
    first_public: Option<String>,
    public_updated: Option<String>,
    updated: String,
}
#[derive(Deserialize, Serialize)]
struct FileData {
    name: String,
    mime: String,
    data: String,
}
#[derive(Deserialize, Serialize)]
struct Log {
    time: String,
    action: String,
}
#[derive(Deserialize, Serialize)]
struct Event {
    note_id: String,
    visitor: String,
    at: i64,
}
fn events(db: &Connection, sql: &str) -> Result<Vec<Event>> {
    db::rows(db, sql, [], |r| {
        Ok(Event {
            note_id: r.get(0)?,
            visitor: r.get(1)?,
            at: r.get(2)?,
        })
    })
}
pub async fn export(State(app): State<App>) -> Result<Json<Backup>> {
    db::with_files(app.path.clone(), false, move |db, files| {
        snapshot(db, files, &app.media_base)
    })
    .await
    .map(Json)
}

fn snapshot(db: &Connection, files: &Files, media_base: &str) -> Result<Backup> {
    let notes = db::rows(
        db,
        "SELECT id,draft_file,published_file,status,previous,path,first_public,public_updated,updated
         FROM notes ORDER BY rowid",
        [],
        |row| {
            Ok(Note {
                id: row.get(0)?,
                draft: files.article(&row.get::<_,String>(1)?)?,
                published: row
                    .get::<_, Option<String>>(2)?
                    .map(|key|files.article(&key))
                    .transpose()?,
                status: row.get(3)?,
                previous: row.get(4)?,
                path: row.get(5)?,
                first_public: row.get(6)?,
                public_updated: row.get(7)?,
                updated: row.get(8)?,
            })
        },
    )?;
    let media = db::rows(
        db,
        "SELECT name,mime,file FROM media ORDER BY name",
        [],
        |row| {
            Ok(FileData {
                name: row.get(0)?,
                mime: row.get(1)?,
                data: STANDARD.encode(files.bytes(&row.get::<_, String>(2)?)?),
            })
        },
    )?;
    let log = db::rows(db, "SELECT time,action FROM log ORDER BY id", [], |row| {
        Ok(Log {
            time: row.get(0)?,
            action: row.get(1)?,
        })
    })?;
    Ok(Backup {
        version: 1,
        exported_at: db::now(),
        site: db::site(db)?,
        media_base: media_base.to_string(),
        notes,
        media,
        log,
        reads: events(db, "SELECT note_id,visitor,at FROM reads ORDER BY rowid")?,
        likes: events(db, "SELECT note_id,visitor,at FROM likes ORDER BY rowid")?,
        comments: db::rows(
            db,
            "SELECT id,name,body,created_at,note_id FROM comments ORDER BY id",
            [],
            StoredComment::read,
        )?,
        home_clicks: events(
            db,
            "SELECT note_id,visitor,at FROM home_clicks ORDER BY rowid",
        )?,
    })
}

// 恢复写入同目录临时库，完整提交后才使目标文件可见。
pub fn restore(input: &Path, target: &Path) -> anyhow::Result<()> {
    let mut archive: Backup = serde_json::from_reader(BufReader::new(File::open(input)?))?;
    anyhow::ensure!(archive.version == 1, "不支持的备份版本 {}", archive.version);
    archive.site.ensure_project_slugs()?;
    anyhow::ensure!(!target.exists(), "目标数据库已存在，请指定新路径");
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let dest_files = Files::for_db(target);
    let _guard = dest_files.lock(true)?;
    anyhow::ensure!(
        !target.exists() && !dest_files.root.exists(),
        "恢复目标或内容目录已存在，请指定新路径"
    );
    let stage = tempfile::TempDir::new_in(parent)?;
    let temp = stage.path().join("index.sqlite3");
    db::init(&temp)?;
    let files = Files::for_db(&temp);
    {
        let mut db = db::open(&temp)?;
        let tx = db.transaction()?;
        db::save_site(&tx, &archive.site)?;
        for f in archive.media {
            let bytes = STANDARD.decode(f.data)?;
            anyhow::ensure!(
                media::validate(&f.name, &bytes)? == f.mime,
                "图片类型不一致"
            );
            tx.execute(
                "INSERT INTO media VALUES(?,?,?)",
                params![f.name, f.mime, files.save_image(&f.name, &bytes)?],
            )?;
        }
        for project in &archive.site.projects {
            if let Some(url) = &project.cover_url {
                media::require_managed(&tx, url, &archive.media_base)?;
            }
        }
        let mut aliases = HashSet::new();
        for n in archive.notes {
            let slug = &n.draft.slug;
            uuid::Uuid::parse_str(&n.id)?;
            anyhow::ensure!(
                admin::slug_ok(slug) && aliases.insert(slug.to_owned()),
                "无效或重复的笔记地址"
            );
            if let Some(p) = &n.published {
                let first = n.first_public.as_deref().and_then(|s| s.get(..10));
                anyhow::ensure!(
                    p.slug == *slug
                        && first == Some(&p.date)
                        && admin::date_ok(&p.date)
                        && n.public_updated.is_some(),
                    "无效的发布记录"
                );
                let path = n.path.as_deref().unwrap_or_default();
                if path != format!("/notebook/?note={slug}") {
                    let tail = path
                        .strip_prefix("/blog/")
                        .or_else(|| path.strip_prefix("/SpringAI/"))
                        .and_then(|s| s.strip_suffix('/'))
                        .filter(|s| admin::slug_ok(s))
                        .ok_or_else(|| Error::invalid("历史地址格式无效。"))?;
                    anyhow::ensure!(
                        tail == slug || aliases.insert(tail.to_string()),
                        "历史地址重复"
                    );
                }
            }
            tx.execute("INSERT INTO notes(id,slug,path,status,previous,draft_file,published_file,public_index,first_public,public_updated,updated) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                params![n.id,slug,n.path,n.status,n.previous,files.save_article(&n.draft,false)?,n.published.as_ref().map(|note|files.save_article(note,true)).transpose()?,n.published.as_ref().map(public_index),n.first_public,n.public_updated,n.updated])?;
            media::set_refs(
                &tx,
                &n.id,
                "draft",
                &media::references(&n.draft.body, false, &archive.media_base, None)?,
            )?;
            if let Some(p) = n.published {
                let refs = media::references(&p.body, true, &archive.media_base, None)?;
                media::require_all(&tx, &refs)?;
                media::set_refs(&tx, &n.id, "published", &refs)?;
            }
        }
        for l in archive.log {
            tx.execute(
                "INSERT INTO log(time,action) VALUES(?,?)",
                params![l.time, l.action],
            )?;
        }
        for (sql, events) in [
            ("INSERT INTO reads VALUES(?,?,?)", archive.reads),
            ("INSERT INTO likes VALUES(?,?,?)", archive.likes),
            ("INSERT INTO home_clicks VALUES(?,?,?)", archive.home_clicks),
        ] {
            let mut insert = tx.prepare(sql)?;
            for e in events {
                insert.execute(params![e.note_id, e.visitor, e.at])?;
            }
        }
        for comment in archive.comments {
            comment.restore(&tx)?;
        }
        tx.commit()?;
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
    }
    // 将已验证的所有文件与待安装索引一同原子移入最终目录。
    // 若进程在发布数据库路径前退出，服务启动时可从这个索引完成安装。
    std::fs::rename(&temp, files.root.join(".restore-index"))?;
    File::open(&files.root)?.sync_all()?;
    std::fs::rename(&files.root, &dest_files.root)?;
    File::open(parent)?.sync_all()?;
    finish_restore(target, &dest_files)?;
    Ok(())
}

/// 调用方持有目标内容目录的写锁。
pub fn finish_restore(target: &Path, files: &Files) -> anyhow::Result<()> {
    let pending = files.root.join(".restore-index");
    if !pending.try_exists()? {
        return Ok(());
    }
    if !target.try_exists()? {
        std::fs::hard_link(&pending, target)?;
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)?.sync_all()?;
    }
    std::fs::remove_file(pending)?;
    File::open(&files.root)?.sync_all()?;
    Ok(())
}
