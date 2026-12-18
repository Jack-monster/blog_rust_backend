mod admin;
mod backup;
mod comments;
mod db;
mod error;
mod files;
mod media;
mod model;
mod public;
mod security;

use anyhow::{Context, bail};
use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{HeaderValue, Method, header},
    middleware,
    routing::{delete, get, patch, post, put},
};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
};
use tower_http::cors::CorsLayer;

#[derive(Clone)]
pub struct App(Arc<Config>);
pub struct Config {
    path: PathBuf,
    origins: Vec<HeaderValue>,
    password_hash: String,
    secure: bool,
    trusted_proxy: Option<IpAddr>,
    media_base: String,
    static_root: Option<PathBuf>,
    limiter: security::Limiter,
}
impl std::ops::Deref for App {
    type Target = Config;
    fn deref(&self) -> &Config {
        &self.0
    }
}
fn router(app: App) -> Router {
    let protected = Router::new()
        .route(
            "/admin/session",
            get(security::session).delete(security::logout),
        )
        .route("/admin/workspace", get(admin::workspace))
        .route("/admin/notes/{id}", put(admin::save).delete(admin::purge))
        .route("/admin/notes/{id}/status", patch(admin::transition))
        .route("/admin/projects", post(admin::create_project))
        .route("/admin/timeline", put(admin::timeline))
        .route("/admin/stack-groups", put(admin::stack_groups))
        .route("/admin/projects/{index}", put(admin::project))
        .route("/admin/featured", put(admin::featured))
        .route("/admin/profile", put(admin::profile))
        .route("/admin/media", post(media::upload).delete(media::remove))
        .route("/admin/note-metrics", get(public::metrics))
        .route("/admin/comments", get(comments::admin_list))
        .route("/admin/comments/{id}", delete(comments::remove))
        .route("/admin/export", get(backup::export))
        .route_layer(middleware::from_fn_with_state(app.clone(), security::guard));
    let api = protected
        .merge(Router::new().route("/admin/session", post(security::login)))
        .route("/public/site", get(public::site))
        .route("/public/notes/{slug}", get(public::detail))
        .route(
            "/public/notes/{slug}/comments",
            get(comments::list).post(comments::create),
        )
        .route("/public/note-reads", post(public::read))
        .route("/public/home-clicks", post(public::home_click))
        .route("/public/note-like", put(public::like))
        .route("/media/{name}", get(media::fetch));
    let cors = CorsLayer::new()
        .allow_origin(app.origins.clone())
        .allow_credentials(true)
        .allow_methods([
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([header::ACCEPT, header::CONTENT_TYPE]);
    Router::new()
        .nest("/api/v1", api)
        .route("/blog/{*path}", get(public::legacy))
        .route("/SpringAI/{*path}", get(public::legacy))
        .fallback(|| async { error::Error::missing() })
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            app.clone(),
            security::policy,
        ))
        .layer(cors)
        .with_state(app)
}
fn setting(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if let [mode, source, dest] = args.as_slice()
        && mode == "restore"
    {
        backup::restore(Path::new(source), Path::new(dest))?;
        println!("已恢复数据库 {dest}");
        return Ok(());
    }
    if !args.is_empty() {
        bail!("用法：blog-backend 或 blog-backend restore 备份.json 新数据库.sqlite3");
    }
    let addr: SocketAddr = setting("BLOG_BIND", "127.0.0.1:4318").parse()?;
    let path = PathBuf::from(setting("BLOG_DB", "data/blog.sqlite3"));
    let password = env::var("BLOG_ADMIN_PASSWORD").context("请设置 BLOG_ADMIN_PASSWORD")?;
    anyhow::ensure!(!password.trim().is_empty(), "站长密码不能为空");
    let origins = setting(
        "BLOG_ORIGINS",
        "http://127.0.0.1:4175,http://localhost:4175",
    );
    let origins: Vec<_> = origins
        .split(',')
        .map(str::trim)
        .map(|s| -> anyhow::Result<HeaderValue> {
            let u = url::Url::parse(s)?;
            anyhow::ensure!(
                matches!(u.scheme(), "http" | "https") && u.origin().ascii_serialization() == s,
                "来源必须是完整的 HTTP(S) Origin：{s}"
            );
            Ok(s.parse()?)
        })
        .collect::<anyhow::Result<_>>()?;
    let default_media = format!("http://{addr}/api/v1/media");
    let media_base = setting("BLOG_MEDIA_BASE", &default_media)
        .trim_end_matches('/')
        .to_string();
    anyhow::ensure!(
        admin::safe_link(&media_base) && media_base.ends_with("/api/v1/media"),
        "BLOG_MEDIA_BASE 应指向 /api/v1/media"
    );
    let default_secure = origins
        .iter()
        .any(|o| o.as_bytes().starts_with(b"https://"));
    let secure = setting(
        "BLOG_COOKIE_SECURE",
        if default_secure { "true" } else { "false" },
    )
    .parse()?;
    anyhow::ensure!(!default_secure || secure, "HTTPS 来源需要 Secure Cookie");
    let trusted_proxy = env::var("BLOG_TRUSTED_PROXY")
        .ok()
        .map(|s| s.parse())
        .transpose()?;
    let static_root = env::var_os("BLOG_STATIC_ROOT")
        .map(PathBuf::from)
        .map(std::fs::canonicalize)
        .transpose()?;
    db::init(&path)?;
    let app = App(Arc::new(Config {
        path,
        media_base,
        static_root,
        origins,
        password_hash: security::hash(&password),
        secure,
        trusted_proxy,
        limiter: Default::default(),
    }));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("博客服务已启动 http://{}/api/v1", listener.local_addr()?);
    axum::serve(
        listener,
        router(app).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
