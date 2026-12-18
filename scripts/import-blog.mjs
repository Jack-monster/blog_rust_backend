// 从 VuePress 的公开清单读取文章，生成可由 Rust restore 命令校验的备份。
import fs from 'node:fs'
import path from 'node:path'
import os from 'node:os'
import { createHash, randomUUID } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { pathToFileURL } from 'node:url'

const [rootArg, output, nginxOutput] = process.argv.slice(2)
if (!rootArg || !output) throw new Error('用法：node scripts/import-blog.mjs 博客目录 输出.json [历史地址.nginx.conf]')
const root = fs.realpathSync(rootArg)
const archive = process.env.BLOG_CONTENT_DIR ?? path.resolve(root, '../Blog-content')
const split = fs.existsSync(path.join(archive, 'home-publications.json'))
const docs = split ? path.join(archive, 'docs') : path.join(root, 'docs')
const requireBlog = createRequire(path.join(root, 'package.json'))
const yaml = requireBlog('yaml')
const { homeData } = await import(pathToFileURL(path.join(root, 'docs/.vuepress/theme/data/home.ts')))
const publications = JSON.parse(fs.readFileSync(split ? path.join(archive, 'home-publications.json') : path.join(docs, '.vuepress/.temp/home-publications.json'), 'utf8'))
const { profile, projects, timeline, stackGroups, articles } = homeData
const site = { profile, projects, timeline, stackGroups, featured: articles.map(a => a.link) }

function* markdownFiles(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const file = path.join(dir, entry.name)
    if (entry.isDirectory()) yield* markdownFiles(file)
    if (entry.isFile() && file.endsWith('.md')) yield file
  }
}
const sources = new Map()
for (const section of ['blog', 'Spring AI 开发记录']) {
  for (const file of markdownFiles(path.join(docs, section))) {
    const text = fs.readFileSync(file, 'utf8').replace(/^\uFEFF/, '').replaceAll('\r\n', '\n')
    const meta = text.match(/^---[ \t]*\n([\s\S]*?)\n---[ \t]*(?:\n|$)/)
    if (!meta) continue
    const { permalink, draft, encrypt, status } = yaml.parse(meta[1])
    if (!permalink || draft || encrypt || (status && !['published','已发布'].includes(status))) continue
    if (sources.has(permalink)) throw new Error('重复的永久路由 ' + permalink)
    sources.set(permalink, { file, body: text.slice(meta[0].length).trim() })
  }
}
const media = new Map()
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'blog-import-'))
function importImage(src, file) {
  if (/^https?:\/\//i.test(src)) return src
  const rel = decodeURIComponent(src)
  const asset = fs.realpathSync(rel.startsWith('/') ? path.join(docs, '.vuepress/public', rel) : path.resolve(path.dirname(file), rel))
  if (!asset.startsWith(docs + path.sep)) throw new Error('图片位于博客目录外 ' + src)
  let name = path.basename(asset)
  let data
  if (/\.svg$/i.test(name)) {
    name = name.replace(/\.svg$/i, '.png')
    const dest = path.join(tmp, name)
    if (process.platform === 'darwin') execFileSync('sips', ['-s', 'format', 'png', asset, '--out', dest], { stdio: 'ignore' })
    else execFileSync('rsvg-convert', ['-o', dest, asset])
    data = fs.readFileSync(dest)
  } else data = fs.readFileSync(asset)
  const mime = {'.png':'image/png','.jpg':'image/jpeg','.jpeg':'image/jpeg','.gif':'image/gif','.webp':'image/webp','.avif':'image/avif'}[path.extname(name).toLowerCase()]
  if (!mime) throw new Error('不支持的附件 ' + asset)
  const encoded = data.toString('base64')
  if (media.has(name) && media.get(name).data !== encoded) {
    name = createHash('sha256').update(data).digest('hex').slice(0, 16) + '-' + name
  }
  media.set(name, {name, mime, data:encoded})
  return encodeURIComponent(name)
}
function migrated(pub) {
  const source = sources.get(pub.path)
  if (!source) throw new Error('未找到已公开笔记的 Markdown ' + pub.path)
  let body = source.body
  let summary = pub.summary
  const tags = new Set(pub.tags)
  // 旧文中实际出现过由 *** 围住的第二段元信息。
  const duplicate = body.match(/^\*\*\*\s*\n(title:[\s\S]*?)\n\*\*\*\s*\n/)
  if (duplicate && /^permalink:/m.test(duplicate[1])) {
    const tagLine = duplicate[1].match(/^tags:\s*\\?\[([^\]]*)\]/m)
    if (tagLine) for (const tag of tagLine[1].split(/[,，]/)) if (tag.trim()) tags.add(tag.trim())
    body = body.slice(duplicate[0].length).trim()
    if (/^(?:title|permalink|createTime|tags):/i.test(summary)) {
      const paragraph = body.split(/\n\s*\n/).find(s => !s.startsWith('#') && s.length >= 18) || ''
      summary = paragraph.replace(/\s+/g, ' ').slice(0, 110)
    }
  }
  // 当前旧站使用内联图片。其他未解析的本地引用在 restore 校验时会提示缺图。
  const lines = body.split('\n')
  let fence
  for (let i=0; i<lines.length; i++) {
    const marker = lines[i].match(/^ {0,3}(`{3,}|~{3,})/)
    if (marker) {
      if (!fence) fence = marker[1]
      else if (marker[1][0] === fence[0] && marker[1].length >= fence.length) fence = undefined
      continue
    }
    if (!fence) lines[i] = lines[i].replace(/(!\[[^\]]*\]\()([^\s()]+)(\))/g, (_, prefix, url, end) =>
      prefix + importImage(url, source.file) + end)
  }
  const slug = 'legacy-' + pub.path.split('/').filter(Boolean).at(-1)
  const draft = { title:pub.title, slug, summary, body:lines.join('\n'), series:pub.series, tags:[...tags].join('，'), date:pub.time.slice(0,10) }
  // 导入的编辑地址与前端对旧 /blog/:slug/ 的重名校验兼容。
  return { id:randomUUID(), draft, published:draft, previous:null, status:'published', path:pub.path,
    firstPublic:pub.time, publicUpdated:pub.updated, updated:pub.updated.length===10 ? pub.updated+'T00:00:00+08:00' : pub.updated+'+08:00' }
}
try {
  const notes = publications.map(migrated)
  const backup = { version:1, exportedAt:new Date().toISOString(), site, notes, media:[...media.values()], log:[], reads:[], likes:[] }
  const locations = notes.flatMap(({path:p}) => {
    if (!/^\/(?:blog|SpringAI)\/[a-z0-9-]+\/$/.test(p)) throw new Error('历史地址无效 ' + p)
    return [p, p.slice(0,-1), p+'index.html'].map(route =>
      'location = '+route+' { proxy_pass http://127.0.0.1:4318; }')
  })
  fs.writeFileSync(output,JSON.stringify(backup),{ flag:'wx', mode:0o600 })
  if (nginxOutput) fs.writeFileSync(nginxOutput,locations.join('\n')+'\n',{ flag:'wx' })
  console.log('已导出 '+notes.length+' 篇公开笔记、'+media.size+' 张图片及站点资料。')
} finally {
  fs.rmSync(tmp,{recursive:true,force:true})
}
