use crate::{
    App, db,
    error::{Error, Input, Result},
    files::{Files, public_index},
    media,
    model::{Draft, Profile, Project, StackGroup, TimelineItem, new_project_slug},
};
use axum::{
    Json,
    extract::{Path, State},
};
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use url::Url;
use uuid::Uuid;

pub async fn workspace(State(app): State<App>) -> Result<Json<Value>> {
    let base = app.media_base.clone();
    db::with_files(app.path.clone(), false, move |db, files| {
        db::workspace(db, files, &base)
    })
    .await
    .map(Json)
}
pub async fn mutate(
    app: App,
    op: impl FnOnce(&Connection, &Files) -> Result<()> + Send + 'static,
) -> Result<Json<Value>> {
    let base = app.media_base.clone();
    db::with_files(app.path.clone(), true, move |db, files| {
        op(db, files)?;
        db::workspace(db, files, &base)
    })
    .await
    .map(Json)
}
pub fn slug_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}
pub fn date_ok(s: &str) -> bool {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .is_ok_and(|d| d.format("%Y-%m-%d").to_string() == s && s <= &db::now()[..10])
}
#[derive(Deserialize)]
pub struct Save {
    pub draft: Draft,
    publish: bool,
}
pub async fn save(
    State(app): State<App>,
    Path(id): Path<UuidParam>,
    Input(body): Input<Save>,
) -> Result<Json<Value>> {
    let media_base = app.media_base.clone();
    let static_root = app.static_root.clone();
    mutate(app, move |db, files| {
        save_note(db, files, &id.0, body, &media_base, static_root.as_deref())
    })
    .await
}
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct UuidParam(String);
impl TryFrom<String> for UuidParam {
    type Error = uuid::Error;
    fn try_from(s: String) -> std::result::Result<Self, Self::Error> {
        Ok(Self(Uuid::parse_str(&s)?.to_string()))
    }
}
fn save_note(
    db: &Connection,
    files: &Files,
    id: &str,
    Save { mut draft, publish }: Save,
    media_base: &str,
    static_root: Option<&std::path::Path>,
) -> Result<()> {
    draft.title = draft.title.trim().into();
    if draft.title.is_empty() || !slug_ok(&draft.slug) {
        return Err(Error::invalid(
            "请填写标题，并使用小写字母、数字和连字符组成地址。",
        ));
    }
    let existing = db
        .query_row(
            "SELECT status,CASE WHEN published_file IS NOT NULL THEN slug END,first_public,path FROM notes WHERE id=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?;
    let mut first = None;
    let mut path = None;
    if let Some((old, snapshot, first_date, old_path)) = existing {
        if old == "trash" {
            return Err(Error::conflict("请先从回收站恢复笔记。"));
        }
        if snapshot.is_some_and(|slug| slug != draft.slug) {
            return Err(Error::conflict("已发布笔记的地址固定。"));
        }
        first = first_date;
        path = old_path;
    }
    let occupied: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM notes WHERE id<>?1 AND
          (slug=?2 OR path='/blog/'||?2||'/' OR path='/SpringAI/'||?2||'/'))",
        params![id, draft.slug],
        |r| r.get(0),
    )?;
    if occupied {
        return Err(Error::conflict("笔记地址已被占用。"));
    }
    let stamp = db::now();
    let refs = media::references(&draft.body, publish, media_base, static_root)?;
    if publish {
        if draft.body.trim().is_empty() || !date_ok(&draft.date) {
            return Err(Error::invalid(
                "发布需要正文和有效的北京时间日期，日期不能晚于今天。",
            ));
        }
        media::require_all(db, &refs)?;
        if let Some(day) = &first {
            draft.date = day[..10].to_string();
        } else {
            first = Some(draft.date.clone());
        }
        path.get_or_insert_with(|| format!("/notebook/?note={}", draft.slug));
    }
    let draft_key = files.save_article(&draft, false)?;
    db.execute(
        "INSERT INTO notes(id,slug,status,draft_file,updated) VALUES(?,?,'draft',?,?)
         ON CONFLICT(id) DO UPDATE SET slug=excluded.slug, draft_file=excluded.draft_file, updated=excluded.updated",
        params![id,draft.slug,draft_key,stamp],
    )?;
    if publish {
        db.execute(
            "UPDATE notes SET status='published', path=?, published_file=?, public_index=?, first_public=?, public_updated=? WHERE id=?",
            params![path,files.save_article(&draft,true)?,public_index(&draft),first,stamp,id],
        )?;
    }
    media::set_refs(db, id, "draft", &refs)?;
    if publish {
        media::set_refs(db, id, "published", &refs)?;
    }
    db::log(
        db,
        &format!(
            "{}《{}》",
            if publish { "发布" } else { "保存草稿" },
            draft.title
        ),
    )
}
#[derive(Deserialize)]
pub struct Transition {
    from: String,
    status: String,
}
pub async fn transition(
    State(app): State<App>,
    Path(id): Path<UuidParam>,
    Input(change): Input<Transition>,
) -> Result<Json<Value>> {
    mutate(app, move |db, files| {
        let (old, previous, draft_key): (String, Option<String>, String) = db
            .query_row(
                "SELECT status,previous,draft_file FROM notes WHERE id=?",
                [&id.0],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(Error::missing)?;
        let title = files.article(&draft_key)?.title;
        if old != change.from {
            return Err(Error::conflict("笔记状态已变化，请刷新工作台。"));
        }
        let action = match (old.as_str(), change.status.as_str()) {
            ("published", "offline") => "下线",
            ("offline", "published") => "恢复公开",
            ("draft" | "published" | "offline", "trash") => "移入回收站",
            ("trash", next) if Some(next) == previous.as_deref() => "从回收站恢复",
            _ => return Err(Error::conflict("当前状态无法执行此操作。")),
        };
        db.execute(
            "UPDATE notes SET status=?,previous=?,updated=? WHERE id=?",
            params![
                change.status,
                (change.status == "trash").then_some(old),
                db::now(),
                id.0
            ],
        )?;
        db::log(db, &format!("{action}《{title}》"))
    })
    .await
}
pub fn safe_link(s: &str) -> bool {
    if s.is_empty() || s.contains('\\') || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if s.starts_with('/') {
        return !s.starts_with("//");
    }
    let lower = s.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    Url::parse(s).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
    })
}
#[derive(Deserialize)]
pub struct ProjectChange {
    project: Project,
    position: usize,
}
pub async fn create_project(
    State(app): State<App>,
    Input(change): Input<ProjectChange>,
) -> Result<Json<Value>> {
    save_project(app, None, change).await
}
pub async fn project(
    State(app): State<App>,
    Path(index): Path<String>,
    Input(change): Input<ProjectChange>,
) -> Result<Json<Value>> {
    let index = index.parse().map_err(|_| Error::bad("项目序号无效。"))?;
    save_project(app, Some(index), change).await
}
async fn save_project(
    app: App,
    index: Option<usize>,
    change: ProjectChange,
) -> Result<Json<Value>> {
    let base = app.media_base.clone();
    mutate(app, move |db, _files| {
        let mut s = db::site(db)?;
        let mut p = change.project;
        if let Some(index) = index {
            let old = s
                .projects
                .get(index)
                .ok_or_else(|| Error::bad("项目序号越界。"))?;
            if old.slug != p.slug {
                return Err(Error::conflict("项目顺序已改变，请刷新工作台后重试。"));
            }
            s.projects.remove(index);
        } else {
            if !p.slug.is_empty() {
                return Err(Error::bad("新增项目无需指定标识。"));
            }
            p.slug = new_project_slug(&s.projects.iter().map(|p| p.slug.clone()).collect());
        }
        if change.position > s.projects.len() {
            return Err(Error::bad("项目位置越界。"));
        }
        p.title = p.title.trim().to_owned();
        p.description = p.description.trim().to_owned();
        if p.title.is_empty() || p.description.is_empty() {
            return Err(Error::invalid("请填写项目名称和介绍。"));
        }
        if s.projects.iter().any(|other| other.title.trim() == p.title) {
            return Err(Error::conflict("项目名称已存在。"));
        }
        if p.docs_url.as_deref().is_some_and(|v| !safe_link(v))
            || p.source_url
                .as_deref()
                .is_some_and(|v| v.starts_with('/') || !safe_link(v))
            || p.cover_url.as_deref().is_some_and(|v| !safe_link(v))
        {
            return Err(Error::invalid("请核对项目文档、源码和封面链接。"));
        }
        if let Some(url) = &p.cover_url {
            media::require_managed(db, url, &base)?;
        }
        for path in p.notes.iter().flatten() {
            if !safe_link(path)
                || !path.starts_with('/')
                || !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM notes WHERE path=?)",
                    [path],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(Error::invalid("项目关联笔记需要使用已有笔记的永久路由。"));
            }
        }
        s.projects.insert(change.position, p);
        db::save_site(db, &s)?;
        db::log(
            db,
            if index.is_some() {
                "更新项目资料及排序"
            } else {
                "新增项目"
            },
        )
    })
    .await
}
#[derive(Deserialize)]
pub struct TimelineChange {
    timeline: Vec<TimelineItem>,
}

pub async fn timeline(
    State(app): State<App>,
    Input(mut change): Input<TimelineChange>,
) -> Result<Json<Value>> {
    mutate(app, move |db, _| {
        let mut site = db::site(db)?;
        for row in &mut change.timeline {
            row.period = row.period.trim().to_owned();
            row.title = row.title.trim().to_owned();
            if row.period.is_empty() || row.title.is_empty() {
                return Err(Error::invalid("请填写经历的时间和标题。"));
            }
            if let Some(slug) = &row.project_slug
                && !site.projects.iter().any(|p| p.slug == *slug)
            {
                return Err(Error::invalid("经历关联的项目不存在。"));
            }
        }
        site.timeline = change.timeline;
        db::save_site(db, &site)?;
        db::log(db, "更新个人经历")
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackChange {
    stack_groups: Vec<StackGroup>,
}

pub async fn stack_groups(
    State(app): State<App>,
    Input(mut change): Input<StackChange>,
) -> Result<Json<Value>> {
    mutate(app, move |db, _| {
        let mut titles = std::collections::HashSet::new();
        for group in &mut change.stack_groups {
            group.title = group.title.trim().to_owned();
            if group.title.is_empty()
                || group.items.is_empty()
                || group.items.iter().any(|v| v.trim().is_empty())
            {
                return Err(Error::invalid("请填写分组名称和有效的技术名称。"));
            }
            if !titles.insert(&group.title) {
                return Err(Error::conflict("技术分组名称已存在。"));
            }
            let mut seen = std::collections::HashSet::new();
            group.items.retain_mut(|item| {
                *item = item.trim().to_owned();
                seen.insert(item.clone())
            });
        }
        let mut site = db::site(db)?;
        site.stack_groups = change.stack_groups;
        db::save_site(db, &site)?;
        db::log(db, "更新技术栈")
    })
    .await
}

pub async fn profile(
    State(app): State<App>,
    Input(profile): Input<Profile>,
) -> Result<Json<Value>> {
    let media_base = app.media_base.clone();
    mutate(app, move |db, _files| {
        let email_ok = profile.email.split_once('@').is_some_and(|(a, b)| {
            !a.is_empty() && !b.contains('@') && b.contains('.') && !b.ends_with('.')
        }) && !profile.email.chars().any(char::is_whitespace);
        if profile.name.trim().is_empty()
            || !safe_link(&profile.avatar)
            || !safe_link(&profile.github)
            || !email_ok
        {
            return Err(Error::invalid("请核对姓名、头像、GitHub 和邮箱。"));
        }
        let mut s = db::site(db)?;
        media::require_managed(db, &profile.avatar, &media_base)?;
        s.profile = profile;
        db::save_site(db, &s)?;
        db::log(db, "更新站点资料")
    })
    .await
}

#[derive(Deserialize)]
pub struct Selection {
    paths: Vec<String>,
}

pub async fn featured(
    State(app): State<App>,
    Input(selection): Input<Selection>,
) -> Result<Json<Value>> {
    mutate(app, move |db, _files| {
        let mut seen = std::collections::HashSet::new();
        for path in &selection.paths {
            if !seen.insert(path)
                || !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM notes WHERE path=? AND status='published')",
                    [path],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Err(Error::invalid("请选择互不重复的公开笔记永久地址。"));
            }
        }
        let mut site = db::site(db)?;
        site.featured = selection.paths;
        db::save_site(db, &site)?;
        db::log(db, "更新首页精选笔记")
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Purge {
    confirm_slug: String,
}

pub async fn purge(
    State(app): State<App>,
    Path(id): Path<UuidParam>,
    Input(confirm): Input<Purge>,
) -> Result<Json<Value>> {
    mutate(app, move |db, _files| {
        let (slug, status, path): (String, String, Option<String>) = db
            .query_row(
                "SELECT slug,status,path FROM notes WHERE id=?",
                [&id.0],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or_else(Error::missing)?;
        if status != "trash" || slug != confirm.confirm_slug {
            return Err(Error::conflict("请在回收站核对笔记地址后确认彻底删除。"));
        }
        if let Some(path) = path {
            let mut site = db::site(db)?;
            site.featured.retain(|p| p != &path);
            for project in &mut site.projects {
                if let Some(links) = &mut project.notes {
                    links.retain(|p| p != &path);
                }
            }
            db::save_site(db, &site)?;
        }
        db.execute("DELETE FROM notes WHERE id=?", [&id.0])?;
        db::log(db, &format!("彻底删除笔记 {slug}"))
    })
    .await
}
