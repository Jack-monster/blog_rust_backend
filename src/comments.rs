use crate::{
    App, db,
    error::{Error, Input, Result},
    security::{self, Limit},
};
use axum::{
    Json,
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    id: i64,
    name: String,
    body: String,
    created_at: String,
}

#[derive(Serialize, Deserialize)]
pub struct StoredComment {
    note_id: String,
    #[serde(flatten)]
    comment: Comment,
}

impl StoredComment {
    pub fn read(row: &Row<'_>) -> Result<Self> {
        Ok(Self {
            comment: Comment::read(row)?,
            note_id: row.get(4)?,
        })
    }

    pub fn restore(&self, db: &Connection) -> Result<()> {
        let c = &self.comment;
        db.execute(
            "INSERT INTO comments(id,note_id,name,body,created_at) VALUES(?,?,?,?,?)",
            params![c.id, self.note_id, c.name, c.body, c.created_at],
        )?;
        Ok(())
    }
}

impl Comment {
    fn read(row: &Row<'_>) -> Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            body: row.get(2)?,
            created_at: row.get(3)?,
        })
    }
}

#[derive(Serialize)]
pub struct AdminComment {
    #[serde(flatten)]
    comment: Comment,
    slug: String,
    title: String,
}

#[derive(Deserialize)]
pub struct Cursor {
    before: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    items: Vec<T>,
    next_cursor: Option<i64>,
}

fn page<T>(mut items: Vec<T>, id: impl Fn(&T) -> i64) -> Json<Page<T>> {
    let next_cursor = (items.len() > 20).then(|| id(&items[19]));
    items.truncate(20);
    Json(Page { items, next_cursor })
}

fn public_note(db: &Connection, slug: &str) -> Result<String> {
    db::public_id(db, &format!("/notebook/?note={slug}"))
}

pub async fn list(
    State(app): State<App>,
    Path(slug): Path<String>,
    Query(cursor): Query<Cursor>,
) -> Result<Json<Page<Comment>>> {
    db::run(app.path.clone(), false, move |db| {
        let note = public_note(db, &slug)?;
        let items = db::rows(
            db,
            "SELECT id,name,body,created_at FROM comments WHERE note_id=? AND id<?
             ORDER BY id DESC LIMIT 21",
            params![note, cursor.before.unwrap_or(i64::MAX)],
            Comment::read,
        )?;
        Ok(page(items, |c| c.id))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostComment {
    name: Option<String>,
    body: String,
}

pub async fn create(
    State(app): State<App>,
    Path(slug): Path<String>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Input(input): Input<PostComment>,
) -> Result<(StatusCode, Json<Comment>)> {
    app.limiter.check(
        security::client_ip(&app, peer.ip(), &headers),
        Limit::Comment,
    )?;
    let name = input.name.as_deref().unwrap_or("").trim();
    let body = input.body.trim();
    if name.chars().count() > 40 || name.chars().any(char::is_control) {
        return Err(Error::invalid("昵称最多 40 个字符，且必须为单行文本。"));
    }
    if body.is_empty()
        || body.chars().count() > 1000
        || body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(Error::invalid("请输入 1 至 1000 个字符的评论。"));
    }
    let name = if name.is_empty() {
        "匿名访客".to_owned()
    } else {
        name.to_owned()
    };
    let body = body.to_owned();
    db::run(app.path.clone(), true, move |db| {
        let note = public_note(db, &slug)?;
        let created_at = db::now();
        db.execute(
            "INSERT INTO comments(note_id,name,body,created_at) VALUES(?,?,?,?)",
            params![note, name, body, created_at],
        )?;
        Ok((
            StatusCode::CREATED,
            Json(Comment {
                id: db.last_insert_rowid(),
                name,
                body,
                created_at,
            }),
        ))
    })
    .await
}

pub async fn admin_list(
    State(app): State<App>,
    Query(cursor): Query<Cursor>,
) -> Result<Json<Page<AdminComment>>> {
    db::run(app.path.clone(),false,move|db| {
        let items = db::rows(db,
            "SELECT c.id,c.name,c.body,c.created_at,n.slug,coalesce(json_extract(n.public_index,'$.title'),n.slug)
             FROM comments c JOIN notes n ON n.id=c.note_id
             WHERE c.id<? ORDER BY c.id DESC LIMIT 21",
            [cursor.before.unwrap_or(i64::MAX)], |row| Ok(AdminComment {
                comment: Comment::read(row)?, slug:row.get(4)?, title:row.get(5)?,
            }))?;
        Ok(page(items,|entry|entry.comment.id))
    }).await
}

pub async fn remove(State(app): State<App>, Path(id): Path<i64>) -> Result<StatusCode> {
    db::run(app.path.clone(), true, move |db| {
        if db.execute("DELETE FROM comments WHERE id=?", [id])? == 0 {
            return Err(Error::missing());
        }
        db::log(db, &format!("删除评论 #{id}"))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}
