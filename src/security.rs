use crate::{
    App, db,
    error::{Error, Input, Result},
};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use ring::digest;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const ADMIN: &str = "blog_admin";
const VISITOR: &str = "blog_visitor";
const SESSION_SECONDS: i64 = 12 * 3600;
fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}
pub fn hash(s: &str) -> String {
    digest::digest(&digest::SHA256, s.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn set_cookie(name: &str, value: &str, ttl: i64, secure: bool) -> HeaderValue {
    let flags = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={ttl}{flags}"
    ))
    .unwrap()
}
pub fn visitor(headers: &HeaderMap, secure: bool) -> (String, Option<HeaderValue>) {
    if let Some(id) = cookie(headers, VISITOR).and_then(|s| Uuid::parse_str(s).ok()) {
        return (hash(&id.to_string()), None);
    }
    let id = Uuid::new_v4().to_string();
    (
        hash(&id),
        Some(set_cookie(VISITOR, &id, 365 * 86400, secure)),
    )
}
pub fn session_hash(h: &HeaderMap) -> String {
    cookie(h, ADMIN).map(hash).unwrap_or_default()
}
pub fn expires(db: &Connection, key: &str) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT expires FROM sessions WHERE token_hash=? AND expires>unixepoch()",
            [key],
            |r| r.get(0),
        )
        .optional()?)
}
pub async fn guard(State(app): State<App>, r: Request, next: Next) -> Result<Response> {
    let token = session_hash(r.headers());
    if token.is_empty() {
        return Err(Error::auth());
    }
    db::run(app.path.clone(), false, move |db| {
        expires(db, &token)?.ok_or_else(Error::auth)
    })
    .await?;
    Ok(next.run(r).await)
}
pub async fn policy(State(app): State<App>, r: Request, next: Next) -> Response {
    let read = matches!(
        *r.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    );
    let mut res = if !read
        && !r
            .headers()
            .get(header::ORIGIN)
            .is_some_and(|o| app.origins.contains(o))
    {
        Error::new(StatusCode::FORBIDDEN, "ORIGIN_DENIED", "请求来源未获许可。").into_response()
    } else {
        next.run(r).await
    };
    // 将路径解码等框架层错误也统一为 V1 错误对象。
    if (res.status().is_client_error() || res.status().is_server_error())
        && !res
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v == "application/json")
    {
        let status = res.status();
        res = match status {
            StatusCode::PAYLOAD_TOO_LARGE => Error::large(),
            StatusCode::NOT_FOUND => Error::missing(),
            StatusCode::METHOD_NOT_ALLOWED => {
                Error::new(status, "METHOD_NOT_ALLOWED", "此接口不支持该请求方法。")
            }
            _ => Error::new(status, "INVALID_REQUEST", "请求参数或路径有误。"),
        }
        .into_response();
    }
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    res.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub enum Limit {
    Login,
    Feedback,
    Comment,
}
#[derive(Default)]
pub struct Limiter(Mutex<HashMap<(IpAddr, Limit), (Instant, u32)>>);
impl Limiter {
    pub fn check(&self, ip: IpAddr, kind: Limit) -> Result<()> {
        let mut table = self.0.lock().map_err(Error::internal)?;
        let (seconds, limit) = match kind {
            Limit::Login => (300, 8),
            Limit::Feedback => (60, 90),
            Limit::Comment => (60, 5),
        };
        let now = Instant::now();
        table.retain(|_, (until, _)| *until > now);
        let bucket = table
            .entry((ip, kind))
            .or_insert((now + Duration::from_secs(seconds), 0));
        if bucket.1 >= limit {
            return Err(Error::new(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "操作过于频繁，请稍后重试。",
            ));
        }
        bucket.1 += 1;
        Ok(())
    }
}
pub fn client_ip(app: &App, peer: IpAddr, h: &HeaderMap) -> IpAddr {
    if app.trusted_proxy == Some(peer) {
        h.get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(peer)
    } else {
        peer
    }
}
#[derive(Deserialize)]
pub struct Login {
    password: String,
}
fn session_json(seconds: i64) -> axum::Json<serde_json::Value> {
    axum::Json(json!({"expiresAt":DateTime::from_timestamp(seconds,0).unwrap().to_rfc3339()}))
}
pub async fn login(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    h: HeaderMap,
    Input(body): Input<Login>,
) -> Result<Response> {
    app.limiter
        .check(client_ip(&app, peer.ip(), &h), Limit::Login)?;
    let valid = bool::from(
        hash(&body.password)
            .as_bytes()
            .ct_eq(app.password_hash.as_bytes()),
    );
    let token = Uuid::new_v4().to_string();
    let key = hash(&token);
    let old = session_hash(&h);
    let end = Utc::now().timestamp() + SESSION_SECONDS;
    db::run(app.path.clone(), true, move |db| {
        if valid {
            db.execute(
                "DELETE FROM sessions WHERE expires<=unixepoch() OR token_hash=?",
                [old],
            )?;
            db.execute("INSERT INTO sessions VALUES(?,?)", params![key, end])?;
        }
        db::log(
            db,
            if valid {
                "站长登录"
            } else {
                "登录失败"
            },
        )
    })
    .await?;
    if !valid {
        return Err(Error::new(
            StatusCode::UNAUTHORIZED,
            "INVALID_PASSWORD",
            "登录密码有误。",
        ));
    }
    Ok((
        [(
            header::SET_COOKIE,
            set_cookie(ADMIN, &token, SESSION_SECONDS, app.secure),
        )],
        session_json(end),
    )
        .into_response())
}
pub async fn session(State(app): State<App>, h: HeaderMap) -> Result<Response> {
    let key = session_hash(&h);
    let t = db::run(app.path.clone(), false, move |db| {
        expires(db, &key)?.ok_or_else(Error::auth)
    })
    .await?;
    Ok(session_json(t).into_response())
}
pub async fn logout(State(app): State<App>, h: HeaderMap) -> Result<Response> {
    let key = session_hash(&h);
    db::run(app.path.clone(), true, move |db| {
        if db.execute("DELETE FROM sessions WHERE token_hash=?", [key])? == 0 {
            return Err(Error::auth());
        }
        db::log(db, "站长退出")
    })
    .await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, set_cookie(ADMIN, "", 0, app.secure))],
    )
        .into_response())
}
