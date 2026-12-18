// 在隔离目录构建迁移后的 VuePress 站点，避免静态 HTML、搜索索引或懒加载模块残留旧正文。
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { createRequire } from 'node:module'
import { execFileSync } from 'node:child_process'

const [rootArg, source, outputArg] = process.argv.slice(2)
if (!rootArg || !source || !outputArg) throw new Error('用法：node scripts/build-reader.mjs 博客目录 初次导入.json 新输出目录')
const root = fs.realpathSync(rootArg)
const output = path.resolve(outputArg)
if (fs.existsSync(output)) throw new Error('请指定新的静态站输出目录')
const backup = JSON.parse(fs.readFileSync(source, 'utf8'))
const routes = new Map(backup.notes.filter(n => /^\/(blog|SpringAI)\//.test(n.path)).map(n => [n.path, n.draft.slug]))
const seen = new Set()
const workspace = fs.mkdtempSync(path.join(os.tmpdir(), 'blog-reader-'))
const docs = path.join(workspace, 'docs')
const theme = path.join(docs, '.vuepress')
const yaml = createRequire(path.join(root, 'package.json'))('yaml')

function replaceArticles(dir) {
  for (const entry of fs.readdirSync(dir, {withFileTypes:true})) {
    const file = path.join(dir, entry.name)
    if (entry.isDirectory()) replaceArticles(file)
    if (!entry.isFile() || !entry.name.endsWith('.md')) continue
    const front = fs.readFileSync(file, 'utf8').match(/^\uFEFF?---\s*\r?\n([\s\S]*?)\r?\n---/)
    if (!front) continue
    const {permalink} = yaml.parse(front[1])
    if (!routes.has(permalink)) continue
    const metadata = yaml.stringify({title:'笔记',permalink,search:false,article:false})
    fs.writeFileSync(file, '---\n'+metadata+'---\n[阅读笔记](/notebook/?note='+encodeURIComponent(routes.get(permalink))+')\n')
    seen.add(permalink)
  }
}

try {
  fs.copyFileSync(path.join(root,'package.json'),path.join(workspace,'package.json'))
  fs.symlinkSync(path.join(root,'node_modules'),path.join(workspace,'node_modules'),'dir')
  fs.cpSync(path.join(root,'docs'),docs,{recursive:true,filter:src =>
    !['.temp','.cache','dist','.obsidian'].includes(path.basename(src))})
  const manifest = path.join(theme, 'theme/data/legacyNoteRoutes.json')
  if (fs.existsSync(manifest)) {
    const archivedDocs = path.join(process.env.BLOG_CONTENT_DIR ?? path.resolve(root, '../Blog-content'), 'docs')
    // 发行构建保留仍属于静态页面的项目文档、演示和 Spring AI 专栏入口。
    for (const section of ['projects/laf', 'demo', 'Spring AI 开发记录']) {
      const sourceDir = path.join(archivedDocs, section)
      if (!fs.existsSync(sourceDir)) continue
      fs.cpSync(sourceDir, path.join(docs, section), { recursive: true, filter: src => !path.basename(src).startsWith('.') })
    }
    const spring = path.join(docs, 'Spring AI 开发记录')
    if (fs.existsSync(spring)) replaceArticles(spring)
    fs.writeFileSync(manifest, JSON.stringify(Object.fromEntries(routes)))
  } else {
    for (const section of ['blog','Spring AI 开发记录']) replaceArticles(path.join(docs,section))
    if (seen.size !== routes.size) throw new Error('导入清单和博客源文件不一致，请重新核对历史地址')
    fs.renameSync(path.join(theme,'client.ts'),path.join(theme,'client-original.ts'))
    fs.writeFileSync(path.join(theme,'client.ts'), `import original from './client-original'
import { defineClientConfig } from 'vuepress/client'
import { api, json } from './theme/data/api'
const routes = new Map<string,string>(${JSON.stringify([...routes])})
export default defineClientConfig({
  ...original,
  async enhance(context) {
    await original.enhance?.(context)
    context.router.afterEach((to, from, failure) => {
      if (failure || typeof window === 'undefined' || !from.matched.length || from.path !== '/' ||
          to.path !== '/notebook/' || typeof to.query.note !== 'string') return
      const legacy = [...routes].find(([,slug]) => slug === to.query.note)
      const path = legacy?.[0] ?? '/notebook/?note=' + encodeURIComponent(to.query.note)
      void api('/public/home-clicks', json('POST', {path})).catch(() => {})
    })
    context.router.beforeEach(to => {
      const path = to.path.replace(/\\/index\\.html$/, '/').replace(/\\/?$/, '/')
      const slug = routes.get(path)
      if (slug) return {path:'/notebook/', query:{note:slug}, hash:to.hash, replace:true}
    })
  }
})
`)
  }
  execFileSync(path.join(root,'node_modules/.bin/vuepress'), ['build','docs','--clean-temp','--clean-cache'], {cwd:workspace,stdio:'inherit'})
  fs.mkdirSync(path.dirname(output),{recursive:true})
  fs.cpSync(path.join(theme,'dist'),output,{recursive:true,errorOnExist:true,force:false})
  console.log('已生成静态站 '+output+'，共接管 '+routes.size+' 个历史地址。')
} finally {
  fs.rmSync(workspace,{recursive:true,force:true})
}
