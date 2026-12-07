// 从首页源码里取出「身份怎么保住」那半段 shell，逐字喂给 bash 跑。
// 首页那份命令是给人贴的，测试里再抄一遍就成了第二份实现——改首页、测旧行为，
// 测试还绿着，正是最没用的假绿。所以这里直接按锚点切出真实数组，求值后原样执行。
// 用法：node home_identity_segment.js <输出文件> [中心地址]
// 只取 const shIdentityLines = ... 到它第一个顶层右花括号之间：中间任何一点改动都会
// 在这里报错（找不到锚点就非零退出），不会悄悄测到旧代码。
const fs = require('fs')
const path = require('path')

const SRC = path.join(
  __dirname,
  '..',
  '..',
  '..',
  'new-api/web/src/features/home/components/sections/stub.tsx'
)
const BEGIN = 'const shIdentityLines ='
const END = '\n}\n'

const src = fs.readFileSync(SRC, 'utf8')
const i = src.indexOf(BEGIN)
if (i < 0) {
  console.error(`anchor not found in ${SRC}: ${BEGIN}`)
  process.exit(2)
}
const j = src.indexOf(END, i)
if (j < 0) {
  console.error(`end of the shIdentityLines body not found in ${SRC}`)
  process.exit(2)
}
// 首页是 TS，这段里只有参数类型标注要去掉；出现别的 TS 语法就在这里报错，不会悄悄跑旧逻辑
const body = src
  .slice(i, j + END.length)
  .replace(/: (string|boolean|number)\b/g, '')
const center =
  process.argv[3] === undefined
    ? 'wss://one-api.example.com/satnet/tunnel'
    : process.argv[3]
const fn = new Function(
  'center',
  `${body}\nreturn shIdentityLines(center)`
)
const lines = fn(center)
if (!Array.isArray(lines) || lines.length < 10) {
  console.error('shIdentityLines did not return a command list')
  process.exit(2)
}
const out = process.argv[2]
if (!out) {
  console.error('usage: node home_identity_segment.js <output file> [center url]')
  process.exit(2)
}
fs.writeFileSync(out, lines.join('\n') + '\n')
