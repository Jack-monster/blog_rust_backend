use crate::{
    db,
    error::{Error, Result},
    model::Draft,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

const FOLDERS: [&str; 3] = ["articles/drafts", "articles/published", "images"];

/// 每个数据库有独立的私有文件目录。共享锁允许读取一个完整快照，写锁覆盖落盘、提交及清理。
pub struct Files {
    pub root: PathBuf,
}

impl Files {
    pub fn for_db(path: &Path) -> Self {
        Self {
            root: path.with_added_extension("files"),
        }
    }

    pub fn lock(&self, write: bool) -> io::Result<File> {
        if let Some(dir) = self.root.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.with_added_extension("lock"))?;
        if write {
            lock.lock()?;
        } else {
            lock.lock_shared()?;
        }
        Ok(lock)
    }

    pub fn prepare(&self) -> io::Result<()> {
        for dir in FOLDERS {
            fs::create_dir_all(self.root.join(dir))?;
        }
        // 同步新层级的目录项，确保先写入的内容在断电后也能由已提交的索引找到。
        File::open(self.root.join("articles"))?.sync_all()?;
        File::open(&self.root)?.sync_all()?;
        let parent = self
            .root
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    fn put(&self, dir: &str, label: &str, ext: &str, bytes: &[u8]) -> Result<String> {
        let hash = ring::digest::digest(&ring::digest::SHA256, bytes);
        let digest: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let key = format!("{dir}/{label}{digest}.{ext}");
        let target = self.root.join(&key);
        if target.try_exists()? {
            if fs::read(&target)? != bytes {
                return Err(Error::internal("内容文件与索引的校验值不符"));
            }
        } else {
            let parent = self.root.join(dir);
            let mut temp = tempfile::Builder::new()
                .prefix(".pending-content-")
                .tempfile_in(&parent)?;
            temp.write_all(bytes)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&target).map_err(|e| e.error)?;
            File::open(parent)?.sync_all()?;
        }
        Ok(key)
    }

    pub fn save_article(&self, note: &Draft, published: bool) -> Result<String> {
        // JSON 对象是合法的 YAML front matter。正文按原始 UTF-8 字节写入。
        let meta = json!({"title":note.title,"slug":note.slug,"summary":note.summary,
            "series":note.series,"tags":note.tags,"date":note.date});
        let content = format!(
            "---\n{}\n---\n{}",
            serde_json::to_string_pretty(&meta)?,
            note.body
        );
        if !crate::admin::slug_ok(&note.slug) {
            return Err(Error::invalid("笔记地址无效。"));
        }
        let label = format!("{}--", &note.slug[..note.slug.len().min(120)]);
        self.put(
            if published {
                "articles/published"
            } else {
                "articles/drafts"
            },
            &label,
            "md",
            content.as_bytes(),
        )
    }

    pub fn save_image(&self, name: &str, bytes: &[u8]) -> Result<String> {
        let ext = name
            .rsplit_once('.')
            .map(|(_, s)| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif"
        ) {
            return Err(Error::invalid("图片扩展名无效。"));
        }
        self.put("images", "", &ext, bytes)
    }

    pub fn bytes(&self, key: &str) -> Result<Vec<u8>> {
        if !managed_key(key) {
            return Err(Error::internal("无效的内容文件路径"));
        }
        Ok(fs::read(self.root.join(key))?)
    }

    pub fn article(&self, key: &str) -> Result<Draft> {
        let raw = String::from_utf8(self.bytes(key)?).map_err(Error::internal)?;
        let (meta, body) = raw
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---\n"))
            .ok_or_else(|| Error::internal("笔记文件头无效"))?;
        let mut fields: Value = serde_json::from_str(meta)?;
        fields
            .as_object_mut()
            .ok_or_else(|| Error::internal("笔记文件缺少元数据"))?
            .insert("body".into(), Value::String(body.into()));
        Ok(serde_json::from_value(fields)?)
    }

    /// 只回收本程序命名的文件。持有写锁时调用，防止仍在读旧版本的请求遇到文件消失。
    pub fn sweep(&self, db: &Connection) -> Result<()> {
        let live:HashSet<String>=db::rows(db,
            "SELECT draft_file FROM notes UNION SELECT published_file FROM notes WHERE published_file IS NOT NULL UNION SELECT file FROM media",
            [],|r|Ok(r.get(0)?))?.into_iter().collect();
        for key in &live {
            if !managed_key(key) || !self.root.join(key).is_file() {
                return Err(Error::internal(format!("索引引用的内容文件缺失：{key}")));
            }
        }
        for dir in FOLDERS {
            for entry in fs::read_dir(self.root.join(dir))? {
                let entry = entry?;
                let key = format!("{dir}/{}", entry.file_name().to_string_lossy());
                let temporary = entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".pending-content-");
                if (temporary || (managed_key(&key) && !live.contains(&key)))
                    && entry.file_type()?.is_file()
                {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        Ok(())
    }
}

fn managed_key(key: &str) -> bool {
    let Some((dir, name)) = key.rsplit_once('/') else {
        return false;
    };
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let hash = match dir {
        "images" if matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif") => stem,
        "articles/drafts" | "articles/published" if ext == "md" => {
            let Some((label, hash)) = stem.rsplit_once("--") else {
                return false;
            };
            if label.is_empty()
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return false;
            }
            hash
        }
        _ => return false,
    };
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn public_index(note: &Draft) -> Value {
    json!({"title":note.title,"summary":note.summary,"series":note.series,"tags":note.tags})
}
