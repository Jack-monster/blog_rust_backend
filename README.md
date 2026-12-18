# 博客 Rust 后端

Axum 提供前端 V1 接口，文章以 Markdown 文件保存，上传图片以原格式保存。SQLite 管理文件索引、发布状态、站点资料、会话、操作记录和访客统计。后端接口前缀为 `/api/v1`。实现依据是相邻 Blog-content 归档中「重构方案文档归档」下的《博客产品规划方案》和《前端 V1 接口契约与验收》。

## 本地运行

在项目根目录使用 Rust stable 构建。SQLite 随依赖编译。以下启动命令适用于 zsh，密码输入时隐藏。

```zsh
read -rs 'BLOG_ADMIN_PASSWORD?站长密码 > '
export BLOG_ADMIN_PASSWORD
cargo run --locked
```

默认 API 地址为 `http://127.0.0.1:4318/api/v1`。前端通过 `http://127.0.0.1:4175/workspace/` 登录，通过 `/notebook/?note=<slug>` 阅读新笔记。开发时前后端使用同一主机名，以便浏览器携带 Cookie。可用以下命令验证服务。

```sh
curl -fsS http://127.0.0.1:4318/api/v1/public/site
cargo test --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
```

当前本机的迁移预览入口为 `http://127.0.0.1:4176/workspace/`，本地站长密码保存在仅当前账户可读写的 `data/local-admin-password`。需要重新启动这一套联调环境时，在两个终端分别执行以下命令。

```zsh
IFS= read -r BLOG_ADMIN_PASSWORD < data/local-admin-password
export BLOG_ADMIN_PASSWORD
export BLOG_ORIGINS=http://127.0.0.1:4175,http://localhost:4175,http://127.0.0.1:4176
export BLOG_STATIC_ROOT=data/cutover-dist
cargo run --locked
```

```sh
python3 -m http.server 4176 --bind 127.0.0.1 --directory data/cutover-dist
```

第一次启动会创建数据库并载入真实的个人资料、项目、经历和技术栈。当前本机已迁移 33 篇历史笔记和 7 张正文图片。新环境可按下面的迁移步骤从源站复现，运行数据放在 Git 忽略的 `data/` 中。

| 环境变量 | 作用 |
| --- | --- |
| `BLOG_ADMIN_PASSWORD` | 必填，当前站长密码。经环境注入，数据库仅保存随机会话凭据的摘要。 |
| `BLOG_BIND` | 默认 `127.0.0.1:4318`。 |
| `BLOG_DB` | 默认 `data/blog.sqlite3`。启动时自动迁移数据库结构。 |
| `BLOG_ORIGINS` | 逗号分隔的完整前端 Origin。默认允许 127.0.0.1 和 localhost 的 HTTP 4175 端口。使用其他前端端口时填写实际 Origin。 |
| `BLOG_MEDIA_BASE` | 浏览器访问图片的地址。默认使用后端监听地址加 `/api/v1/media`。前端用 localhost 开发时填 `http://localhost:4318/api/v1/media`，同源部署时填 `/api/v1/media`。 |
| `BLOG_COOKIE_SECURE` | 允许 HTTPS 来源时自动开启，HTTP 本地联调默认关闭。 |
| `BLOG_STATIC_ROOT` | 可选。指向前端静态资源根目录，发布时可检查形如 `/images/photo.png` 的图片确实存在。 |
| `BLOG_TRUSTED_PROXY` | 可选。仅当 TCP 对端 IP 与此值一致时，读取网关覆盖写入的 `X-Real-IP` 用于限速。 |

## 文章与图片的存放位置

内容目录和数据库相邻。默认数据库为 `data/blog.sqlite3`，对应的布局如下。

```text
data/blog.sqlite3.files/
├── articles/drafts/       草稿 Markdown
├── articles/published/    已发布的 Markdown 快照
└── images/                PNG、JPEG、WebP、GIF、AVIF 原文件
```

每份 Markdown 包含标题、slug、摘要、系列、标签、日期和完整正文。文件名里的 SHA-256 标识文件版本。SQLite 中的文件路径指向当前版本，公开摘要单独建索引供列表页使用。工作台先将新文件落盘，再提交索引。旧版数据库首次启动时会自动导出两种笔记版本和图片，逐份回读核对后清除原正文字段和图片 BLOB，并回收数据库空间。

内容目录应位于 Web 静态根目录之外，公开详情和媒体请求由后端检查可见性。备份可使用工作台的完整 JSON 导出。做文件级备份时，停服后一起复制 SQLite 数据库及伴随的 WAL 文件（如有）和同名的 `.files/` 目录。

## 发布与统计

- 工作台保存草稿时只更新编辑版本。发布事务同时替换公开快照、记录图片引用和操作日志。再次发布保留首次公开日期和永久地址。下线、回收站和恢复检查客户端提交的原状态。
- 新笔记使用前端生成的 UUID。导入文章保留原始永久路由，编辑器内使用 `legacy-原地址尾段` 作为 slug，兼容前端的旧地址重名检查。动态阅读器与旧地址的反馈归到同一篇笔记。
- 单个上传文件限 1 MiB。服务端检查文件名、扩展名和图片内容。Markdown 相对图片按前端约定匹配解码后的文件名。已上传图片只有在公开快照引用、设为公开头像、作为项目封面或由站长登录访问时才可读取。HTTP(S) 外链图片由原站提供，服务器仅校验地址格式。
- 管理员会话有效期 12 小时。所有写接口校验 Origin，成功及错误响应均使用私有缓存策略。管理员和匿名访客分别使用 HttpOnly Cookie。
- 同一匿名访客、同一笔记在 30 分钟内记一次阅读。点赞采用显式布尔值和唯一键。预取、已知机器人和站长登录态访问排除在反馈统计之外。默认每个 IP 在 5 分钟内最多尝试登录 8 次，每分钟最多提交 90 次反馈。
- 近期热门按滚动 30 天有效阅读量、仍有效的近期点赞数、首次公开时间及永久地址依次排序。没有记录时返回空榜。北京时间日趋势来自实际阅读事件。清除匿名 Cookie 或更换浏览器会生成新的访客身份。

产品规划中另有三个操作可供前端接入。管理写入同样返回工作台，首页点击上报返回当前笔记的访客统计。

| 方法和路径（相对 API 前缀） | 请求或结果 |
| --- | --- |
| `PUT /admin/featured` | `{"paths":["/notebook/?note=rust"]}`，按给定顺序设置首页精选。 |
| `DELETE /admin/notes/:id` | `{"confirmSlug":"rust"}`，仅允许核对地址后彻底删除回收站记录，同时清理关联统计与项目笔记链接。 |
| `POST /public/home-clicks` | `{"path":"/notebook/?note=rust"}`，每个访客每篇 30 分钟内去重。单篇管理指标的 `homeClicks` 给出累计值。迁移构建会在成功从首页导航到正文后上报。 |

## 工作台项目与站点资料

接口契约见 [workspace-projects-profile.md](../Blog/contracts/workspace-projects-profile.md)。升级前请同时备份数据库和对应的 `.files/` 目录。首次启动升级至 SQLite 版本 5，在站点 JSON 中为旧项目补齐永久 slug。恢复旧版 JSON 备份时也会补齐缺失标识。新版导出保留项目标识、封面地址和媒体文件，恢复时应使用原有的 `BLOG_MEDIA_BASE`。

| 方法和路径（相对 API 前缀） | 写入规则 |
| --- | --- |
| `POST /admin/projects` | 提交 `{project, position}`，由服务端分配 slug，允许插入到末尾。 |
| `PUT /admin/projects/{index}` | 使用原序号和 slug 校验项目，完整替换后移到 position。省略 coverUrl 恢复默认封面。 |
| `PUT /admin/timeline` | 提交 `{timeline: [...]}`，可通过 projectSlug 关联项目。 |
| `PUT /admin/stack-groups` | 提交 `{stackGroups: [...]}`，分组名不可重复，组内至少一项。 |

上述写入成功后返回完整工作台。两个列表按提交顺序全量替换，空数组会清空列表，缺失或 null 会被拒绝。修改个人资料不会改动这两个列表。图库删除前会检查笔记、头像和全部项目封面，仍有引用时返回 409。

## 笔记评论

公开笔记可接受访客评论。昵称可留空，显示为「匿名访客」。正文按纯文本展示，上限为 1000 个字符。相同 IP 每分钟最多提交 5 次。站长可以在工作台的「评论管理」查看、删除评论。评论只有一层。笔记下线期间仅站长可访问其评论，彻底删除笔记会同时删除评论。

| 方法和路径（相对 API 前缀） | 请求或结果 |
| --- | --- |
| `GET /public/notes/:slug/comments` | 按发表时间从新到旧分页。 |
| `POST /public/notes/:slug/comments` | 接收 `{name?, body}`，返回 HTTP 201 和新建评论。 |
| `GET /admin/comments` | 需要站长会话，同时返回笔记标题和 slug。 |
| `DELETE /admin/comments/:id` | 需要站长会话，删除后返回 HTTP 204。 |

列表每页 20 条，返回 `{items, nextCursor}`。有下一页时将游标作为 `before` 传入。评论随现有 JSON 备份导出和恢复。

## 旧站迁移与历史地址

迁移脚本使用 Node 22.18+ 和前端项目中已安装的依赖。拆分后的原始 Markdown、配图和公开清单位于同级 `../Blog-content/`。目录不同可通过 `BLOG_CONTENT_DIR` 指定。旧版合一目录仍可使用 VuePress 生成的 `docs/.vuepress/.temp/home-publications.json`。脚本按永久地址匹配 Markdown，保留原始日期、标签和系列，清理已知的重复元信息段，并收集本地正文图片。执行恢复命令后，正文与附件写入独立文件目录。旧 SVG 插图使用 macOS 的 sips 或 Linux 的 rsvg-convert 转为 PNG。

在新环境执行以下命令。恢复目标及生成文件均需使用新路径。

```sh
mkdir -p data
node scripts/import-blog.mjs ../Blog data/import.json data/legacy-locations.conf
cargo run --locked -- restore data/import.json data/migrated.sqlite3
node scripts/build-reader.mjs ../Blog data/import.json data/cutover-dist
```

设置 `BLOG_DB=data/migrated.sqlite3` 后启动后端。迁移构建在临时副本中处理旧文，输出可部署的静态目录。浏览器内的历史路由会进入动态阅读器，静态 HTML、页面模块和构建搜索索引使用迁移占位页。笔记列表的搜索使用后端摘要，VuePress 导航栏的搜索仍使用构建索引。

生产环境使用迁移构建作为新站点根目录，替换旧发布目录并按需清理旧 CDN 缓存。可以用下面的 Nginx 片段把 API 和历史直达链接交给后端。历史地址配置仅匹配导入笔记，标签、归档和项目仍由前端提供。

```nginx
location ^~ /api/v1/ {
    client_max_body_size 2m;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_pass http://127.0.0.1:4318;
}
include /实际路径/legacy-locations.conf;
```

将 `BLOG_ORIGINS` 设为站点实际 HTTPS 来源，将 `BLOG_MEDIA_BASE` 设为 `/api/v1/media`。旧文直达链接在公开时临时跳转到动态阅读器，下线后返回 404。此后工作台可独立发布、修改和下线笔记。

## 导出与恢复

在工作台操作记录页导出，或携带站长 Cookie 请求 `GET /api/v1/admin/export`。版本化 JSON 包含草稿、公开快照、图片原始字节的 Base64、站点资料、操作日志和匿名反馈。会话与密码属于运行凭据，恢复后需要重新登录。

```sh
cargo run --locked -- restore journal-backup.json data/restored.sqlite3
```

恢复命令验证版本、笔记地址、发布记录、媒体及引用关系，在临时目录校验索引与内容文件，完成后生成目标数据库和对应的 `.files/` 目录。将 `BLOG_DB` 指向恢复出的文件即可独立验证或切换服务。备份含私有草稿，应存放在站点静态目录之外。

## GitHub Actions 持续集成与发布

[Backend CI/CD](https://github.com/Jack-monster/blog_rust_backend/actions/workflows/backend.yml) 对 PR 和 main 推送执行部署脚本测试、Rust 格式检查、Clippy 和集成测试。main 通过检查后构建 x86_64 Linux musl 发布包，压缩产物保留 14 天。手动运行工作流时仅 main 可发布。发布前核对分支最新提交，同一时间仅允许一个生产部署。

服务器使用 systemd 的 `jason-blog` 服务。GitHub Actions 使用以下仓库 Secrets，部署时无需读取博客密码。

- `BLOG_HOST` 保存 SSH 主机地址。
- `BLOG_HOST_KEY` 保存已核实的主机公钥，格式为 `ssh-ed25519 公钥内容`。
- `BLOG_DEPLOY_KEY` 保存独立的 Ed25519 私钥。服务器在 root 的 authorized_keys 中为对应公钥设置 `restrict,command="/usr/bin/python3 -I /etc/jason-blog/receive.py"`。该密钥只可提交发布包，不能启动交互终端或转发端口。

[接收端](deploy/receive.py) 由管理员单独安装到上述路径，属主 root，权限 600。变更接收端后需由管理员核对并同步。工作流只替换后端程序。接收端校验 SHA-256、大小和 ELF 架构，停止服务后备份原程序与整个数据目录，再原子替换程序并启动。通过本机 Nginx HTTPS 检查后将版本写入 `/etc/jason-blog/deployed-commit`。工作流再从公网验证公开接口。

### 回滚

在 Actions 的部署日志中查找 Backup 路径。每次发布前的程序与数据保存在 `/etc/jason-blog/releases/` 下独立目录，目录名前缀是**即将部署**的提交短哈希。备份包含私有内容，需定期检查空间并保留可用恢复点。

服务器健康检查失败会尝试恢复上版程序。数据库不会自动倒退。已有版本可以兼容当前数据库时，也可用 git revert 回退变更后推送 main 重新发布。如果数据库升级不兼容，先停止服务并另存现有数据，再从同一次备份成套恢复程序和 data 目录，保留文件属主及权限，核对备份后新增的内容。启动服务后检查公开接口和工作台。

### Docker 镜像包

main 构建会用同一份静态二进制生成非 root 的 Linux amd64 镜像。流水线先运行容器验证公开接口，再上传 `docker-amd64-<提交哈希>` 产物。镜像只包含程序和空数据目录，保留 14 天。下载并解压 Actions 产物后，在设置好 `BLOG_ADMIN_PASSWORD` 的终端执行以下命令。将 `COMMIT` 设置为该次构建的完整提交哈希。

```sh
docker load -i blog-backend-image.tar.gz
docker run -d --name blog-preview -p 127.0.0.1:14318:4318 \
  -e BLOG_ADMIN_PASSWORD -v blog-preview-data:/data "blog-backend:$COMMIT"
curl -fsS http://127.0.0.1:14318/api/v1/public/site
```

容器进程使用 UID 和 GID 10001。使用主机目录时确保该账户可写。生产部署仍由 systemd 运行同一版本的程序。
