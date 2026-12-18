use reqwest::{
    Method, StatusCode,
    blocking::{Client, RequestBuilder, Response, multipart},
    header::{CACHE_CONTROL, COOKIE, ORIGIN, SET_COOKIE},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Cursor},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use tempfile::TempDir;
use uuid::Uuid;

const ORIGIN_URL: &str = "http://127.0.0.1:4175";
const BIN: &str = env!("CARGO_BIN_EXE_blog-backend");
const PASS: &str = "integration-test-password";
struct Server {
    child: Child,
    client: Client,
    url: String,
    admin: String,
    db: PathBuf,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start(path: &Path) -> Self {
        let mut child = Command::new(BIN)
            .env("BLOG_DB", path)
            .env("BLOG_ADMIN_PASSWORD", PASS)
            .env("BLOG_BIND", "127.0.0.1:0")
            .env("BLOG_ORIGINS", ORIGIN_URL)
            .env("BLOG_MEDIA_BASE", "/api/v1/media")
            .env("BLOG_STATIC_ROOT", path.parent().unwrap())
            .env_remove("BLOG_TRUSTED_PROXY")
            .env_remove("BLOG_COOKIE_SECURE")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        stderr.read_line(&mut line).unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::stderr());
        });
        let url = line
            .split_whitespace()
            .last()
            .unwrap()
            .trim_end_matches("/api/v1")
            .to_string();
        assert!(url.starts_with("http://127.0.0.1:"), "{line}");
        Self {
            child,
            client: Client::builder()
                .user_agent("BlogContractTest/1")
                .timeout(Duration::from_secs(6))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            url,
            admin: String::new(),
            db: path.into(),
        }
    }
    fn request(&self, method: &str, path: &str) -> RequestBuilder {
        self.client
            .request(
                Method::from_bytes(method.as_bytes()).unwrap(),
                format!("{}{path}", self.url),
            )
            .header(ORIGIN, ORIGIN_URL)
    }
    fn api(&self, method: &str, path: &str) -> RequestBuilder {
        self.request(method, &format!("/api/v1{path}"))
    }
    fn admin(&self, method: &str, path: &str) -> RequestBuilder {
        self.api(method, path).header(COOKIE, &self.admin)
    }
    fn login(&mut self) {
        let response = response(
            self.api("POST", "/admin/session")
                .json(&json!({"password":PASS})),
            200,
        );
        self.admin = get_cookie(&response);
        assert!(
            response.json::<Value>().unwrap()["expiresAt"]
                .as_str()
                .unwrap()
                .ends_with("+00:00")
        );
    }
    fn note(&self, id: &str, draft: &Value, publish: bool, status: u16) -> Value {
        body(
            self.admin("PUT", &format!("/admin/notes/{id}"))
                .json(&json!({ "draft":draft,"publish":publish })),
            status,
        )
    }
    fn status(&self, id: &str, from: &str, to: &str, expected: u16) -> Value {
        body(
            self.admin("PATCH", &format!("/admin/notes/{id}/status"))
                .json(&json!({"from":from,"status":to})),
            expected,
        )
    }
    fn upload(&self, name: &str, bytes: Vec<u8>, code: u16) -> Value {
        let file = multipart::Part::bytes(bytes)
            .file_name(name.to_string())
            .mime_str("image/png")
            .unwrap();
        body(
            self.admin("POST", "/admin/media")
                .multipart(multipart::Form::new().part("file", file)),
            code,
        )
    }
}
fn response(req: RequestBuilder, status: u16) -> Response {
    let r = req.send().unwrap();
    let actual = r.status();
    if actual.as_u16() != status {
        panic!("期望 {status}，收到 {actual} {}", r.text().unwrap());
    }
    r
}
fn body(req: RequestBuilder, status: u16) -> Value {
    let value: Value = response(req, status).json().unwrap();
    if status >= 400 {
        assert!(value["code"].is_string() && value["message"].is_string());
    }
    value
}
fn get_cookie(r: &Response) -> String {
    let value = r.headers()[SET_COOKIE].to_str().unwrap();
    assert!(value.contains("HttpOnly") && value.contains("SameSite=Lax"));
    value.split(';').next().unwrap().to_owned()
}
fn draft(slug: &str) -> Value {
    json!({"slug":slug,"title":"接口联调","body":"原始正文","series":"Rust","summary":"测试摘要","tags":"后端，SQLite","date":"2025-10-12"})
}
fn png() -> Vec<u8> {
    let mut file = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut file, image::ImageFormat::Png)
        .unwrap();
    file.into_inner()
}

#[test]
fn session_origin_projects_and_profile() {
    let dir = TempDir::new().unwrap();
    let mut s = Server::start(&dir.path().join("blog.db"));
    body(s.api("GET", "/admin/workspace"), 401);
    body(s.api("GET", "/admin/export"), 401);
    body(
        s.client
            .post(format!("{}/api/v1/admin/session", s.url))
            .json(&json!({"password":PASS})),
        403,
    );
    body(
        s.client
            .post(format!("{}/api/v1/admin/session", s.url))
            .header(ORIGIN, "https://unlisted.example")
            .json(&json!({"password":PASS})),
        403,
    );
    let options = response(
        s.api("OPTIONS", "/admin/profile")
            .header("access-control-request-method", "PUT")
            .header("access-control-request-headers", "content-type"),
        200,
    );
    assert_eq!(options.headers()["access-control-allow-origin"], ORIGIN_URL);
    assert_eq!(
        options.headers()["access-control-allow-credentials"],
        "true"
    );
    s.login();
    assert!(
        response(s.admin("GET", "/admin/session"), 200).headers()[CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("no-store")
    );
    let ws = body(s.admin("GET", "/admin/workspace"), 200);
    let mut profile = ws["profile"].clone();
    profile["name"] = json!("测试站长");
    body(s.admin("PUT", "/admin/profile").json(&profile), 200);
    profile["github"] = json!("javascript:alert(0)");
    body(s.admin("PUT", "/admin/profile").json(&profile), 422);
    let mut project = ws["projects"][1].clone();
    body(
        s.admin("PUT", "/admin/projects/1")
            .json(&json!({"project":project,"position":0})),
        200,
    );
    let site = body(s.api("GET", "/public/site"), 200);
    assert_eq!(site["projects"][0], project);
    assert_eq!(site["profile"]["name"], "测试站长");
    project["docsUrl"] = json!("//untrusted.example");
    body(
        s.admin("PUT", "/admin/projects/0")
            .json(&json!({"project":project,"position":0})),
        422,
    );
    body(
        s.admin("PUT", "/admin/projects/900")
            .json(&json!({"project":project,"position":0})),
        400,
    );
    body(
        s.admin("PUT", "/admin/notes/invalid-id").json(&json!({})),
        400,
    );
    body(
        s.admin("PUT", "/admin/profile")
            .body("{")
            .header("content-type", "application/json"),
        400,
    );
    response(s.admin("DELETE", "/admin/session"), 204);
    body(s.admin("GET", "/admin/workspace"), 401);
    s.login();
    let db = rusqlite::Connection::open(&s.db).unwrap();
    db.execute("UPDATE sessions SET expires=0", []).unwrap();
    body(s.admin("GET", "/admin/session"), 401);
    for _ in 0..6 {
        body(
            s.api("POST", "/admin/session")
                .json(&json!({"password":"incorrect"})),
            401,
        );
    }
    body(
        s.api("POST", "/admin/session")
            .json(&json!({"password":"incorrect"})),
        429,
    );
}

#[test]
fn publication_media_and_restore() {
    let dir = TempDir::new().unwrap();
    let mut s = Server::start(&dir.path().join("blog.db"));
    s.login();
    let id = Uuid::new_v4().to_string();
    let mut a = draft("snapshot");
    a["body"] = json!("![插图][logo]\n\n[logo]: diagram.png\n\n`![代码](missing.png)`");
    s.note(&id, &a, false, 200);
    let detail = "/public/notes/snapshot";
    body(s.api("GET", detail), 404);
    s.note(&id, &a, true, 422);
    s.upload("diagram.png", b"not a png".to_vec(), 422);
    s.upload("large.png", vec![0; 1024 * 1024 + 1], 413);
    s.upload("diagram.png", png(), 200);
    s.upload("diagram.png", png(), 409);
    let media = "/media/diagram.png";
    body(s.api("GET", media), 404);
    assert_eq!(response(s.admin("GET", media), 200).bytes().unwrap(), png());
    s.note(&id, &a, true, 200);
    s.note(&Uuid::new_v4().to_string(), &a, true, 409);
    s.note(&id, &a, true, 200);
    assert_eq!(
        body(s.api("GET", detail), 200)["media"][0]["name"],
        "diagram.png"
    );
    let mut external = draft("external");
    external["body"] = json!("![外站](https://other.example/api/v1/media/diagram.png)");
    s.note(&Uuid::new_v4().to_string(), &external, true, 200);
    assert_eq!(
        body(s.api("GET", "/public/notes/external"), 200)["media"],
        json!([])
    );
    external["body"] = json!("![丢失的站内图片](/absent.png)");
    external["slug"] = json!("absent-image");
    s.note(&Uuid::new_v4().to_string(), &external, true, 422);
    let mut revision = a.clone();
    revision["date"] = json!("2026-02-30");
    s.note(&id, &revision, true, 422);
    revision["date"] = json!("2025-10-13");
    revision["body"] = json!("未发布修订");
    s.note(&id, &revision, false, 200);
    assert_eq!(body(s.api("GET", detail), 200)["note"], a);
    body(s.admin("DELETE", "/admin/media?name=diagram.png"), 409);
    let path = "/notebook/?note=snapshot";
    let project = json!({"title":"关联笔记","description":"公开状态测试","tags":[],"highlights":[],"notes":[path]});
    body(
        s.admin("POST", "/admin/projects")
            .json(&json!({"project":project,"position":0})),
        200,
    );
    assert_eq!(
        body(s.api("GET", "/public/site"), 200)["projects"][0]["notes"],
        json!([path])
    );
    body(
        s.admin("PUT", "/admin/featured")
            .json(&json!({"paths":[path]})),
        200,
    );
    s.status(&id, "published", "offline", 200);
    body(s.api("GET", detail), 404);
    body(s.api("GET", media), 404);
    assert_eq!(
        body(s.api("GET", "/public/site"), 200)["featured"],
        json!([])
    );
    assert_eq!(
        body(s.api("GET", "/public/site"), 200)["projects"][0]["notes"],
        json!([])
    );
    assert_eq!(
        body(s.admin("GET", "/admin/workspace"), 200)["projects"][0]["notes"],
        json!([path])
    );
    s.status(&id, "published", "trash", 409);
    s.status(&id, "offline", "trash", 200);
    s.status(&id, "trash", "published", 409);
    s.status(&id, "trash", "offline", 200);
    s.status(&id, "offline", "published", 200);
    let backup = body(s.admin("GET", "/admin/export"), 200);
    let file = dir.path().join("backup.json");
    fs::write(&file, serde_json::to_vec(&backup).unwrap()).unwrap();
    let target = dir.path().join("restored.db");
    assert!(
        Command::new(BIN)
            .arg("restore")
            .arg(&file)
            .arg(&target)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        !Command::new(BIN)
            .arg("restore")
            .arg(&file)
            .arg(&target)
            .status()
            .unwrap()
            .success()
    );
    let mut fresh = Server::start(&target);
    body(
        fresh
            .api("GET", "/admin/workspace")
            .header(COOKIE, &s.admin),
        401,
    );
    fresh.login();
    assert_eq!(body(fresh.api("GET", detail), 200)["note"], a);
    assert_eq!(
        body(fresh.admin("GET", "/admin/workspace"), 200)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id)
            .unwrap()["draft"],
        revision
    );
    assert_eq!(
        response(fresh.api("GET", media), 200).bytes().unwrap(),
        png()
    );
    s.note(&id, &revision, true, 200);
    assert_eq!(body(s.api("GET", detail), 200)["note"]["date"], a["date"]);
    body(s.api("GET", media), 404);
    body(s.admin("DELETE", "/admin/media?name=diagram.png"), 200);
    revision["slug"] = json!("different");
    s.note(&id, &revision, true, 409);
    let purge = format!("/admin/notes/{id}");
    body(
        s.admin("DELETE", &purge)
            .json(&json!({"confirmSlug":"snapshot"})),
        409,
    );
    s.status(&id, "published", "trash", 200);
    body(
        s.admin("DELETE", &purge)
            .json(&json!({"confirmSlug":"wrong"})),
        409,
    );
    body(
        s.admin("DELETE", &purge)
            .json(&json!({"confirmSlug":"snapshot"})),
        200,
    );
    assert!(
        !body(s.admin("GET", "/admin/workspace"), 200)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == id)
    );
}

#[test]
fn real_feedback_windows_and_legacy_route() {
    let dir = TempDir::new().unwrap();
    let mut s = Server::start(&dir.path().join("blog.db"));
    s.login();
    let id = Uuid::new_v4().to_string();
    s.note(&id, &draft("legacy-test"), true, 200);
    let db = rusqlite::Connection::open(&s.db).unwrap();
    db.execute("UPDATE notes SET path='/blog/test/' WHERE id=?", [&id])
        .unwrap();
    let page = json!({"path":"/blog/test/"});
    assert_eq!(
        response(s.request("GET", "/blog/test/index.html"), 307).headers()["location"],
        "/notebook/?note=legacy-test"
    );
    s.note(&Uuid::new_v4().to_string(), &draft("test"), true, 409);
    let read = "/public/note-reads";
    let like = "/public/note-like";
    assert_eq!(body(s.admin("POST", read).json(&page), 200)["reads"], 0);
    assert_eq!(
        body(
            s.api("POST", read)
                .header("user-agent", "Googlebot")
                .json(&page),
            200
        )["reads"],
        0
    );
    let first = response(s.api("POST", read).json(&page), 200);
    let anon = get_cookie(&first);
    assert_eq!(first.json::<Value>().unwrap()["reads"], 1);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                assert_eq!(
                    body(s.api("POST", read).header(COOKIE, &anon).json(&page), 200)["reads"],
                    1
                );
                assert_eq!(
                    body(
                        s.api("PUT", like)
                            .header(COOKIE, &anon)
                            .json(&json!({"path":"/blog/test/","liked":true})),
                        200
                    )["likes"],
                    1
                );
            });
        }
    });
    let unset = body(
        s.api("PUT", like)
            .header(COOKIE, &anon)
            .json(&json!({"path":"/blog/test/","liked":false})),
        200,
    );
    assert_eq!(unset, json!({"reads":1,"likes":0,"liked":false}));
    let site = body(s.api("GET", "/public/site"), 200);
    assert_eq!(site["popular"][0]["reads"], 1);
    db.execute("UPDATE reads SET at=unixepoch()-1800", [])
        .unwrap();
    assert_eq!(
        body(
            s.api("POST", read)
                .header(COOKIE, &anon)
                .json(&json!({"path":"/notebook/?note=legacy-test"})),
            200
        )["reads"],
        2
    );
    for _ in 0..2 {
        body(
            s.api("POST", "/public/home-clicks")
                .header(COOKIE, &anon)
                .json(&page),
            200,
        );
    }
    let metrics = body(
        s.admin("GET", "/admin/note-metrics?path=%2Fblog%2Ftest%2F"),
        200,
    );
    assert_eq!(metrics["reads"], 2);
    assert_eq!(metrics["homeClicks"], 1);
    assert_eq!(
        metrics["daily"]
            .as_object()
            .unwrap()
            .values()
            .map(|n| n.as_i64().unwrap())
            .sum::<i64>(),
        2
    );
    db.execute("UPDATE reads SET at=unixepoch()-31*86400", [])
        .unwrap();
    assert_eq!(
        body(s.api("GET", "/public/site"), 200)["popular"],
        json!([])
    );
    s.status(&id, "published", "offline", 200);
    body(s.api("POST", read).json(&page), 404);
    response(
        s.request("GET", "/blog/test/"),
        StatusCode::NOT_FOUND.as_u16(),
    );
}

#[test]
fn accepted_image_formats_and_profile_avatar() {
    let dir = TempDir::new().unwrap();
    let mut server = Server::start(&dir.path().join("blog.db"));
    server.login();
    let image = image::DynamicImage::new_rgb8(2, 2);
    let mut samples = Vec::new();
    for (name, mime, format) in [
        ("swatch.png", "image/png", image::ImageFormat::Png),
        ("swatch.jpg", "image/jpeg", image::ImageFormat::Jpeg),
        ("swatch.webp", "image/webp", image::ImageFormat::WebP),
        ("swatch.gif", "image/gif", image::ImageFormat::Gif),
    ] {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format).unwrap();
        samples.push((name, mime, out.into_inner()));
    }
    samples.push((
        "swatch.avif",
        "image/avif",
        include_bytes!("fixtures/swatch.avif").to_vec(),
    ));
    for (name, mime, bytes) in samples {
        let file = multipart::Part::bytes(bytes.clone())
            .file_name(name)
            .mime_str(mime)
            .unwrap();
        body(
            server
                .admin("POST", "/admin/media")
                .multipart(multipart::Form::new().part("file", file)),
            200,
        );
        let path = format!("/media/{name}");
        body(server.api("GET", &path), 404);
        let read = response(server.admin("GET", &path), 200);
        assert_eq!(read.headers()["content-type"], mime);
        assert_eq!(read.bytes().unwrap(), bytes);
    }
    let ws = body(server.admin("GET", "/admin/workspace"), 200);
    let old = ws["profile"].clone();
    let mut profile = old.clone();
    profile["avatar"] = json!("/api/v1/media/swatch.png");
    body(server.admin("PUT", "/admin/profile").json(&profile), 200);
    response(server.api("GET", "/media/swatch.png"), 200);
    body(server.admin("DELETE", "/admin/media?name=swatch.png"), 409);
    body(server.admin("PUT", "/admin/profile").json(&old), 200);
    body(server.api("GET", "/media/swatch.png"), 404);
}

#[test]
fn migrates_legacy_payloads_and_removes_unlinked_files() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("blog.sqlite3");
    drop(Server::start(&path));
    let root = path.with_added_extension("files");
    let id = Uuid::new_v4().to_string();
    let live = draft("legacy-payload");
    let mut edited = live.clone();
    edited["body"] = json!("草稿专用内容\n\n---\n\n尾部换行\r\n");
    let image = png();
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "ALTER TABLE notes RENAME COLUMN draft_file TO draft;
            ALTER TABLE notes RENAME COLUMN published_file TO published;
            ALTER TABLE notes DROP COLUMN public_index;
            DROP TABLE media;
            CREATE TABLE media(name TEXT PRIMARY KEY,mime TEXT NOT NULL,data BLOB NOT NULL);
            PRAGMA user_version=2;",
        )
        .unwrap();
        db.execute("INSERT INTO notes(id,slug,path,status,draft,published,first_public,public_updated,updated)
            VALUES(?1,'legacy-payload','/blog/payload/','published',?2,?3,'2025-10-12','2025-10-12','2025-10-12')",
            rusqlite::params![id,edited,live]).unwrap();
        db.execute(
            "INSERT INTO media VALUES('original.png','image/png',?)",
            [&image],
        )
        .unwrap();
    }
    let mut server = Server::start(&path);
    server.login();
    assert_eq!(
        body(server.api("GET", "/public/notes/legacy-payload"), 200)["note"],
        live
    );
    assert_eq!(
        body(server.admin("GET", "/admin/workspace"), 200)["entries"][0]["draft"],
        edited
    );
    let db = rusqlite::Connection::open(&path).unwrap();
    let (draft_key, live_key): (String, String) = db
        .query_row("SELECT draft_file,published_file FROM notes", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let image_key: String = db
        .query_row("SELECT file FROM media", [], |r| r.get(0))
        .unwrap();
    for (key, expected) in [(&draft_key, &edited), (&live_key, &live)] {
        let text = fs::read_to_string(root.join(key)).unwrap();
        let (header, content) = text
            .strip_prefix("---\n")
            .unwrap()
            .split_once("\n---\n")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(header).unwrap()["title"],
            expected["title"]
        );
        assert_eq!(content, expected["body"].as_str().unwrap());
    }
    for (table, old_cols) in [("notes", "'draft','published'"), ("media", "'data'")] {
        let sql =
            format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name IN ({old_cols})");
        assert_eq!(db.query_row(&sql, [], |r| r.get::<_, u32>(0)).unwrap(), 0);
    }
    assert_eq!(fs::read(root.join(&image_key)).unwrap(), image);
    body(
        server.admin("DELETE", "/admin/media?name=original.png"),
        200,
    );
    assert!(!root.join(image_key).exists());
    server.note(&id, &live, false, 200);
    assert!(!root.join(draft_key).exists());
    assert!(root.join(&live_key).exists());
    server.status(&id, "published", "trash", 200);
    body(
        server
            .admin("DELETE", &format!("/admin/notes/{id}"))
            .json(&json!({"confirmSlug":"legacy-payload"})),
        200,
    );
    assert!(!root.join(live_key).exists());
    assert_eq!(
        fs::read_dir(root.join("articles/drafts")).unwrap().count(),
        0
    );
}

#[test]
fn comments_are_flat_public_and_moderated() {
    let dir = TempDir::new().unwrap();
    let mut server = Server::start(&dir.path().join("blog.db"));
    server.login();
    let id = Uuid::new_v4().to_string();
    let slug = "comment-test";
    let endpoint = "/public/notes/comment-test/comments";
    server.note(&id, &draft(slug), false, 200);
    body(server.api("GET", endpoint), 404);
    server.note(&id, &draft(slug), true, 200);
    assert_eq!(
        body(server.api("GET", endpoint), 200),
        json!({"items":[],"nextCursor":null})
    );
    body(
        server.api("POST", endpoint).json(&json!({"body":" " })),
        422,
    );
    body(
        server
            .api("POST", endpoint)
            .json(&json!({"body":"回复","parentId":1})),
        400,
    );
    let comment = body(
        server
            .api("POST", endpoint)
            .json(&json!({"name":" ","body":"  <em>保持文本</em>  "})),
        201,
    );
    assert_eq!(comment["name"], "匿名访客");
    assert_eq!(comment["body"], "<em>保持文本</em>");
    let comment_id = comment["id"].as_i64().unwrap();
    assert_eq!(
        body(server.api("GET", endpoint), 200)["items"],
        json!([comment])
    );
    let remove = format!("/admin/comments/{comment_id}");
    body(server.api("DELETE", &remove), 401);
    body(server.api("GET", "/admin/comments"), 401);
    assert_eq!(
        body(server.admin("GET", "/admin/comments"), 200)["items"][0]["slug"],
        slug
    );
    server.status(&id, "published", "offline", 200);
    body(server.api("GET", endpoint), 404);
    body(
        server.api("POST", endpoint).json(&json!({"body":"已下线"})),
        404,
    );
    let archive = body(server.admin("GET", "/admin/export"), 200);
    assert_eq!(archive["comments"][0]["note_id"], id);
    assert_eq!(archive["comments"][0]["id"], comment_id);
    let backup = dir.path().join("backup.json");
    let restored_db = dir.path().join("restored.db");
    fs::write(&backup, serde_json::to_vec(&archive).unwrap()).unwrap();
    assert!(
        Command::new(BIN)
            .arg("restore")
            .arg(backup)
            .arg(&restored_db)
            .status()
            .unwrap()
            .success()
    );
    let mut restored = Server::start(&restored_db);
    restored.login();
    restored.status(&id, "offline", "published", 200);
    assert_eq!(
        body(restored.api("GET", endpoint), 200)["items"][0]["id"],
        comment_id
    );
    response(restored.admin("DELETE", &remove), 204);
    assert_eq!(body(restored.api("GET", endpoint), 200)["items"], json!([]));
    body(restored.admin("DELETE", &remove), 404);
    server.status(&id, "offline", "published", 200);
    for _ in 0..2 {
        body(
            server
                .api("POST", endpoint)
                .json(&json!({"body":"有效提交"})),
            201,
        );
    }
    body(
        server
            .api("POST", endpoint)
            .json(&json!({"body":"再次提交"})),
        429,
    );
}

#[test]
fn workspace_upgrade_order_and_atomic_lists() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("site.db");
    drop(Server::start(&path));
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA user_version=4").unwrap();
        db.execute(
            "UPDATE site SET data=?",
            [include_str!("../seed/site.json")],
        )
        .unwrap();
    }
    let old = Server::start(&path);
    let site = body(old.api("GET", "/public/site"), 200);
    let slugs: std::collections::HashSet<_> = site["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs.len(), 3);
    assert!(!slugs.contains(""));
    assert_eq!(site["projects"][0]["docsUrl"], "/projects/hc089ddg/");
    drop(old);
    let mut s = Server::start(&path);
    assert_eq!(site, body(s.api("GET", "/public/site"), 200));
    for (method, route) in [
        ("POST", "/admin/projects"),
        ("PUT", "/admin/timeline"),
        ("PUT", "/admin/stack-groups"),
    ] {
        body(s.api(method, route).json(&json!({})), 401);
    }
    s.login();
    body(
        s.client
            .put(format!("{}/api/v1/admin/timeline", s.url))
            .header(COOKIE, &s.admin)
            .header(ORIGIN, "https://other.example")
            .json(&json!({"timeline":[]})),
        403,
    );
    let get = || body(s.admin("GET", "/admin/workspace"), 200);
    let put = |path: &str, v: Value, status| body(s.admin("PUT", path).json(&v), status);
    let before = get();
    for (url, k) in [
        ("/admin/timeline", "timeline"),
        ("/admin/stack-groups", "stackGroups"),
    ] {
        for bad in [json!({}), json!({k:null}), json!({k:""}), json!({k:[{}]})] {
            put(url, bad, 400);
        }
    }
    let mut row = json!({"title":"经历","period":"至今","subtitle":"","description":"","projectSlug":"missing"});
    put(
        "/admin/timeline",
        json!({"timeline":[before["timeline"][0],row]}),
        422,
    );
    let group = json!({"title":"应用","items":["Vue","Rust"]});
    put(
        "/admin/stack-groups",
        json!({"stackGroups":[group,group]}),
        409,
    );
    put(
        "/admin/stack-groups",
        json!({"stackGroups":[group,{"title":"工具","items":[" "]}]}),
        422,
    );
    assert_eq!(before, get());
    let mut p = before["projects"][1].clone();
    row["projectSlug"] = p["slug"].clone();
    let timeline = json!([row, before["timeline"][0]]);
    put("/admin/timeline", json!({"timeline":timeline}), 200);
    let groups = json!([group, before["stackGroups"][0]]);
    put("/admin/stack-groups", json!({"stackGroups":groups}), 200);
    p["title"] = json!("改名");
    let update = json!({"position":0,"project":p});
    let saved = put("/admin/projects/1", update.clone(), 200);
    assert_eq!(saved["projects"][0], p);
    put("/admin/projects/1", update, 409);
    assert_eq!(get(), saved);
    let result = put("/admin/profile", before["profile"].clone(), 200);
    for data in [result, body(s.api("GET", "/public/site"), 200)] {
        assert_eq!(data["timeline"], timeline);
        assert_eq!(data["stackGroups"], groups);
        assert_eq!(data["projects"][0], p);
    }
    put("/admin/timeline", json!({"timeline":[]}), 200);
    put("/admin/stack-groups", json!({"stackGroups":[]}), 200);
    for data in [get(), body(s.api("GET", "/public/site"), 200)] {
        assert_eq!(data["timeline"], json!([]));
        assert_eq!(data["stackGroups"], json!([]));
    }
}

#[test]
fn project_creation_covers_and_backup() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("site.db");
    drop(Server::start(&path));
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("UPDATE site SET data=json_set(data,'$.projects',json('[]'))")
        .unwrap();
    let mut s = Server::start(&path);
    s.login();
    let name = "校园%20.png";
    let ws = s.upload(name, png(), 200);
    assert!(ws["timeline"].is_array() && ws["stackGroups"].is_array());
    let url = ws["media"][0]["url"].as_str().unwrap();
    let delete = || s.admin("DELETE", "/admin/media").query(&[("name", name)]);
    response(s.request("GET", url), 404);
    response(s.request("GET", url).header(COOKIE, &s.admin), 200);
    s.upload(name, png(), 409);
    s.upload("too-big.png", vec![0; 1048577], 413);
    let add = |p: &Value, pos: usize, status| {
        body(
            s.admin("POST", "/admin/projects")
                .json(&json!({"project":p,"position":pos})),
            status,
        )
    };
    let mut p = json!({"title":" 校园 ","description":" 介绍 ","tags":[],"highlights":[]});
    add(&p, 1, 400);
    for (key, val) in [
        ("sourceUrl", "/local"),
        ("coverUrl", "/api/v1/media/missing"),
        ("title", " "),
        ("description", " "),
        ("docsUrl", "javascript:void(0)"),
    ] {
        let mut bad = p.clone();
        bad[key] = json!(val);
        add(&bad, 0, 422);
    }
    p["coverUrl"] = json!(format!("https://other.example{url}"));
    let mut first = add(&p, 0, 200)["projects"][0].clone();
    assert_eq!(first["title"], "校园");
    assert_eq!(first["featured"], false);
    response(s.request("GET", url), 404);
    add(&p, 1, 409);
    p["title"] = json!("第二个");
    p["coverUrl"] = json!(url);
    let mut second = add(&p, 1, 200)["projects"][1].clone();
    let edit = |i: usize, p: &Value| {
        body(
            s.admin("PUT", &format!("/admin/projects/{i}"))
                .json(&json!({"project":p,"position":i})),
            200,
        )
    };
    first["coverUrl"] = json!(url);
    let saved = edit(0, &first);
    body(delete(), 409);
    let backup = dir.path().join("backup.json");
    let target = dir.path().join("restored.db");
    fs::write(
        &backup,
        response(s.admin("GET", "/admin/export"), 200)
            .bytes()
            .unwrap(),
    )
    .unwrap();
    assert!(
        Command::new(BIN)
            .arg("restore")
            .arg(backup)
            .arg(&target)
            .status()
            .unwrap()
            .success()
    );
    let restored = Server::start(&target);
    assert_eq!(
        body(restored.api("GET", "/public/site"), 200)["projects"],
        saved["projects"]
    );
    assert_eq!(
        response(restored.request("GET", url), 200).bytes().unwrap(),
        png()
    );
    first.as_object_mut().unwrap().remove("coverUrl");
    edit(0, &first);
    response(s.request("GET", url), 200);
    body(delete(), 409);
    s.upload("new.png", png(), 200);
    second["coverUrl"] = json!("/api/v1/media/new.png");
    edit(1, &second);
    response(s.api("GET", "/media/new.png"), 200);
    response(s.request("GET", url), 404);
    body(delete(), 200);
    second.as_object_mut().unwrap().remove("coverUrl");
    edit(1, &second);
    response(s.api("GET", "/media/new.png"), 404);
}
