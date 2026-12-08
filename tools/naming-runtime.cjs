'use strict';
// Resolve only pure string-table calls. Never execute an application bundle or its imports.
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const Module = require('node:module');
const root = path.resolve(__dirname, '..');
const legacy = 'p' + 'chat';
let parser;
function acorn() {
  if (parser) return parser;
  try { parser = require('acorn'); } catch {
    // Node 22, already required by the existing smoke suite, bundles Acorn.
    const source = process.binding('natives')['internal/deps/acorn/acorn/dist/acorn'];
    if (!source) throw Error('The naming runtime audit requires Acorn or Node 22');
    const mod = new Module(__filename + ':acorn');
    mod._compile(source, __filename + ':acorn');
    parser = mod.exports;
  }
  return parser;
}
const decoderSource = fs.readFileSync(path.join(root, '.linger-reference/deob/resolve-calls.cjs'), 'utf8');
const prefixEnd = decoderSource.indexOf('// --- 层 3');
if (prefixEnd < 0) throw Error('String decoder setup boundary is missing');
const decoderSetup = decoderSource.slice(0, prefixEnd) + '\nmodule.exports = {resolvers, constObjects, wrappers, decoderName};';
function decoders(file, source) {
  // Imports are outside the pure decoder prelude and must never enter its VM.
  const imports = acorn().parse(source, { ecmaVersion: 'latest', sourceType: 'module' }).body
    .filter(node => node.type === 'ImportDeclaration');
  for (const node of imports.reverse()) {
    source = source.slice(0, node.start) + source.slice(node.start, node.end).replace(/[^\r\n]/g, ' ') + source.slice(node.end);
  }
  const memory = new Map();
  const virtualFs = {
    readFileSync: (name, encoding) => path.resolve(name) === path.resolve(file)
      ? encoding ? source : Buffer.from(source) : fs.readFileSync(name, encoding),
    writeFileSync: (name, value) => memory.set(path.resolve(name), value),
  };
  const virtualRequire = name => {
    if (name === 'fs') return virtualFs;
    if (name === 'path' || name === 'vm') return require(name);
    const source = memory.get(path.resolve(name));
    if (source === undefined) throw Error('Unexpected decoder dependency: ' + name);
    const context = { module: { exports: {} } };
    vm.runInNewContext(source, context, { timeout: 10000 });
    return context.module.exports;
  };
  const context = {
    module: { exports: {} }, require: virtualRequire,
    process: { argv: ['node', 'resolve-calls.cjs', file] },
    console: { log() {} },
  };
  vm.runInNewContext(decoderSetup, context, { timeout: 10000 });
  return context.module.exports;
}
function renameProjectValue(value) {
  return value.replace(new RegExp(legacy + '-local-image', 'gi'), 'linger-local-image')
    .replace(new RegExp(legacy + '-', 'gi'), 'linger-ui-')
    .replace(new RegExp(legacy, 'gi'), part => part === part.toUpperCase() ? 'LINGER' : /^[A-Z]/.test(part) ? 'Linger' : 'linger');
}
// The reference decoder's regexp intentionally ignores wrapper declarations.
// A rewrite needs a stronger guarantee: removing a call must not remove effects.
function purity(tree, metadata) {
  const unknown = Symbol('unknown'), parents = new WeakMap();
  const declarations = new Map(), functions = new Map(), identifiers = new Map(), assigned = new Set(), otherBindings = new Set();
  function bindingNames(node, target) {
    if (!node) return;
    if (node.type === 'Identifier') target.add(node.name);
    else if (node.type === 'RestElement') bindingNames(node.argument, target);
    else if (node.type === 'AssignmentPattern') bindingNames(node.left, target);
    else if (node.type === 'ArrayPattern') node.elements.forEach(item => bindingNames(item, target));
    else if (node.type === 'ObjectPattern') node.properties.forEach(item => bindingNames(item.type === 'RestElement' ? item.argument : item.value, target));
  }
  function add(map, key, value) {
    if (!map.has(key)) map.set(key, []);
    map.get(key).push(value);
  }
  function visit(node, parent) {
    if (!node || typeof node !== 'object' || !node.type) return;
    if (parent) parents.set(node, parent);
    if (node.type === 'VariableDeclarator' && node.id.type === 'Identifier') add(declarations, node.id.name, node);
    if (node.type === 'FunctionDeclaration' && node.id) add(functions, node.id.name, node);
    if (node.type === 'Identifier') add(identifiers, node.name, node);
    if (node.type === 'AssignmentExpression') bindingNames(node.left, assigned);
    if (node.type === 'UpdateExpression' && node.argument.type === 'Identifier') assigned.add(node.argument.name);
    if (['FunctionDeclaration', 'FunctionExpression', 'ArrowFunctionExpression'].includes(node.type)) node.params.forEach(param => bindingNames(param, otherBindings));
    if (['FunctionExpression', 'ClassDeclaration', 'ClassExpression'].includes(node.type) && node.id) otherBindings.add(node.id.name);
    if (node.type === 'CatchClause') bindingNames(node.param, otherBindings);
    if (['ImportSpecifier', 'ImportDefaultSpecifier', 'ImportNamespaceSpecifier'].includes(node.type)) otherBindings.add(node.local.name);
    for (const [key, child] of Object.entries(node)) {
      if (key === 'loc') continue;
      if (Array.isArray(child)) child.forEach(item => visit(item, node));
      else if (child && typeof child === 'object') visit(child, node);
    }
  }
  visit(tree);
  const arithmetic = (operator, left, right) => {
    switch (operator) {
      case '+': return left + right;
      case '-': return left - right;
      case '*': return left * right;
      case '/': return left / right;
      default: return unknown;
    }
  };
  function literalNumber(node) {
    if (!node) return unknown;
    if (node.type === 'Literal' && typeof node.value === 'number') return node.value;
    if (node.type === 'UnaryExpression' && ['-', '+'].includes(node.operator)) {
      const value = literalNumber(node.argument);
      return value === unknown ? unknown : node.operator === '-' ? -value : value;
    }
    if (node.type === 'BinaryExpression') {
      const left = literalNumber(node.left), right = literalNumber(node.right);
      if (left !== unknown && right !== unknown) return arithmetic(node.operator, left, right);
    }
    return unknown;
  }
  const property = node => !node.computed && node.property.type === 'Identifier' ? node.property.name
    : node.computed && node.property.type === 'Literal' && typeof node.property.value === 'string' ? node.property.value : null;
  function numericObject(node) {
    if (node?.type !== 'ObjectExpression') return null;
    const values = new Map();
    for (const item of node.properties) {
      if (item.type !== 'Property' || item.kind !== 'init' || item.method || item.computed || item.shorthand) return null;
      const key = item.key.type === 'Identifier' ? item.key.name : item.key.value;
      const value = literalNumber(item.value);
      if (typeof key !== 'string' || value === unknown || values.has(key)) return null;
      values.set(key, value);
    }
    return values;
  }
  const objects = new Map();
  for (const name of metadata.constObjects.keys()) {
    const bindings = declarations.get(name) || [];
    if (bindings.length !== 1 || assigned.has(name) || otherBindings.has(name)) continue;
    const declaration = bindings[0], values = numericObject(declaration.init);
    if (!values) continue;
    const safe = (identifiers.get(name) || []).every(identifier => {
      if (identifier === declaration.id) return true;
      const member = parents.get(identifier);
      if (member?.type !== 'MemberExpression' || member.object !== identifier || property(member) === null || member.start < declaration.init.end) return false;
      const use = parents.get(member);
      if (use?.type === 'AssignmentExpression' && use.left === member) return false;
      if (use?.type === 'UpdateExpression' || use?.type === 'UnaryExpression' && use.operator === 'delete') return false;
      if (use?.type === 'CallExpression' && use.callee === member) return false;
      // Reject object escape/aliasing, computed keys, getters and mutation APIs by
      // allowing the object binding only as the base of an ordinary property read.
      return true;
    });
    if (safe) objects.set(name, values);
  }
  function numericExpression(node, parameters, locals, localObjects) {
    if (!node) return false;
    if (literalNumber(node) !== unknown) return true;
    if (node.type === 'Identifier') return parameters.has(node.name) || locals.has(node.name);
    if (node.type === 'UnaryExpression' && ['-', '+'].includes(node.operator)) return numericExpression(node.argument, parameters, locals, localObjects);
    if (node.type === 'BinaryExpression' && ['+', '-', '*', '/'].includes(node.operator)) {
      return numericExpression(node.left, parameters, locals, localObjects) && numericExpression(node.right, parameters, locals, localObjects);
    }
    if (node.type === 'MemberExpression' && node.object.type === 'Identifier') {
      const key = property(node), values = localObjects.get(node.object.name) || objects.get(node.object.name);
      return key !== null && values?.has(key) === true;
    }
    return false;
  }
  const pure = new Map([[metadata.decoderName, true]]), active = new Set();
  const resolvers = new Map([[metadata.decoderName, metadata.resolvers.get(metadata.decoderName)]]);
  function evaluateNumber(node, numbers, localObjects) {
    const literal = literalNumber(node);
    if (literal !== unknown) return literal;
    if (node.type === 'Identifier' && numbers.has(node.name)) return numbers.get(node.name);
    if (node.type === 'UnaryExpression') {
      const value = evaluateNumber(node.argument, numbers, localObjects);
      if (value !== unknown) return node.operator === '-' ? -value : value;
    }
    if (node.type === 'BinaryExpression') {
      const left = evaluateNumber(node.left, numbers, localObjects), right = evaluateNumber(node.right, numbers, localObjects);
      if (left !== unknown && right !== unknown) return arithmetic(node.operator, left, right);
    }
    if (node.type === 'MemberExpression' && node.object.type === 'Identifier') {
      const key = property(node), values = localObjects.get(node.object.name) || objects.get(node.object.name);
      if (key !== null && values?.has(key)) return values.get(key);
    }
    return unknown;
  }
  function pureWrapper(name) {
    if (pure.has(name)) return pure.get(name);
    if (active.has(name)) return false;
    active.add(name);
    let valid = false;
    const bindings = functions.get(name) || [];
    const node = bindings.length === 1 ? bindings[0] : null;
    if (node && !assigned.has(name) && !declarations.has(name) && !otherBindings.has(name)
      && metadata.wrappers.has(name) && node.params.every(param => param.type === 'Identifier')) {
      const parameters = new Set(node.params.map(param => param.name)), locals = new Set(), localObjects = new Map();
      const statements = node.body.body;
      valid = statements.length > 0 && statements.at(-1).type === 'ReturnStatement';
      for (const statement of statements.slice(0, -1)) {
        if (statement.type !== 'VariableDeclaration') { valid = false; break; }
        for (const declaration of statement.declarations) {
          if (declaration.id.type !== 'Identifier' || !declaration.init || parameters.has(declaration.id.name) || locals.has(declaration.id.name)) { valid = false; break; }
          const values = numericObject(declaration.init);
          if (values && objects.has(declaration.id.name)) localObjects.set(declaration.id.name, values);
          else if (numericExpression(declaration.init, parameters, locals, localObjects)) locals.add(declaration.id.name);
          else { valid = false; break; }
        }
        if (!valid) break;
      }
      const call = statements.at(-1)?.argument;
      valid = valid && call?.type === 'CallExpression' && call.callee.type === 'Identifier'
        && metadata.resolvers.has(call.callee.name) && pureWrapper(call.callee.name)
        && call.arguments.every(argument => numericExpression(argument, parameters, locals, localObjects));
      if (valid) resolvers.set(name, (...args) => {
        const numbers = new Map(node.params.map((param, index) => [param.name, args[index]])), objectsHere = new Map();
        for (const statement of statements.slice(0, -1)) for (const declaration of statement.declarations) {
          const values = numericObject(declaration.init);
          if (values) objectsHere.set(declaration.id.name, values);
          else numbers.set(declaration.id.name, evaluateNumber(declaration.init, numbers, objectsHere));
        }
        const values = call.arguments.map(argument => evaluateNumber(argument, numbers, objectsHere));
        if (values.some(value => value === unknown)) throw Error('Pure wrapper numeric evaluation failed: ' + name);
        return resolvers.get(call.callee.name)(...values);
      });
    }
    active.delete(name);
    pure.set(name, !!valid);
    return !!valid;
  }
  for (const name of metadata.resolvers.keys()) pureWrapper(name);
  return { resolvers, objects, rejected: new Set([...metadata.resolvers.keys()].filter(name => !resolvers.has(name))), property };
}
function analyze(file, source = fs.readFileSync(file, 'utf8'), { collectStrings = false } = {}) {
  const obfuscated = /\}\((_0x[0-9a-f]+),[^)]*\)\);/.test(source);
  const metadata = obfuscated ? decoders(file, source) : { resolvers: new Map(), constObjects: new Map() };
  const tree = acorn().parse(source, { ecmaVersion: 'latest', sourceType: 'module', locations: true });
  const { resolvers, objects, rejected, property } = obfuscated ? purity(tree, metadata)
    : { resolvers: metadata.resolvers, objects: new Map(), rejected: new Set(), property: () => null };
  const unknown = Symbol('unknown');
  const memo = new WeakMap();
  function number(node) {
    if (!node) return unknown;
    if (node.type === 'Literal' && typeof node.value === 'number') return node.value;
    if (node.type === 'UnaryExpression' && ['-', '+'].includes(node.operator)) {
      const value = number(node.argument);
      return value === unknown ? unknown : node.operator === '-' ? -value : value;
    }
    if (node.type === 'MemberExpression' && node.object.type === 'Identifier') {
      const key = property(node);
      if (key !== null && objects.get(node.object.name)?.has(key)) return objects.get(node.object.name).get(key);
      if (key !== null && metadata.constObjects.get(node.object.name)?.has(key)) {
        throw Error('Unsafe or escaped numeric object cannot be folded: ' + node.object.name);
      }
    }
    if (node.type === 'BinaryExpression') {
      const left = number(node.left), right = number(node.right);
      if (left === unknown || right === unknown) return unknown;
      switch (node.operator) {
        case '+': return left + right;
        case '-': return left - right;
        case '*': return left * right;
        case '/': return left / right;
      }
    }
    return unknown;
  }
  function string(node) {
    if (memo.has(node)) return memo.get(node);
    let value = unknown;
    if (node.type === 'Literal' && typeof node.value === 'string') value = node.value;
    else if (node.type === 'TemplateLiteral' && node.expressions.length === 0) value = node.quasis[0].value.cooked;
    else if (node.type === 'BinaryExpression' && node.operator === '+') {
      const left = string(node.left), right = string(node.right);
      if (typeof left === 'string' && typeof right === 'string') value = left + right;
    } else if (node.type === 'CallExpression' && node.callee.type === 'Identifier' && metadata.resolvers.has(node.callee.name)) {
      const args = node.arguments.map(number);
      if (args.every(arg => arg !== unknown)) {
        if (rejected.has(node.callee.name)) throw Error('Unsafe decoder wrapper cannot be folded: ' + node.callee.name);
        const decoded = resolvers.get(node.callee.name)(...args);
        if (typeof decoded === 'string') value = decoded;
      }
    }
    memo.set(node, value);
    return value;
  }
  const relativeFile = path.relative(root, path.resolve(file)).replace(/\\/g, '/');
  const migrationRanges = new Map();
  // Permit only the actual migration IIFE's declared old namespace and its
  // three known computed diagnostic aliases, never its other expressions.
  if (relativeFile === 'frontend/assets/linger-legacy-storage.js' && tree.body.length === 1) {
    const statement = tree.body[0], call = statement.type === 'ExpressionStatement' ? statement.expression : null;
    const fn = call?.type === 'CallExpression' && call.arguments.length === 0 ? call.callee : null;
    if (fn?.type === 'FunctionExpression' && fn.params.length === 0) {
      const declarations = fn.body.body.filter(item => item.type === 'VariableDeclaration' && item.kind === 'const')
        .flatMap(item => item.declarations);
      const namespaces = declarations.filter(item => item.id.type === 'Identifier' && item.id.name === 'oldName');
      if (namespaces.length === 1 && string(namespaces[0].init) === legacy) {
        const init = namespaces[0].init;
        migrationRanges.set(`${init.start}:${init.end}`, 'Historical storage namespace');
      }
      const fields = declarations.filter(item => item.id.type === 'Identifier' && item.id.name === 'fields');
      if (fields.length === 1 && fields[0].init?.type === 'ObjectExpression') {
        const aliases = new Map([
          ['hasP' + 'ChatStamp', 'hasLegacyPeerStamp'],
          ['hasP' + 'ChatCtAnchor', 'hasLegacyPeerCtAnchor'],
          ['hasP' + 'chatEntry', 'hasLegacyPeerEntry'],
        ]);
        const matching = fields[0].init.properties.filter(item => item.type === 'Property' && item.kind === 'init'
          && item.computed && !item.method && item.value.type === 'Literal'
          && aliases.get(string(item.key)) === item.value.value);
        for (const item of matching) if (matching.filter(other => string(other.key) === string(item.key)).length === 1) {
          migrationRanges.set(`${item.key.start}:${item.key.end}`, 'Historical diagnostic alias');
        }
      }
    }
  }
  const found = [];
  const strings = collectStrings ? new Set() : null;
  function walk(node, currentFunction = '', parent = null) {
    if (!node || typeof node !== 'object' || !node.type) return;
    if (node.type === 'FunctionDeclaration') currentFunction = node.id?.name || '';
    const value = string(node);
    if (strings && typeof value === 'string') strings.add(value);
    if (typeof value === 'string' && value.toLowerCase().includes(legacy)) {
      found.push({ start: node.start, end: node.end, line: node.loc.start.line,
        column: node.loc.start.column + 1, value, currentFunction,
        historicalImageArgument: currentFunction === 'lingerNormalizeImageUris'
          && parent?.type === 'CallExpression' && parent.arguments[0] === node
          && parent.callee.type === 'MemberExpression' && !parent.callee.computed
          && parent.callee.property.name === 'split' });
    }
    for (const [key, child] of Object.entries(node)) {
      if (key === 'loc') continue;
      if (Array.isArray(child)) child.forEach(item => walk(item, currentFunction, node));
      else if (child && typeof child === 'object') walk(child, currentFunction, node);
    }
  }
  walk(tree);
  // Keep the largest wholly static expression at each location; do not alter shared table entries.
  found.sort((a, b) => a.start - b.start || b.end - a.end);
  const candidates = [], exemptions = [];
  let coveredThrough = -1;
  for (const item of found) {
    if (item.start < coveredThrough) continue;
    coveredThrough = item.end;
    const migrationReason = migrationRanges.get(`${item.start}:${item.end}`);
    if (migrationReason) {
      exemptions.push({ ...item, reason: migrationReason });
    } else if (['frontend/assets/AppShell-BD2qs8dX.js', '.linger-reference/frontend-src/assets/AppShell-BD2qs8dX.js'].includes(relativeFile)
      && item.historicalImageArgument && item.value === legacy + '-local-image://') {
      exemptions.push({ ...item, reason: 'Historical image URI' });
    } else if (['BaseTooltip-BlQKuGEo.js', 'ChatRoomPanel-DVDBxKCU.js'].includes(path.basename(file)) && item.value === legacy + 'sysa') {
      exemptions.push({ ...item, reason: 'External system-message public_id' });
    } else {
      candidates.push({ ...item, replacement: renameProjectValue(item.value) });
    }
  }
  return { obfuscated, candidates, exemptions, ...(strings ? { strings: [...strings] } : {}) };
}
function rewrite(source, candidates) {
  for (const item of [...candidates].sort((a, b) => b.start - a.start)) {
    source = source.slice(0, item.start) + JSON.stringify(item.replacement) + source.slice(item.end);
  }
  return source;
}
module.exports = { analyze, renameProjectValue, rewrite };
