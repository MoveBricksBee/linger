// 把 `frontend/assets` 里还没反混淆过的 chunk 还原成能读能改的样子。
//
// 用法：
//   node tools/deobfuscate-chunk.cjs <输入.js> <输出.js>
//
// 依赖 @babel/parser、@babel/traverse、@babel/generator、@babel/types（纯 JS，
// 没有原生扩展）。它们不进这个仓库的依赖树——这是个一年用不了两次的工具，
// 为它挂四个 devDependency 不划算。装在哪都行，用 `DEOB_MODULES` 指过去：
//   npm i --prefix %TEMP%/deob @babel/parser @babel/traverse @babel/generator @babel/types
//   set DEOB_MODULES=%TEMP%/deob/node_modules
//
// 顺带一提，现成的 webcrack 在这台机器上装不了：它依赖 isolated-vm，
// 那是个原生模块，node-gyp 编不过。
//
// ── 这套混淆长什么样 ──────────────────────────────────────────────────────
//   1. 一个函数返回编码过的字符串表；
//   2. 顶部一个 IIFE 把表旋转到校验和对上为止；
//   3. 一个全局解码函数按「下标 + 密钥」解出原文，各作用域里再套一层层
//      「只做加减法」的包装器去调它；
//   4. 数字被打成 `-0x1*-0x10fd+0x2192` 这种算式，句子被切成碎片拼接，
//      平直的 `f(x)` 被绕成 `obj['xxx'](f, x)`。
//
// ── 做法 ──────────────────────────────────────────────────────────────────
// 把 1~3 原样搬进 vm 沙箱跑起来拿到真解码器，再用 babel 轮着做四件事直到不动为止：
// 常量对象取值内联 → 数字折叠 → 解码调用回填 → 拼接合并 → 调用代理内联。
// 全程不碰控制流。
//
// 最后**整套混淆机器必须摘掉**，不能当死代码留着：解码器里有一处
// 「有没有被美化过」的探针，美化之后它翻面；而那个旋转 IIFE 在模块加载时就跑，
// 是个转到校验和对上才停的 `while(true)`——解码一变它就永远停不下来。
// 摘之前脚本会自证「没有第二处还在引用它们」，证不出来就原样输出并拒绝摘。
const fs = require("fs");
const path = require("path");
const vm = require("vm");

const MOD = process.env.DEOB_MODULES || path.join(process.env.TEMP || "/tmp", "wc", "node_modules");
const parser = require(path.join(MOD, "@babel/parser"));
const traverse = require(path.join(MOD, "@babel/traverse")).default;
const generate = require(path.join(MOD, "@babel/generator")).default;
const t = require(path.join(MOD, "@babel/types"));

const SRC = process.argv[2];
const OUT = process.argv[3] || "";
if (!SRC) {
  console.error("用法: node tools/deobfuscate-chunk.cjs <输入.js> <输出.js>");
  process.exit(2);
}
const code = fs.readFileSync(SRC, "utf8");

const ast = parser.parse(code, { sourceType: "module", errorRecovery: true });

// ── 1. 收集：字符串表函数、旋转 IIFE、以及所有「纯包装器」函数 ──────────────
//
// 纯包装器 = `function f(a, b) { return g(<算式>, <算式>); }`，算式里只出现形参、
// 数字、以及外层那些纯数字常量对象。把它们连同常量对象一起搬进沙箱，
// 就不必在这边符号求解，直接调真函数即可。

const wrapperNames = new Set();
const wrapperSources = [];
const constObjectSources = [];
let tableFnSource = null;
let tableFnName = null;
let rotatorSource = null;
let rotatorNode = null;
let decoderSource = null;
let decoderName = null;

function isNumericLiteralObject(node) {
  return (
    t.isObjectExpression(node) &&
    node.properties.length > 0 &&
    node.properties.every(
      (p) =>
        t.isObjectProperty(p) &&
        (t.isNumericLiteral(p.value) ||
          t.isStringLiteral(p.value) ||
          (t.isUnaryExpression(p.value) && t.isNumericLiteral(p.value.argument)))
    )
  );
}

traverse(ast, {
  FunctionDeclaration(p) {
    const name = p.node.id && p.node.id.name;
    if (!name) return;
    const body = p.node.body.body;

    // 字符串表：函数体里有一个大数组字面量
    if (
      !tableFnName &&
      body.some(
        (s) =>
          t.isVariableDeclaration(s) &&
          s.declarations.some(
            (d) =>
              t.isArrayExpression(d.init) &&
              d.init.elements.length > 100 &&
              d.init.elements.every((e) => t.isStringLiteral(e))
          )
      )
    ) {
      tableFnName = name;
      tableFnSource = code.slice(p.node.start, p.node.end);
      return;
    }

    // 包装器：单条 return，且返回的是一个调用
    if (
      body.length === 1 &&
      t.isReturnStatement(body[0]) &&
      t.isCallExpression(body[0].argument) &&
      t.isIdentifier(body[0].argument.callee)
    ) {
      wrapperNames.add(name);
      wrapperSources.push(code.slice(p.node.start, p.node.end));
      return;
    }

    // 解码器：函数体里出现表函数调用，且不是包装器
    if (tableFnName && code.slice(p.node.start, p.node.end).includes(tableFnName + "(")) {
      if (!decoderName) {
        decoderName = name;
        decoderSource = code.slice(p.node.start, p.node.end);
      }
    }
  },

  VariableDeclarator(p) {
    if (t.isIdentifier(p.node.id) && isNumericLiteralObject(p.node.init)) {
      constObjectSources.push(`var ${p.node.id.name} = ${code.slice(p.node.init.start, p.node.init.end)};`);
    }
  },

  ExpressionStatement(p) {
    // 旋转 IIFE：顶层那个 (function(a,b){...}(表函数, 校验和))
    if (rotatorSource) return;
    const e = p.node.expression;
    const call = t.isCallExpression(e) ? e : t.isUnaryExpression(e) && t.isCallExpression(e.argument) ? e.argument : null;
    if (!call) return;
    const src = code.slice(p.node.start, p.node.end);
    if (src.includes("parseInt(") && src.includes("['push'](") && src.includes("['shift']()")) {
      rotatorSource = src;
      rotatorNode = p.node;
    }
  },
});

console.log(`字符串表函数: ${tableFnName}`);
console.log(`解码函数: ${decoderName}`);
console.log(`旋转 IIFE: ${rotatorSource ? "找到（" + rotatorSource.length + " 字符）" : "没找到"}`);
console.log(`包装器: ${wrapperNames.size} 个`);
console.log(`数字常量对象: ${constObjectSources.length} 个`);

if (!tableFnSource || !decoderSource || !rotatorSource) {
  console.error("三个部件没凑齐，停手——猜着改只会把文件改坏。");
  process.exit(1);
}

// ── 2. 沙箱里跑起来 ────────────────────────────────────────────────────────
const sandbox = { console };
vm.createContext(sandbox);
const bootstrap = [
  tableFnSource,
  decoderSource,
  constObjectSources.join("\n"),
  wrapperSources.join("\n"),
  rotatorSource,
].join("\n");

try {
  vm.runInContext(bootstrap, sandbox, { timeout: 20000 });
} catch (e) {
  console.error("沙箱启动失败:", e.message);
  process.exit(1);
}

// 一次性拿到调用句柄。每解一个字符串都现编译一段脚本的话，几千次下来纯属白等。
const invoke = vm.runInContext("(function(n, a){ return globalThis[n].apply(null, a); })", sandbox);
const cache = new Map();
const callInSandbox = (fn, args) => {
  const key = fn + "\u0000" + args.join(",");
  if (cache.has(key)) return cache.get(key);
  const out = invoke(fn, args);
  cache.set(key, out);
  return out;
};

// ── 3. 回填 ────────────────────────────────────────────────────────────────
//
// 四道пass 轮着跑到不动为止：光解字符串是不够的，实参往往是
// `_0x1022c3._0x5b907f` 这种「常量对象取一个数字」再套一层算式，
// 不先把它们摊平，babel 判不出常量，解码调用就只能放弃。
const decodable = new Set([...wrapperNames, decoderName]);

/** 常量对象取值：`_0xabc._0xdef` → 字面量。靠 babel 的作用域绑定认，不按名字瞎猜。 */
function inlineConstMembers() {
  let n = 0;
  traverse(ast, {
    MemberExpression(p) {
      const { object, property, computed } = p.node;
      if (computed || !t.isIdentifier(object) || !t.isIdentifier(property)) return;
      const binding = p.scope.getBinding(object.name);
      if (!binding || !binding.constant) return;
      const init = binding.path.node && binding.path.node.init;
      if (!isNumericLiteralObject(init)) return;
      const hit = init.properties.find(
        (q) => t.isObjectProperty(q) && (q.key.name || q.key.value) === property.name
      );
      if (!hit) return;
      p.replaceWith(t.cloneNode(hit.value));
      n++;
    },
  });
  return n;
}

/** 数字算式折叠：`-0x1*-0x10fd+0x1*0x2192+-0x31fb` → 一个数。 */
function foldNumbers() {
  let n = 0;
  traverse(ast, {
    "BinaryExpression|UnaryExpression"(p) {
      if (t.isUnaryExpression(p.node) && p.node.operator !== "-" && p.node.operator !== "+") return;
      if (t.isNumericLiteral(p.node)) return;
      const ev = p.evaluate();
      if (!ev.confident || typeof ev.value !== "number" || !Number.isFinite(ev.value)) return;
      if (t.isNumericLiteral(p.node)) return;
      p.replaceWith(t.numericLiteral(ev.value));
      n++;
    },
  });
  return n;
}

/** 解码调用回填。 */
function decodeCalls() {
  let done = 0;
  let skipped = 0;
  traverse(ast, {
    CallExpression(p) {
      const callee = p.node.callee;
      if (!t.isIdentifier(callee) || !decodable.has(callee.name)) return;
      const args = [];
      for (let i = 0; i < p.node.arguments.length; i++) {
        const ev = p.get("arguments." + i).evaluate();
        if (!ev.confident) {
          skipped++;
          return;
        }
        args.push(ev.value);
      }
      let out;
      try {
        out = callInSandbox(callee.name, args);
      } catch (_) {
        skipped++;
        return;
      }
      if (typeof out !== "string") {
        skipped++;
        return;
      }
      p.replaceWith(t.stringLiteral(out));
      done++;
    },
  });
  return { done, skipped };
}

/** 字符串拼接折叠：混淆器把每句话切成了碎片，接回去才看得懂。 */
function joinStrings() {
  let n = 0;
  traverse(ast, {
    BinaryExpression: {
      exit(p) {
        const { operator, left, right } = p.node;
        if (operator !== "+" || !t.isStringLiteral(left) || !t.isStringLiteral(right)) return;
        p.replaceWith(t.stringLiteral(left.value + right.value));
        n++;
      },
    },
  });
  return n;
}

/**
 * 调用代理内联。
 *
 * 混淆器会造一堆 `{'oSVQI': function(a,b){ return a(b); }}` 这种对象，然后把原本
 * 直白的 `f(x)` 写成 `obj['oSVQI'](f, x)`。语义没变，只是把每一次调用都绕了一道。
 * 不拆掉的话，满屏都是这种噪音，真正的逻辑反而看不见。
 *
 * 只处理「函数体就一条 return、且表达式只由形参与字面量搭成」的那些，
 * 形参出现多于一次的一律跳过——那种内联会把实参求值两遍，可能改变行为。
 */
function inlineCallProxies() {
  let n = 0;
  traverse(ast, {
    CallExpression(p) {
      const callee = p.node.callee;
      if (!t.isMemberExpression(callee) || !t.isIdentifier(callee.object)) return;
      const key = t.isIdentifier(callee.property)
        ? callee.property.name
        : t.isStringLiteral(callee.property)
        ? callee.property.value
        : null;
      if (key == null) return;

      const binding = p.scope.getBinding(callee.object.name);
      if (!binding || !binding.constant) return;
      const init = binding.path.node && binding.path.node.init;
      if (!t.isObjectExpression(init)) return;

      const prop = init.properties.find(
        (q) => t.isObjectProperty(q) && (q.key.name || q.key.value) === key
      );
      if (!prop || !(t.isFunctionExpression(prop.value) || t.isArrowFunctionExpression(prop.value))) return;

      const fn = prop.value;
      const body = t.isBlockStatement(fn.body)
        ? fn.body.body.length === 1 && t.isReturnStatement(fn.body.body[0])
          ? fn.body.body[0].argument
          : null
        : fn.body;
      if (!body) return;
      if (!fn.params.every((q) => t.isIdentifier(q))) return;
      if (fn.params.length !== p.node.arguments.length) return;

      // 形参用超过一次就别内联：实参会被求值多次。
      const uses = {};
      let bad = false;
      const walk = (node) => {
        if (!node || typeof node !== "object") return;
        if (Array.isArray(node)) return node.forEach(walk);
        if (t.isIdentifier(node)) uses[node.name] = (uses[node.name] || 0) + 1;
        if (t.isFunction(node)) bad = true;
        for (const k of Object.keys(node)) {
          if (k === "loc" || k === "start" || k === "end" || k === "type") continue;
          walk(node[k]);
        }
      };
      walk(body);
      if (bad) return;
      if (fn.params.some((q) => (uses[q.name] || 0) > 1)) return;

      const map = new Map();
      fn.params.forEach((q, i) => map.set(q.name, p.node.arguments[i]));
      const cloned = t.cloneNode(body, true);
      const substitute = (node, parent, key2, index) => {
        if (!node || typeof node !== "object") return;
        if (Array.isArray(node)) return node.forEach((c, i) => substitute(c, parent, key2, i));
        if (t.isIdentifier(node) && map.has(node.name)) {
          const rep = t.cloneNode(map.get(node.name), true);
          if (index != null) parent[key2][index] = rep;
          else parent[key2] = rep;
          return;
        }
        for (const k of Object.keys(node)) {
          if (k === "loc" || k === "start" || k === "end" || k === "type") continue;
          substitute(node[k], node, k);
        }
      };
      const holder = { root: cloned };
      substitute(cloned, holder, "root");
      p.replaceWith(holder.root);
      n++;
    },
  });
  return n;
}

let replaced = 0;
let skipped = 0;
for (let round = 1; round <= 6; round++) {
  const members = inlineConstMembers();
  const numbers = foldNumbers();
  const r = decodeCalls();
  const joins = joinStrings();
  const proxies = inlineCallProxies();
  replaced += r.done;
  skipped = r.skipped;
  console.log(
    `第 ${round} 轮：常量取值 ${members} · 数字折叠 ${numbers} · 解码 ${r.done}（放弃 ${r.skipped}）· 拼接合并 ${joins} · 代理内联 ${proxies}`
  );
  if (members + numbers + r.done + joins + proxies === 0) break;
}

console.log(`共回填 ${replaced} 处，仍放弃 ${skipped} 处`);

// ── 4. 把整套混淆机器拆掉 ──────────────────────────────────────────────────
//
// 留着不是「无害的死代码」，是个定时炸弹：解码器里有一处
// `('' + function(){…}).indexOf('\n')` 的「有没有被美化过」探针，美化之后它翻面，
// 解出来的东西就变了；而顶部那个旋转 IIFE **在模块加载时就会跑**，它是个
// `while(true)` 循环，转到校验和对上才停——解码一变，它就永远停不下来，
// 表现是「一打开设置弹窗，整个界面卡死」。
//
// 字符串已经全部还原，这套东西没有任何调用者了，整体摘掉才是安全的。
// 摘之前先自证一遍：除了它们自己内部，没有第二处再引用这些名字。
{
  const machinery = new Set([...wrapperNames, decoderName, tableFnName]);

  // 「在不在混淆机器自己体内」得顺着 AST 父链判，不能按字节偏移：
  // 前面几道 pass 换过节点，新节点没有位置信息，按偏移判会把它们全当成游离引用。
  const insideMachinery = (p) => {
    for (let cur = p.parentPath; cur; cur = cur.parentPath) {
      if (cur.isFunctionDeclaration() && cur.node.id && machinery.has(cur.node.id.name)) return true;
      if (cur.isExpressionStatement() && cur.node === rotatorNode) return true;
    }
    return false;
  };

  const strays = [];
  traverse(ast, {
    Identifier(p) {
      if (!machinery.has(p.node.name)) return;
      if (p.parentPath.isFunctionDeclaration() && p.parentPath.node.id === p.node) return;
      if (insideMachinery(p)) return;
      strays.push(p.node.name);
    },
  });

  if (strays.length) {
    console.error(`还有 ${strays.length} 处在用混淆机器，不能摘：`, strays.slice(0, 5).join(", "));
    console.error("保留原样输出，先别换上去。");
  } else {
    let removed = 0;
    traverse(ast, {
      FunctionDeclaration(p) {
        if (p.node.id && machinery.has(p.node.id.name)) {
          p.remove();
          removed++;
        }
      },
      ExpressionStatement(p) {
        if (p.node === rotatorNode) {
          p.remove();
          removed++;
        }
      },
    });
    console.log(`摘掉混淆机器 ${removed} 处（表函数 + 解码器 + ${wrapperNames.size} 个包装器 + 旋转 IIFE）`);
  }
}

const output = generate(ast, { comments: true, jsescOption: { minimal: true } }, code).code;
if (OUT) {
  fs.writeFileSync(OUT, output, "utf8");
  console.log(`写出 ${OUT}（${output.length} 字符）`);
} else {
  console.log(output.slice(0, 2000));
}
