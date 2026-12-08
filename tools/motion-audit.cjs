/**
 * 给追加层 CSS（linger-motion.css / linger-panel.css）当离线闸。
 *
 * 前端是预构建的混淆产物，追加样式表是唯一能改表现的地方，于是有三种**不报错、
 * 只是静默不生效**的写法，肉眼在界面上分辨不出来：
 *
 *   1. 类名拼错     —— 规则永不命中。看起来和「特指度不够」一模一样。
 *   2. 特指度不够   —— 主样式是 `.foo[data-v-xxx]` (0,2,0)，单类 (0,1,0) 压不过，
 *                      规则命中了但被覆盖。看起来和「拼错了」一模一样。
 *   3. 踩性能红线   —— 见 perf-override.css 那份审计：重绘型常驻动画让空闲态
 *                      WebView2 吃 15% CPU、GPU 21%。界面照样好看，只是机器在烧。
 *
 * 这三条都不需要打包、不需要真机就能查，所以查在这里。
 *
 * 跑法：`node tools/motion-audit.cjs [要查的.css ...]`（默认查 linger-motion.css）
 *
 * **它证明不了什么**：类名在包里 ≠ 那个元素在当前版本真的渲染得出来（条件分支、
 * 已被 display:none 藏掉的模块都可能）。也证明不了动效好不好看。那些归真机。
 */
const fs = require('fs')
const path = require('path')

const ROOT = path.join(__dirname, '..')
const ASSETS = path.join(ROOT, 'frontend', 'assets')
const BASE_CSS = 'style-dvEcO-n1.css'

// perf-override.css 判定为「重绘型」的那批属性：动起来每帧都要重新光栅化。
const REPAINT_PROPS = [
  'box-shadow',
  'filter',
  'backdrop-filter',
  'background-position',
  'background-image',
  'text-shadow',
  'width',
  'height',
  'top',
  'left',
  'right',
  'bottom',
  'margin',
  'padding'
]

// -- CSS 解析 ----------------------------------------------------------------

/**
 * 按大括号深度切规则，顺带记住每条规则外层的 at-rule 是什么。
 * 用不着完整的 CSS 解析器，但必须认得 @media / @keyframes 的嵌套——
 * 正则版会把 `@keyframes x{from{…}}` 里的 `from` 当成选择器，
 * 于是关键帧里的 box-shadow 就漏检了。
 */
function parseRules(css) {
  const rules = []
  const stack = []
  let buf = ''
  for (let i = 0; i < css.length; i++) {
    const ch = css[i]
    if (ch === '{') {
      const head = buf.trim()
      buf = ''
      stack.push(head)
    } else if (ch === '}') {
      const head = stack.pop() || ''
      const body = buf.trim()
      buf = ''
      // 有 body 才是规则；否则是 @media 这种只包别的规则的壳。
      if (body && !head.startsWith('@')) {
        rules.push({ selector: head, body, at: stack.filter((s) => s.startsWith('@')) })
      }
    } else {
      buf += ch
    }
  }
  return rules
}

/** 注释里写什么都不算数，先剥掉，免得注释中的类名被当成用过的。 */
const strip = (css) => css.replace(/\/\*[\s\S]*?\*\//g, '')

function declarations(body) {
  const out = []
  for (const part of body.split(';')) {
    const idx = part.indexOf(':')
    if (idx < 0) continue
    const value = part.slice(idx + 1).trim()
    out.push([part.slice(0, idx).trim().toLowerCase(), value, /!important\s*$/.test(value)])
  }
  return out
}

/** 类选择器里的名字。`.a.b:hover .c` → [a, b, c] */
function classesOf(selector) {
  return (selector.match(/\.-?[_a-zA-Z][\w-]*/g) || []).map((s) => s.slice(1))
}

/** 伪类名。`:hover:not(:disabled)` → [hover, not, disabled] */
function pseudosOf(selector) {
  return (selector.match(/:{1,2}[\w-]+/g) || []).map((s) => s.replace(/^:+/, ''))
}

const subsetOf = (a, b) => [...a].every((x) => b.has(x))

/**
 * 特指度 (id, class, type)。够用就行：伪元素算 type，:not()/:is() 算里面的，
 * [attr] 与伪类算 class —— 这正是 `.foo[data-v-xxx]` 能压过 `.foo` 的原因。
 */
function specificity(selector) {
  let s = selector.replace(/::[\w-]+/g, ' \u0000T\u0000 ')
  s = s.replace(/:(?:not|is|where|has)\(([^)]*)\)/g, (m, inner) =>
    m.startsWith(':where') ? ' ' : ' ' + inner + ' '
  )
  const ids = (s.match(/#[\w-]+/g) || []).length
  const classes =
    (s.match(/\.-?[_a-zA-Z][\w-]*/g) || []).length +
    (s.match(/\[[^\]]*\]/g) || []).length +
    (s.match(/:[\w-]+/g) || []).length
  // 数元素名之前必须先把伪元素占位、伪类、类/id/属性块统统抹掉，否则 `:hover` 的
  // "hover" 会被当成一个元素名混进第三档——那会让对手看起来比实际更强。
  const rest = s
    .replace(/\u0000T\u0000/g, ' ')
    .replace(/:[\w-]+/g, ' ')
    .replace(/[.#[][^\s>+~]*/g, ' ')
  const types =
    (s.match(/\u0000T\u0000/g) || []).length + (rest.match(/\b[a-zA-Z][\w-]*\b/g) || []).length
  return [ids, classes, types]
}

const cmpSpec = (a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2]
const fmtSpec = (s) => `(${s.join(',')})`

/** 逗号拆选择器组，但别拆到 :not(a,b) 的括号里去。 */
function splitList(selectorList) {
  const out = []
  let depth = 0
  let buf = ''
  for (const ch of selectorList) {
    if (ch === '(') depth++
    else if (ch === ')') depth--
    if (ch === ',' && depth === 0) {
      out.push(buf.trim())
      buf = ''
    } else buf += ch
  }
  if (buf.trim()) out.push(buf.trim())
  return out
}

/**
 * 把一条选择器拆成「作用的那个元素」与「它要求的祖先」。
 * 最后一个复合选择器才是规则真正作用的对象，前面那些都是上下文条件。
 */
function analyze(selector) {
  const parts = selector.split(/\s*[\s>+~]\s*/).filter(Boolean)
  const subject = parts.pop() || ''
  return {
    selector,
    spec: specificity(selector),
    subject: new Set(classesOf(subject)),
    ancestors: new Set(classesOf(parts.join(' '))),
    pseudos: new Set(pseudosOf(selector))
  }
}

/**
 * 对手规则是否**必定**也命中我命中的那些元素。
 *
 * 要求它的作用对象、祖先条件、状态条件全是我的子集：这样凡是我能命中的元素，
 * 它一定也命中，特指度更高就是实打实压过我。反过来，它若要求一个我没要求的
 * 祖先（`.linger-ui-titlebar__network .base-select__trigger` 之于
 * `.linger-app-mode__select .base-select__trigger`），那两条根本落不到同一个
 * 元素上，报出来只是噪音——那种归 WARN。
 */
function alwaysBeats(rival, mine) {
  return (
    subsetOf(rival.subject, mine.subject) &&
    subsetOf(rival.ancestors, new Set([...mine.ancestors, ...mine.subject])) &&
    subsetOf(rival.pseudos, statesImpliedBy(mine.pseudos))
  )
}

/**
 * 有些状态是**同时成立**的，比较时必须一起算，否则会把真冲突降级成「换个上下文
 * 才可能」的提醒放过去：
 *
 * - 鼠标按下的那一刻，指针必然还悬在元素上 → `:active` 蕴含 `:hover`。这一条最容易
 *   翻车：既有的 `.foo[data-v]:hover{transform:…}` 是 (0,3,0)，新写的 `.foo:active`
 *   只有 (0,2,0)，按下去的反馈**一次也不会出现**——而单看选择器完全看不出来。
 * - `:focus-visible` 成立时 `:focus` 一定也成立，焦点环同理会被既有的 `:focus` 压掉。
 */
function statesImpliedBy(pseudos) {
  const out = new Set(pseudos)
  if (out.has('active')) out.add('hover')
  if (out.has('focus-visible')) out.add('focus')
  return out
}

// -- 包里到底有哪些类名 -------------------------------------------------------

function knownClasses() {
  const known = new Set()
  const files = fs.readdirSync(ASSETS)

  // 1. 主样式表里的类选择器。
  for (const f of files) {
    if (!f.endsWith('.css') || f.startsWith('linger-')) continue
    for (const c of classesOf(strip(fs.readFileSync(path.join(ASSETS, f), 'utf8')))) known.add(c)
  }

  // 2. JS 里的字符串字面量。类名以 `class: "a b"` 的形式落在渲染函数里，
  //    所以按空白拆开每一个字面量，取其中长得像类名的 token。宁滥勿缺：
  //    这个集合只用来判「这个名字压根不存在」，多收几个无害的词不影响结论。
  const LITERAL = /"((?:[^"\\\n]|\\.)*)"|'((?:[^'\\\n]|\\.)*)'|`([^`\\$]*)`/g
  const TOKEN = /^-?[_a-zA-Z][\w-]*$/
  for (const f of files) {
    if (!f.endsWith('.js')) continue
    const src = fs.readFileSync(path.join(ASSETS, f), 'utf8')
    let m
    while ((m = LITERAL.exec(src))) {
      const lit = m[1] ?? m[2] ?? m[3] ?? ''
      if (!lit || lit.length > 400) continue
      for (const tok of lit.split(/\s+/)) if (TOKEN.test(tok)) known.add(tok)
    }
  }
  return known
}

// -- 主流程 ------------------------------------------------------------------

const targets = process.argv.slice(2)
if (!targets.length) targets.push(path.join(ASSETS, 'linger-motion.css'))

const known = knownClasses()
const baseRules = parseRules(strip(fs.readFileSync(path.join(ASSETS, BASE_CSS), 'utf8')))

/** 类 → 主样式里以它为作用对象的规则（供特指度对比）。 */
const baseByClass = new Map()
for (const r of baseRules) {
  if (r.at.some((a) => a.startsWith('@keyframes'))) continue
  const decls = declarations(r.body)
  for (const one of splitList(r.selector)) {
    const a = analyze(one)
    a.props = new Map(decls.map(([p, , imp]) => [p, imp]))
    a.values = new Map(decls.map(([p, v, imp]) => [p, { v, imp }]))
    for (const c of a.subject) {
      if (!baseByClass.has(c)) baseByClass.set(c, [])
      baseByClass.get(c).push(a)
    }
  }
}

/**
 * 动效层允许出现的属性。这道闸守的是**职责边界**：linger-motion.css 只准描述
 * 「怎么动」，不准描述「长什么样」——一旦它开始设 padding / color / display，
 * 静止态的观感就被两个文件同时决定了，以后查一处样式得翻两个地方。布局与配色
 * 归 linger-panel.css。
 *
 * 顺带也就证明了「加动效不改静止态」：白名单里除了 transform / outline，其余
 * 属性在没有交互、没有动画播放时都不产生任何可见差别。
 */
const MOTION_PROPS = new Set([
  'transition',
  'transition-property',
  'transition-duration',
  'transition-timing-function',
  'transition-delay',
  'animation',
  'animation-name',
  'animation-duration',
  'animation-timing-function',
  'animation-delay',
  'animation-fill-mode',
  'animation-iteration-count',
  'transform',
  'transform-origin',
  'will-change',
  'outline',
  'outline-offset',
  'outline-color',
  'outline-width',
  'outline-style'
])

/** 只有动效层受这道闸约束；linger-panel.css 的职责本来就是布局与配色。 */
const SCOPED_FILES = new Set(['linger-motion.css'])

/** 形状层同样受一道职责边界闸，但白名单不同：它只准改「看起来怎么样」，
 * 不准碰任何布局/命中/可见性属性——那些一碰就可能改变现有功能。
 * 见 linger-shape.css 顶部第 1 条约束。 */
const SHAPE_FILES = new Set(['linger-shape.css'])

/** 形状层允许出现的属性。刻意**不含** border-width（改宽度会让盒子尺寸跳），
 * 也不含 display/position/overflow/width/height/margin/padding/flex/grid/
 * z-index/pointer-events/visibility——那些属于布局，不归形状层。 */
const SHAPE_PROPS = new Set([
  'border-radius',
  'border-top-left-radius',
  'border-top-right-radius',
  'border-bottom-left-radius',
  'border-bottom-right-radius',
  'border-color',
  'border-top-color',
  'border-right-color',
  'border-bottom-color',
  'border-left-color',
  'background',
  'background-color',
  'box-shadow',
  'color',
  'outline',
  'outline-offset',
  'outline-color',
  'outline-width',
  'outline-style'
])

/** 命中区（Step I1）必须在伪元素上撑出一块透明覆盖层，这几个属性只在 `::after` /
 * `::before` 选择器里放行；真实元素上出现它们仍然 FAIL。 */
const SHAPE_PSEUDO_PROPS = new Set([
  'content',
  'position',
  'inset',
  'top',
  'right',
  'bottom',
  'left',
  'pointer-events'
])

/**
 * 「末帧被保留的动画」会盖掉元素自己的隐藏态——这一条是被真机上一层永久蒙层教会的。
 *
 * `.drawer-overlay` 的基础样式是 `opacity: 0`，靠加状态类切到 1 来显示。给它挂上
 * `animation: linger-fade … both` 之后，`both` 保留末帧的 `opacity: 1`，而**动画的
 * 保留值在层叠里压过普通声明**（只有 `!important` 压得过动画）。于是那层
 * `background:#0006` + `backdrop-filter:blur(2px)` 被永久点亮，糊在整个界面上。
 *
 * `transform` 同理：末帧写 `transform: none` 会把元素自己用来定位的 translate 抹掉。
 *
 * 这一条**与特指度无关**——动画是更高的层叠来源，类名写几遍都没用，所以第 4 道闸
 * 看不见它。
 */
const HIDING_VALUE = {
  opacity: (v) => parseFloat(v) === 0,
  visibility: (v) => /^hidden\b/.test(v),
  transform: (v) => !/^none\b/.test(v)
}

const problems = { unknown: [], redline: [], weak: [], maybe: [], scope: [], fill: [], shape: [], sendBusyPos: [] }
let checkedRules = 0
let checkedClasses = 0

for (const target of targets) {
  const abs = path.resolve(target)
  const css = strip(fs.readFileSync(abs, 'utf8'))
  const name = path.basename(abs)
  const rules = parseRules(css)

  // 本文件自己定义的类（如 .linger-xxx）也算已知：新造的控件不该被判为拼错。
  const selfDefined = new Set()
  for (const r of rules) for (const c of classesOf(r.selector)) selfDefined.add(c)

  const keyframeNames = new Set(
    (css.match(/@keyframes\s+([\w-]+)/g) || []).map((s) => s.split(/\s+/)[1])
  )

  /** 关键帧名 → 末帧（`to` / `100%`）里设了哪些属性。闸 5 要用。 */
  const finalFrame = new Map()
  for (const r of rules) {
    const at = r.at.find((a) => a.startsWith('@keyframes'))
    if (!at || !/^(to|100%)$/.test(r.selector.trim())) continue
    finalFrame.set(at.split(/\s+/)[1], new Set(declarations(r.body).map(([p]) => p)))
  }

  for (const rule of rules) {
    checkedRules++
    const inKeyframes = rule.at.some((a) => a.startsWith('@keyframes'))

    // ── 闸 1：类名存在性 ──────────────────────────────────────────────
    if (!inKeyframes) {
      for (const c of new Set(classesOf(rule.selector))) {
        checkedClasses++
        if (!known.has(c) && !selfDefined.has(c)) {
          problems.unknown.push({ file: name, selector: rule.selector, cls: c })
        }
      }
    }

    const decls = declarations(rule.body)

    // ── 闸 2：职责边界（动效层）──────────────────────────────────────
    if (SCOPED_FILES.has(name)) {
      for (const [prop] of decls) {
        if (prop.startsWith('--') || MOTION_PROPS.has(prop)) continue
        if (inKeyframes && (prop === 'opacity' || prop === 'transform')) continue
        problems.scope.push({ file: name, selector: rule.selector, prop })
      }
    }

    // ── 闸 2b：职责边界（形状层）────────────────────────────────────
    // 形状层只准改表现，不准碰布局/命中/可见性。伪元素（命中区覆盖层）额外放行
    // content/inset/定位那几个。
    if (SHAPE_FILES.has(name)) {
      const isPseudo = /::(after|before)/.test(rule.selector)
      for (const [prop, value] of decls) {
        if (prop.startsWith('--') || SHAPE_PROPS.has(prop)) continue
        if (isPseudo && SHAPE_PSEUDO_PROPS.has(prop)) continue
        // 命中区要在真实元素上加 `position: relative` 建立定位上下文——不带偏移就不挪位、
        // 不改布局，是安全的。但仍拦截 absolute/fixed/sticky（那些会真的重新定位元素）。
        if (prop === 'position' && /^(relative|static)\b/.test(value.trim())) continue
        problems.shape.push({ file: name, selector: rule.selector, prop })
      }
    }

    // ── 闸 3：性能红线 ────────────────────────────────────────────────
    for (const [prop, value] of decls) {
      if (/\binfinite\b/.test(value)) {
        problems.redline.push({
          file: name,
          selector: rule.selector,
          why: `${prop} 用了 infinite —— 常驻动画会让合成器永不空闲`
        })
      }
      if (inKeyframes && REPAINT_PROPS.includes(prop)) {
        problems.redline.push({
          file: name,
          selector: `@keyframes … { ${rule.selector} }`,
          why: `关键帧里动了 ${prop} —— 重绘型属性，每帧重新光栅化`
        })
      }
      if ((prop === 'transition' || prop === 'transition-property') && !/\ball\b/.test(value)) {
        for (const bad of REPAINT_PROPS) {
          if (new RegExp(`(^|[\\s,])${bad}([\\s,]|$)`).test(value)) {
            problems.redline.push({
              file: name,
              selector: rule.selector,
              why: `transition 里带了 ${bad} —— 重绘型属性`
            })
          }
        }
      }
      if (prop === 'transition' && /\ball\b/.test(value)) {
        problems.redline.push({
          file: name,
          selector: rule.selector,
          why: 'transition: all —— 会把 box-shadow/filter 一起卷进来，逐条列出属性'
        })
      }
      if (prop === 'animation' || prop === 'animation-name') {
        for (const n of value.split(/[\s,]+/)) {
          if (keyframeNames.has(n) || !/^[a-zA-Z][\w-]*$/.test(n)) continue
        }
      }
    }

    // ── 闸 5：保留末帧的动画会不会盖掉元素自己的隐藏态 ──────────────────
    if (!inKeyframes) {
      const anim = decls.find(([p]) => p === 'animation')
      const fill = decls.find(([p]) => p === 'animation-fill-mode')
      const holds =
        (anim && /\b(both|forwards)\b/.test(anim[1])) ||
        (fill && /\b(both|forwards)\b/.test(fill[1]))
      if (holds) {
        const names = [
          ...(anim ? anim[1].split(/[\s,]+/) : []),
          ...(decls.find(([p]) => p === 'animation-name')?.[1].split(/[\s,]+/) || [])
        ].filter((n) => finalFrame.has(n))
        const held = new Set()
        for (const n of names) for (const p of finalFrame.get(n)) held.add(p)

        for (const one of splitList(rule.selector)) {
          for (const c of analyze(one).subject) {
            for (const rival of baseByClass.get(c) || []) {
              // 伪元素是另一个盒子。`.foo:before{transform:rotate(45deg)}` 与
              // 给 `.foo` 本身挂的动画落不到一起，报出来是噪音。
              if (
                /::?(before|after|first-line|first-letter|placeholder|marker)\b/.test(
                  rival.selector
                )
              )
                continue
              for (const p of held) {
                const decl = rival.values.get(p)
                // `!important` 是唯一压得过动画的东西，写了就不是问题。
                if (!decl || decl.imp || !HIDING_VALUE[p]?.(decl.v)) continue
                problems.fill.push({
                  file: name,
                  selector: one,
                  prop: p,
                  rival: rival.selector,
                  value: decl.v
                })
              }
            }
          }
        }
      }
    }

    // ── 闸 4：特指度 ──────────────────────────────────────────────────
    // 只在「新规则要覆盖的属性，主样式也设过」时才算问题：新增属性不存在压不过的说法。
    if (inKeyframes) continue
    const props = new Map(decls.map(([p, , imp]) => [p, imp]))
    for (const one of splitList(rule.selector)) {
      const mine = analyze(one)
      for (const c of mine.subject) {
        for (const rival of baseByClass.get(c) || []) {
          if (cmpSpec(mine.spec, rival.spec) >= 0) continue
          // `!important` 不看特指度，对面没写就是我赢。
          const clash = [...props]
            .filter(([p, imp]) => rival.props.has(p) && !(imp && !rival.props.get(p)))
            .map(([p]) => p)
          if (!clash.length) continue
          const bucket = alwaysBeats(rival, mine) ? problems.weak : problems.maybe
          bucket.push({
            file: name,
            selector: one,
            spec: mine.spec,
            rival: rival.selector,
            rivalSpec: rival.spec,
            clash
          })
        }
      }
    }
  }
}

// -- 报告 --------------------------------------------------------------------

const B = (s) => `\x1b[1m${s}\x1b[0m`
console.log(
  `${B('motion-audit')}  查了 ${targets.length} 个文件 / ${checkedRules} 条规则 / ` +
    `${checkedClasses} 处类名引用；参照集 ${known.size} 个已知类名\n`
)

function report(title, list, render, level) {
  const tag = level === 'warn' ? '\x1b[33m  WARN\x1b[0m' : '\x1b[31m  FAIL\x1b[0m'
  if (!list.length) {
    console.log(`\x1b[32m  PASS\x1b[0m  ${title}`)
    return 0
  }
  const seen = new Set()
  const lines = []
  for (const item of list) {
    const line = render(item)
    if (seen.has(line)) continue
    seen.add(line)
    lines.push('        ' + line)
  }
  console.log(`${tag}  ${title}（${seen.size}）`)
  console.log(lines.join('\n'))
  return level === 'warn' ? 0 : seen.size
}

const specLine = (p) =>
  `${p.file}  ${p.selector} ${fmtSpec(p.spec)}\n` +
  `          压不过 ${p.rival} ${fmtSpec(p.rivalSpec)}，冲突属性：${p.clash.join(', ')}`

let failed = 0
failed += report(
  '类名存在性',
  problems.unknown,
  (p) => `${p.file}  ${p.selector}  ← 「${p.cls}」不在包里`
)
failed += report(
  '职责边界（动效层只碰动效属性）',
  problems.scope,
  (p) => `${p.file}  ${p.selector}  ← 「${p.prop}」不是动效属性，它属于 linger-panel.css`
)
failed += report(
  '职责边界（形状层只碰形状属性）',
  problems.shape,
  (p) =>
    `${p.file}  ${p.selector}  ← 「${p.prop}」不在形状层白名单\n` +
    `          （只准 radius/border-color/background/box-shadow/color/outline；` +
    `伪元素另放行 content/inset/定位）。它改了布局/命中/可见性，可能破坏现有功能`
)
failed += report(
  '性能红线',
  problems.redline,
  (p) => `${p.file}  ${p.selector}\n          ${p.why}`
)
failed += report(
  '保留末帧的动画盖住了隐藏态',
  problems.fill,
  (p) =>
    `${p.file}  ${p.selector}  末帧保留 ${p.prop}\n` +
    `          而 ${p.rival} 用 ${p.prop}:${p.value} 藏着它 —— 动画的保留值压过普通声明，会被永久点亮`
)
failed += report('特指度（必定被压过）', problems.weak, specLine)

// 对手要求了一个我没要求的祖先／状态，两条不一定落到同一个元素上。
// 报出来供人判断，不阻断——全当 FAIL 的话，噪音会淹掉真问题。
report('特指度（换个上下文可能被压过）', problems.maybe, specLine, 'warn')

// 闸 6：发送钮 busy 态不得改按钮自己的 position。
// 主样式是 absolute / bottom:8px / right:8px。写成 relative 会把它从输入框
// 右下角打回文档流，贴到左下模型名旁边——2026-08-20 真机上踩过。
// 子图标 `.linger-send-spin/.linger-send-stop` 的 absolute 不在这条闸里。
{
  const panelPath = path.join(ASSETS, 'linger-panel.css')
  if (fs.existsSync(panelPath)) {
    for (const r of parseRules(strip(fs.readFileSync(panelPath, 'utf8')))) {
      if (r.at.some((a) => a.startsWith('@keyframes'))) continue
      const pos = declarations(r.body).find(([p]) => p === 'position')
      if (!pos) continue
      for (const one of splitList(r.selector)) {
        // 后代选择器：作用对象是 spin/stop 图标，不是钮。
        if (/\.linger-ui-composer__send-inline--busy\s+\S/.test(one)) continue
        if (!/\.linger-ui-composer__send-inline(?:--busy)?\b/.test(one)) continue
        if (!/\.linger-ui-composer__send-inline--busy\b/.test(one)) continue
        const val = pos[1].replace(/!important\s*$/, '').trim()
        if (val !== 'absolute') {
          problems.sendBusyPos.push({
            file: 'linger-panel.css',
            selector: one,
            value: val
          })
        }
      }
    }
  }
}
failed += report(
  '发送钮 busy 态不得改按钮 position（须停在输入框右下角）',
  problems.sendBusyPos,
  (p) =>
    `${p.file}  ${p.selector}  ← position:${p.value}\n` +
    `          主样式是 absolute; bottom:8px; right:8px。relative/static 会把转圈打到左下模型名旁`
)

console.log()
process.exit(failed ? 1 : 0)
