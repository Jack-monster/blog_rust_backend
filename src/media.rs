use crate::{
    App, admin, db,
    error::{Error, Result},
    security,
};
use axum::{
    Json,
    extract::{Multipart, Path, Query, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Parser, Tag};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::Cursor};

const MAX_FILE: usize = 1024 * 1024;
pub fn item(base: &str, name: String) -> Value {
    let escaped = percent_encoding::utf8_percent_encode(&name, percent_encoding::NON_ALPHANUMERIC);
    json!({"name":name,"url":format!("{base}/{escaped}")})
}
fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.trim() == name
        && name.len() <= 255
        && !name.starts_with('.')
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '?' | '#'))
}
/// 只有由本站提供的媒体地址才能为库内同名图片授予公开读取权限。
pub fn managed_path<'a>(src: &'a str, base: &str) -> Option<&'a str> {
    if let Some(name) = src.strip_prefix("/api/v1/media/") {
        return Some(name);
    }
    if base.is_empty() {
        return None;
    }
    src.strip_prefix(base)?.strip_prefix('/')
}

fn site_uses(db: &Connection, name: &str, base: &str) -> Result<bool> {
    let site = db::site(db)?;
    Ok(std::iter::once(site.profile.avatar.as_str())
        .chain(site.projects.iter().filter_map(|p| p.cover_url.as_deref()))
        .filter_map(|url| managed_path(url, base))
        .any(|raw| percent_decode_str(raw).decode_utf8().as_deref() == Ok(name)))
}

pub fn require_managed(db: &Connection, url: &str, base: &str) -> Result<()> {
    if let Some(raw) = managed_path(url, base) {
        let name = percent_decode_str(raw)
            .decode_utf8()
            .map_err(|_| Error::invalid("图片地址编码无效。"))?;
        require_all(db, &[name.into_owned()].into_iter().collect())?;
    }
    Ok(())
}
// 前端 Markdown 渲染器按解码后的文件名解析相对路径。
pub fn references(
    body: &str,
    strict: bool,
    media_base: &str,
    static_root: Option<&std::path::Path>,
) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for event in Parser::new_ext(
        body,
        pulldown_cmark::Options::ENABLE_TABLES.union(pulldown_cmark::Options::ENABLE_STRIKETHROUGH),
    ) {
        let Event::Start(Tag::Image { dest_url, .. }) = event else {
            continue;
        };
        let src = dest_url.as_ref();
        let raw = if let Some(name) = managed_path(src, media_base) {
            Some(name)
        } else if src.starts_with('/') && admin::safe_link(src) {
            if strict && let Some(root) = static_root {
                let path = src
                    .split(['?', '#'])
                    .next()
                    .unwrap_or(src)
                    .trim_start_matches('/');
                let decoded = percent_decode_str(path)
                    .decode_utf8()
                    .map_err(|_| Error::invalid("站内图片地址编码无效。"))?;
                let found = root
                    .join(decoded.as_ref())
                    .canonicalize()
                    .ok()
                    .is_some_and(|file| file.starts_with(root) && file.is_file());
                if !found {
                    return Err(Error::invalid(format!("站内图片不存在：{src}")));
                }
            }
            continue;
        } else if !src.starts_with('/') && admin::safe_link(src) {
            continue;
        } else if src.starts_with('/') || src.contains(':') {
            None
        } else {
            src.rsplit('/').next()
        };
        let name = raw
            .and_then(|s| percent_decode_str(s).decode_utf8().ok())
            .filter(|s| valid_name(s));
        if let Some(name) = name {
            names.insert(name.into_owned());
        } else if strict {
            return Err(Error::invalid(format!(
                "图片地址无法解析，请选择已上传图片或 HTTP(S) 图片：{src}"
            )));
        }
    }
    Ok(names)
}
pub fn require_all(db: &Connection, refs: &BTreeSet<String>) -> Result<()> {
    for name in refs {
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM media WHERE name=?)",
            [name],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::invalid(format!("缺少图片：{name}")));
        }
    }
    Ok(())
}
pub fn set_refs(db: &Connection, id: &str, version: &str, refs: &BTreeSet<String>) -> Result<()> {
    db.execute(
        "DELETE FROM image_refs WHERE note_id=? AND version=?",
        params![id, version],
    )?;
    let mut insert = db.prepare_cached("INSERT INTO image_refs VALUES(?,?,?)")?;
    for name in refs {
        insert.execute(params![id, version, name])?;
    }
    Ok(())
}
pub fn validate(name: &str, data: &[u8]) -> Result<&'static str> {
    if data.len() > MAX_FILE {
        return Err(Error::large());
    }
    if !valid_name(name) {
        return Err(Error::invalid("文件名无效。"));
    }
    let invalid = || Error::invalid("图片格式、扩展名或文件内容无效。");
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if ext == "avif" {
        let avif = avif_parse::AvifData::from_reader(&mut &data[..]).map_err(|_| invalid())?;
        avif.primary_item_metadata().map_err(|_| invalid())?;
        avif.alpha_item_metadata().map_err(|_| invalid())?;
        return Ok("image/avif");
    }
    let format = image::guess_format(data).map_err(|_| invalid())?;
    use image::ImageFormat::*;
    let mime = match (format, ext.as_str()) {
        (Png, "png") => "image/png",
        (Jpeg, "jpg" | "jpeg") => "image/jpeg",
        (WebP, "webp") => "image/webp",
        (Gif, "gif") => "image/gif",
        _ => return Err(invalid()),
    };
    let mut reader = image::ImageReader::with_format(Cursor::new(data), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    reader.limits(limits);
    reader.decode().map_err(|_| invalid())?;
    Ok(mime)
}
fn multipart_err(e: axum::extract::multipart::MultipartError) -> Error {
    if e.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
        Error::large()
    } else {
        Error::bad("文件表单无效。")
    }
}
pub async fn upload(State(app): State<App>, mut form: Multipart) -> Result<Json<Value>> {
    let field = form
        .next_field()
        .await
        .map_err(multipart_err)?
        .ok_or_else(|| Error::bad("缺少 file 字段。"))?;
    if field.name() != Some("file") {
        return Err(Error::bad("文件字段名应为 file。"));
    }
    let name = field.file_name().unwrap_or("").to_owned();
    let declared = field.content_type().map(str::to_owned);
    let data = field.bytes().await.map_err(multipart_err)?;
    if form.next_field().await.map_err(multipart_err)?.is_some() {
        return Err(Error::bad("每次仅可上传一个文件。"));
    }
    // 解码发生在阻塞线程上，进入写事务前完成。
    let (name, mime, data) = tokio::task::spawn_blocking(move || {
        let mime = validate(&name, &data)?;
        if declared
            .as_deref()
            .is_some_and(|v| v != mime && v != "application/octet-stream")
        {
            return Err(Error::invalid("图片声明类型与内容不符。"));
        }
        Ok((name, mime, data))
    })
    .await
    .map_err(Error::internal)??;
    admin::mutate(app, move |db, files| {
        if db.execute(
            "INSERT INTO media(name,mime,file) VALUES(?,?,?) ON CONFLICT(name) DO NOTHING",
            params![name, mime, files.save_image(&name, &data)?],
        )? == 0
        {
            return Err(Error::conflict("图片名称已存在。"));
        }
        db::log(db, &format!("上传图片 {name}"))
    })
    .await
}
#[derive(Deserialize)]
pub struct Name {
    name: String,
}
pub async fn remove(State(app): State<App>, Query(q): Query<Name>) -> Result<Json<Value>> {
    let base = app.media_base.clone();
    admin::mutate(app, move |db, _files| {
        let used: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM image_refs WHERE name=?)",
            [&q.name],
            |r| r.get(0),
        )?;
        if used || site_uses(db, &q.name, &base)? {
            return Err(Error::conflict("图片仍被笔记、项目封面或站点头像使用。"));
        }
        if db.execute("DELETE FROM media WHERE name=?", [&q.name])? == 0 {
            return Err(Error::missing());
        }
        db::log(db, &format!("移除图片 {}", q.name))
    })
    .await
}
pub async fn fetch(
    State(app): State<App>,
    Path(name): Path<String>,
    h: HeaderMap,
) -> Result<Response> {
    let key = security::session_hash(&h);
    let (mime, bytes) = db::with_files(app.path.clone(), false, move |db, files| {
        let authorized =
            security::expires(db, &key)?.is_some() || site_uses(db, &name, &app.media_base)?;
        let (mime, key) = db
            .query_row(
                "SELECT mime,file FROM media WHERE name=?1 AND (?2 OR EXISTS (
               SELECT 1 FROM image_refs i JOIN notes n ON i.note_id=n.id
               WHERE i.name=?1 AND i.version='published' AND n.status='published'))",
                params![name, authorized],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
            .ok_or_else(Error::missing)?;
        Ok((mime, files.bytes(&key)?))
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response())
}
