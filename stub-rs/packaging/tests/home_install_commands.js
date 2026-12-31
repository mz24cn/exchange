// 把首页源码里的安装命令原样取出来：要么 dump 给人 grep，要么代入占位符后交给 bash 逐字跑。
//
//   node home_install_commands.js --dump <out.sh> --platform linux
//   node home_install_commands.js --run  <out.sh> --platform linux [--engine]
//                                      [--version V] [--base B] [--setup-key K2] [--key K]
//
// 为什么要在 stub-rs 这边去解析 new-api 的前端源码：首页那几行命令是给人复制粘贴的，
// 测试里再手抄一份就成了第二份实现——改了首页、测试还在测旧命令，绿得最没用的那种。
// 上次首页退回「四步」时，页面里的身份判断段被删掉，旧锚点 const shIdentityLines 当场找不到，
// 就是这个仓库里的测试先喊出来的。所以现在只按锚点切出真数组、求值后原样执行。
//
// --engine：把页面注释里那行「可追加的引擎参数」取消注释，接到安装命令尾巴上。
// 这样首页注释里写的 --engine-base / --api-key（Windows 是 -EngineBase / -ApiKey）一改成
// 安装器不认的名字，这里就红，而不是等人装到一半才发现。
'use strict'
const fs = require('fs')
const path = require('path')

const WEB = path.join(__dirname, '..', '..', '..', 'new-api', 'web', 'src', 'features', 'home')
const STUB_TSX = path.join(WEB, 'components', 'sections', 'stub.tsx')
const RELEASE_TS = path.join(WEB, 'lib', 'stub-release.ts')

// 切一个顶层声明：从锚点起「到结尾标记为止」。锚点找不到就非 0 退出，绝不退回去测一段旧代码。
//
// 结尾标记必须跟着声明的写法走：`(v, base) => { return [...] }` 的结尾是顶格的 `}`，
// 直接返回数组的 `(v, base) => [...]` 结尾是 `])`。上一版只认 `\n}\n`，页面把
// installCommands 改成不带 return 的写法后，这个锚点一路撞进下一个函数里，eval 到
// `export function StubIntro()` 才炸 —— 报错点离真因隔了两个函数，所以这里把
// 「按什么收尾」显式写出来，并且撞不到时报出它在找什么。
function slice(src, anchor, file, endAnchor) {
  const i = src.indexOf(anchor)
  if (i < 0) {
    console.error(`anchor not found in ${file}: ${anchor}`)
    process.exit(2)
  }
  const end = endAnchor || '\n}\n'
  const j = src.indexOf(end, i)
  if (j < 0) {
    console.error(
      `end of body after anchor not found in ${file}: ${anchor} (looking for ${JSON.stringify(end)})`
    )
    process.exit(2)
  }
  return src.slice(i, j + end.length)
}

// 只去掉类型标注；出现别的 TS 语法就让 new Function 抛出来，宁可报错也不悄悄跑旧逻辑。
function detypes(code) {
  const stripped = code
    .replace(/:\s*(string|number|boolean)\b/g, '')
    .replace(/\bas\s+[A-Z]\w*/g, '')
  if (/[<>]\s*\w+\[\]/.test(stripped) || /\binterface\b|\btype\s+\w+\s*=/.test(stripped)) {
    console.error('unexpected TypeScript syntax in the extracted block; refusing to eval it')
    process.exit(2)
  }
  return stripped
}

const tsx = fs.readFileSync(STUB_TSX, 'utf8')
const rel = fs.readFileSync(RELEASE_TS, 'utf8')
const bodyJoin = detypes(
  slice(rel, 'export function joinDownload(', RELEASE_TS).replace(/^export /, '')
)
const bodyCmds = detypes(slice(tsx, 'const installCommands =', STUB_TSX))

// joinDownload 是首页真在用的拼接函数（也单独有单测），这里连着求值，免得两边拼法走偏。
const blocks = new Function(
  `${bodyJoin}\n${bodyCmds}\nreturn installCommands`
)()

const argv = process.argv.slice(2)
const FLAGS = { engine: true } // 不带值的开关，其余都吃掉下一个参数作值
const opts = {}
for (let i = 0; i < argv.length; i++) {
  const a = argv[i]
  if (!a.startsWith('--')) {
    console.error(`unexpected argument: ${a}`)
    process.exit(2)
  }
  const key = a.slice(2)
  if (FLAGS[key]) {
    opts[key] = true
    continue
  }
  const next = argv[i + 1]
  if (next === undefined || (next.startsWith('--') && key !== 'base')) {
    console.error(`${a} needs a value`)
    process.exit(2)
  }
  opts[key] = next
  i++
}
const platform = opts.platform || 'linux'
const version = opts.version || '0.0.0-test'
const base = opts.base === undefined ? '' : opts.base
// 页面上那一处要人填的是 setup-key（中心 API 密钥）：测试里给一个明显的假 key，
// 顺手断言它不进终端输出、只落到 config 的 setup_key 那一行。
const setupKey = opts['setup-key'] || 'sk-HOMETESTSETUPKEY0000'
const engineKey = opts.key || 'sk-TESTKEY-0123456789'

let lines
if (opts['from-manifest']) {
  // 清单里的 install 块：这是 stub-rs 生成、中心分发、首页原样渲染的那份文案。
  // 占位符按前端同一套规则填（{{base}} / {{center}} / {{version}}），填完就该能跑。
  const mf = JSON.parse(fs.readFileSync(opts['from-manifest'], 'utf8'))
  const raw = (mf.install || {})[platform]
  if (!raw || !Array.isArray(raw.lines) || raw.lines.length === 0) {
    console.error(`清单 ${opts['from-manifest']} 里没有 ${platform} 的 install 块`)
    process.exit(2)
  }
  // 代入规则必须和前端 parseStubInstall 一字不差：那边把 base / center 的**尾斜杠去掉**
  // 再填（{{base}}/<文件名> 里那个斜杠是文案自带的）。这个 harness 以前照抄了占位符、
  // 漏了去斜杠，于是它生成的脚本里是 .../satnet-stub-dist//stubd-... —— 页面不是这样。
  // 下载照样通（Go 的 FileServer 归一化重复斜杠），所以这条错只会以「测试跑的 URL
  // 和用户抄到的 URL 不是同一个」的形式暴露，2026-12-31 查另一件事时撞见。
  const rstrip = (v) => String(v || '').replace(/\/+$/, '')
  const vals = {
    base: rstrip(mf.download_base),
    center: rstrip(mf.default_center_url),
    version: mf.version || '',
  }
  lines = raw.lines
    .map((l) =>
      String(l)
        .split('{{base}}').join(vals.base)
        .split('{{center}}').join(vals.center)
        .split('{{version}}').join(vals.version)
    )
    .filter((l) => l.trim() !== '')
} else {
  const found = blocks(version, base).find((b) => b.id === platform)
  if (!found) {
    console.error(`no install block for platform '${platform}' on the homepage`)
    process.exit(2)
  }
  lines = found.lines.slice()
}
if (opts.dump) {
  fs.writeFileSync(opts.dump, lines.join('\n') + '\n')
  process.exit(0)
}
if (!opts.run) {
  console.error('usage: --dump <out> --platform p | --run <out.sh> [--platform p] [--engine] [--from-manifest f]')
  process.exit(2)
}

// 引擎参数：页面把它写在注释里（默认那条命令要保持短）。取注释里真正带 flag 的那几行，
// 去掉 '# ' 再接到安装命令后面。
let engineFlags = []
if (opts.engine) {
  engineFlags = lines
    .filter((l) => /^\s*#\s+(-{1,2})(engine-base|api-key|EngineBase|ApiKey)\b/.test(l))
    .map((l) => l.replace(/^\s*#\s*/, '').trim())
  if (engineFlags.length < 1) {
    console.error('no engine flags found in the page comments; the --engine case has nothing to run')
    process.exit(2)
  }
  engineFlags = engineFlags
    .map((f) =>
      f.replace(/<your center API key>/g, setupKey).replace(/<engine key>/g, engineKey)
    )
}

const out = opts.run
if (out === true) {
  console.error('--run needs an output file')
  process.exit(2)
}
// 安装命令之后的那一行是「看日志」（journalctl / launchctl print / Get-Content），不是安装动作，
// 逐字跑会挂在 tail -f 上，所以 --run 到安装器那一行为止；--dump 里它还在，给 grep 用。
// 「这一行到底是不是在调用安装器」只能看**第一个 token**：0.1.31 起页面第一行就是
// `curl -LO .../stubd-<ver>-linux-x86_64-install.sh`，整行正则匹配会把它当成安装器调用，
// 于是 --run 只跑到 curl，真正的安装那一行根本没被执行（测试假绿）。
const INVOKE = /(install\.sh|install\.ps1|install-service\.(ps1|cmd))$/
function isInvoke(l) {
  if (/^\s*#/.test(l)) return false
  let s = l.trim()
  s = s.replace(/^(sudo|bash|sh)\s+/, '')
  s = s.replace(/^powershell(\.exe)?\b.*-File\s+/i, '')
  s = s.split(/\s+/)[0]
  // 去掉 Windows 的 `\.\` 前缀和 PowerShell 的 `&` 调用符，只留文件名
  s = s.replace(/^[.\\]+/, '').replace(/^&\s*/, '')
  return INVOKE.test(s)
}
const stop = lines.reduce((acc, l, i) => (isInvoke(l) ? i : acc), -1)
if (stop < 0) {
  console.error(`no installer invocation line found for platform '${platform}'`)
  process.exit(2)
}
lines = lines.slice(0, stop + 1)
const shell = lines
  .map((l) => {
    let s = l
      .replace(/<your center API key>/g, setupKey)
      .replace(/<engine key>/g, engineKey)
    if (opts.engine && isInvoke(s)) {
      s = s + ' ' + engineFlags.join(' ')
    }
    return s
  })
  .join('\n')
fs.writeFileSync(out, '#!/usr/bin/env bash\nset -euo pipefail\n' + shell + '\n')
