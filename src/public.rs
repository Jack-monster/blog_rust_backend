use crate::{
    App, db,
    error::{Error, Input, Result},
    media,
    security::{self, Limit},
};
use axum::{
    Json,
    extract::{ConnectInfo, OriginalUri, Path, Query, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Redirect, Response},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

pub async fn site(State(app): State<App>) -> Result<Json<Value>> {
    db::run(app.path.clone(), false, public_site)
        .await
        .map(Json)
}

fn public_site(db: &Connection) -> Result<Value> {
    let mut site = db::site(db)?;
    let notes = db::rows(db,
        "SELECT path, first_public, public_updated, json_extract(public_index,'$.title'),
                json_extract(public_index,'$.summary'), json_extract(public_index,'$.series'), json_extract(public_index,'$.tags'),
                (SELECT count(*) FROM reads WHERE note_id=n.id), (SELECT count(*) FROM likes WHERE note_id=n.id)
         FROM notes n WHERE status='published' ORDER BY first_public DESC, path",
        [], |row| {
            let raw_tags: String = row.get(6)?;
            let tags: Vec<_> = raw_tags.split([',','，']).map(str::trim).filter(|s|!s.is_empty()).collect();
            Ok(json!({
                "path": row.get::<_,String>(0)?, "time": row.get::<_,String>(1)?,
                "updated": row.get::<_,String>(2)?, "title": row.get::<_,String>(3)?,
                "summary": row.get::<_,String>(4)?, "series": row.get::<_,String>(5)?,
                "tags": tags, "reads": row.get::<_,u64>(7)?, "likes": row.get::<_,u64>(8)?
            }))
        }
    )?;
    let visible: HashSet<_> = notes
        .iter()
        .filter_map(|note| note["path"].as_str())
        .collect();
    site.featured.retain(|path| visible.contains(path.as_str()));
    for project in &mut site.projects {
        if let Some(paths) = &mut project.notes {
            paths.retain(|p| visible.contains(p.as_str()));
        }
    }
    let popular = db::rows(db,
        "WITH recent AS (
             SELECT path, first_public,
                (SELECT count(*) FROM reads WHERE note_id=n.id AND at>=unixepoch()-2592000) AS nr,
                (SELECT count(*) FROM likes WHERE note_id=n.id AND at>=unixepoch()-2592000) AS nl
             FROM notes n WHERE status='published'
         )
         SELECT path,nr,nl FROM recent WHERE nr+nl>0 ORDER BY nr DESC,nl DESC,first_public DESC,path",
        [], |row| Ok(json!({
            "link":row.get::<_,String>(0)?, "reads":row.get::<_,u64>(1)?, "likes":row.get::<_,u64>(2)?
        }))
    )?;
    let mut result = serde_json::to_value(site)?;
    result["notes"] = Value::Array(notes);
    result["popular"] = Value::Array(popular);
    Ok(result)
}

pub async fn detail(State(app): State<App>, Path(slug): Path<String>) -> Result<Json<Value>> {
    db::with_files(app.path.clone(), false, move |db, files| {
        let (id, key): (String, String) = db
            .query_row(
                "SELECT id,published_file FROM notes WHERE status='published' AND slug=?",
                [slug],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(Error::missing)?;
        let media = db::rows(
            db,
            "SELECT m.name FROM media m JOIN image_refs i USING(name)
             WHERE i.note_id=? AND i.version='published' ORDER BY m.name",
            [id],
            |row| Ok(media::item(&app.media_base, row.get(0)?)),
        )?;
        Ok(Json(json!({"note":files.article(&key)?, "media":media})))
    })
    .await
}
pub async fn legacy(State(app): State<App>, OriginalUri(uri): OriginalUri) -> Result<Redirect> {
    let path = uri
        .path()
        .strip_suffix("/index.html")
        .unwrap_or(uri.path())
        .trim_end_matches('/')
        .to_owned()
        + "/";
    let slug: String = db::run(app.path.clone(), false, move |db| {
        db.query_row(
            "SELECT slug FROM notes WHERE path=? AND status='published'",
            [path],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(Error::missing)
    })
    .await?;
    Ok(Redirect::temporary(&format!("/notebook/?note={slug}")))
}

#[derive(Deserialize)]
pub struct NotePath {
    path: String,
}
#[derive(Deserialize)]
pub struct Like {
    path: String,
    liked: bool,
}
pub async fn read(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    h: HeaderMap,
    Input(body): Input<NotePath>,
) -> Result<Response> {
    feedback(app, peer.ip(), h, body.path, Feedback::Read).await
}
pub async fn like(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    h: HeaderMap,
    Input(body): Input<Like>,
) -> Result<Response> {
    feedback(app, peer.ip(), h, body.path, Feedback::Like(body.liked)).await
}
enum Feedback {
    Read,
    Like(bool),
    HomeClick,
}

pub async fn home_click(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Input(body): Input<NotePath>,
) -> Result<Response> {
    feedback(app, peer.ip(), headers, body.path, Feedback::HomeClick).await
}

fn automated(h: &HeaderMap) -> bool {
    let agent = h
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    agent.is_empty()
        || [
            "bot",
            "spider",
            "crawler",
            "headlesschrome",
            "preview",
            "curl/",
            "wget/",
        ]
        .iter()
        .any(|s| agent.contains(s))
        || ["purpose", "sec-purpose"].iter().any(|k| {
            h.get(*k)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("prefetch") || v.contains("preview"))
        })
}
async fn feedback(
    app: App,
    ip: std::net::IpAddr,
    h: HeaderMap,
    path: String,
    action: Feedback,
) -> Result<Response> {
    app.limiter
        .check(security::client_ip(&app, ip, &h), Limit::Feedback)?;
    let machine = automated(&h);
    let admin_key = security::session_hash(&h);
    let (visitor, cookie) = security::visitor(&h, app.secure);
    let result = db::run(app.path.clone(), true, move |db| {
        let id = db::public_id(db, &path)?;
        let excluded = machine || security::expires(db, &admin_key)?.is_some();
        if excluded && matches!(action, Feedback::Like(_)) {
            return Err(Error::new(
                axum::http::StatusCode::FORBIDDEN,
                "FEEDBACK_EXCLUDED",
                "预览或自动访问无法点赞。",
            ));
        }
        if !excluded {
            match action {
                Feedback::Read => {
                    db.execute(
                        "INSERT INTO reads SELECT ?1,?2,unixepoch() WHERE NOT EXISTS (
                    SELECT 1 FROM reads WHERE note_id=?1 AND visitor=?2 AND at>unixepoch()-1800)",
                        params![id, visitor],
                    )?;
                }
                Feedback::HomeClick => {
                    db.execute(
                        "INSERT INTO home_clicks SELECT ?1,?2,unixepoch() WHERE NOT EXISTS (
                           SELECT 1 FROM home_clicks WHERE note_id=?1 AND visitor=?2 AND at>unixepoch()-1800)",
                        params![id,visitor],
                    )?;
                }
                Feedback::Like(true) => {
                    db.execute(
                        "INSERT INTO likes VALUES(?,?,unixepoch()) ON CONFLICT DO NOTHING",
                        params![id, visitor],
                    )?;
                }
                Feedback::Like(false) => {
                    db.execute(
                        "DELETE FROM likes WHERE note_id=? AND visitor=?",
                        params![id, visitor],
                    )?;
                }
            }
        }
        let (reads, likes) = counts(db, &id)?;
        let voted: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM likes WHERE note_id=? AND visitor=?)",
            params![id, visitor],
            |r| r.get(0),
        )?;
        Ok(json!({"reads":reads,"likes":likes,"liked":voted}))
    })
    .await?;
    let mut res = Json(result).into_response();
    if let Some(c) = cookie {
        res.headers_mut().insert(header::SET_COOKIE, c);
    }
    Ok(res)
}
fn counts(db: &Connection, id: &str) -> Result<(u64, u64)> {
    Ok(db.query_row("SELECT (SELECT count(*) FROM reads WHERE note_id=?1),(SELECT count(*) FROM likes WHERE note_id=?1)",[id],|r|Ok((r.get(0)?,r.get(1)?)))?)
}
pub async fn metrics(State(app): State<App>, Query(q): Query<NotePath>) -> Result<Json<Value>> {
    db::run(app.path.clone(), false, move |db| {
        let id = db::public_id(db, &q.path)?;
        let (reads, likes) = counts(db, &id)?;
        let home_clicks: u64 = db.query_row(
            "SELECT count(*) FROM home_clicks WHERE note_id=?",
            [&id],
            |row| row.get(0),
        )?;
        let daily: BTreeMap<String, u64> = db::rows(
            db,
            "SELECT date(at,'unixepoch','+8 hours'),count(*) FROM reads WHERE note_id=? GROUP BY 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .into_iter()
        .collect();
        Ok(Json(
            json!({"reads":reads,"likes":likes,"daily":daily,"homeClicks":home_clicks}),
        ))
    })
    .await
}
