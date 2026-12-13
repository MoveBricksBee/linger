//! Read data arguments from recorded exec calls without executing JavaScript.
//! Unsupported expressions stay unknown; quoted diagnostics/comments are opaque.
use serde_json::{Map, Value};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Word(String),
    Text(String),
    P(char),
}

fn tokens(code: &str) -> Vec<Token> {
    let chars: Vec<char> = code.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if matches!(c, '\'' | '"' | '`') {
            let quote = c;
            i += 1;
            let mut json = String::from("\"");
            let mut supported = true;
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                i += 1;
                if c == quote {
                    closed = true;
                    break;
                }
                if c == '\\' {
                    let Some(&next) = chars.get(i) else {
                        break;
                    };
                    i += 1;
                    if next == '\'' || next == '`' {
                        json.push(next);
                    } else {
                        json.push('\\');
                        json.push(next);
                    }
                } else if c == '"' {
                    json.push_str("\\\"");
                } else if c == '\n' || c == '\r' {
                    if quote == '`' {
                        json.push_str(if c == '\n' { "\\n" } else { "\\r" });
                    } else {
                        supported = false;
                    }
                } else {
                    if quote == '`' && c == '$' && chars.get(i) == Some(&'{') {
                        supported = false;
                    }
                    json.push(c);
                }
            }
            json.push('"');
            if supported && closed {
                if let Ok(s) = serde_json::from_str::<String>(&json) {
                    out.push(Token::Text(s));
                    continue;
                }
            }
            out.push(Token::P('?'));
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' || c == '$' {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            out.push(Token::Word(chars[start..i].iter().collect()));
        } else {
            out.push(Token::P(c));
            i += 1;
        }
    }
    out
}

fn word(token: Option<&Token>, expected: &str) -> bool {
    matches!(token, Some(Token::Word(s)) if s == expected)
}

fn value(
    ts: &[Token],
    at: &mut usize,
    vars: &HashMap<String, Value>,
    saved: &HashMap<String, Value>,
    depth: usize,
) -> Option<Value> {
    if depth > 32 {
        return None;
    }
    let token = ts.get(*at)?;
    *at += 1;
    match token {
        Token::Text(s) => Some(Value::String(s.clone())),
        Token::Word(s) if s == "load" && ts.get(*at) == Some(&Token::P('(')) => {
            *at += 1;
            let Token::Text(key) = ts.get(*at)? else {
                return None;
            };
            *at += 1;
            if ts.get(*at) != Some(&Token::P(')')) {
                return None;
            }
            *at += 1;
            saved.get(key).cloned()
        }
        Token::Word(s) => match s.as_str() {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            "null" => Some(Value::Null),
            _ => vars
                .get(s)
                .cloned()
                .or_else(|| serde_json::from_str(s).ok()),
        },
        Token::P('{') => {
            let mut fields = Map::new();
            while ts.get(*at) != Some(&Token::P('}')) {
                let key = match ts.get(*at)? {
                    Token::Word(s) | Token::Text(s) => s.clone(),
                    _ => return None,
                };
                *at += 1;
                let field = if ts.get(*at) == Some(&Token::P(':')) {
                    *at += 1;
                    value(ts, at, vars, saved, depth + 1)?
                } else {
                    // JavaScript object shorthand is data when its variable
                    // was resolved above; unknown variables remain unknown.
                    vars.get(&key)?.clone()
                };
                fields.insert(key, field);
                if ts.get(*at) != Some(&Token::P(',')) {
                    break;
                }
                *at += 1;
            }
            if ts.get(*at) != Some(&Token::P('}')) {
                return None;
            }
            *at += 1;
            Some(Value::Object(fields))
        }
        Token::P('[') => {
            let mut items = Vec::new();
            while ts.get(*at) != Some(&Token::P(']')) {
                items.push(value(ts, at, vars, saved, depth + 1)?);
                if ts.get(*at) != Some(&Token::P(',')) {
                    break;
                }
                *at += 1;
            }
            if ts.get(*at) != Some(&Token::P(']')) {
                return None;
            }
            *at += 1;
            Some(Value::Array(items))
        }
        _ => None,
    }
}

// Accept a field's own string.replace(literal, literal) as data. Regexes,
// callbacks and JS replacement tokens need runtime evaluation; discard the
// old object for those writes so its unsent message cannot claim a thread.
fn apply_literal_replace(object: &mut Value, name: &str, key: &str, rhs: &[Token]) -> Option<()> {
    use Token::{P, Text, Word};
    let [Word(source), P('.'), Word(field), P('.'), Word(method), P('('),
        Text(find), P(','), Text(replacement), P(')'), rest @ ..] = rhs else {
        return None;
    };
    if source != name || field != key || method != "replace" || replacement.contains('$')
        || !matches!(rest.first(), None | Some(P(';'))) {
        return None;
    }
    let field = object.get_mut(key)?;
    *field = Value::String(field.as_str()?.replacen(find, replacement, 1));
    Some(())
}

// Only inspect a saved string when the exec actually invokes it. Require
// unconditional forwarding of the unchanged parameter before any other work.
// No JS is evaluated, and an optional store keeps renewals resolvable.
fn forwarded_wait(
    call: &[Token],
    vars: &HashMap<String, Value>,
    saved: &mut HashMap<String, Value>,
) -> Option<Value> {
    use Token::{P, Text, Word};
    let [Word(wait), Word(eval), P('('), Word(load), P('('), Text(key), P(')'), P(')'), P('('), args @ ..] = call else {
        return None;
    };
    if wait != "await" || eval != "eval" || load != "load" {
        return None;
    }
    let helper = tokens(saved.get(key)?.as_str()?);
    let [Word(kind), P('('), Word(param), P(')'), P('='), P('>'), P('{'), body @ .., P('}')] = helper.as_slice() else {
        return None;
    };
    if kind != "async" {
        return None;
    }
    let (save_as, body) = match body {
        [Word(store), P('('), Text(name), P(','), Word(arg), P(')'), P(';'), rest @ ..]
            if store == "store" && arg == param => (Some(name), rest),
        _ => (None, body),
    };
    let body = match body {
        [Word(kind), Word(_), P('='), rest @ ..] if kind == "const" => rest,
        _ => body,
    };
    let [Word(wait), Word(tools), P('.'), Word(method), P('('), Word(arg), P(')'), tail @ ..] = body else {
        return None;
    };
    if wait != "await" || tools != "tools" || method != "mcp__linger__wait_for_user_input"
        || arg != param || !matches!(tail.first(), None | Some(P(';'))) {
        return None;
    }
    let mut at = 0;
    let data = value(args, &mut at, vars, saved, 0);
    if let Some(name) = save_as {
        saved.remove(name);
    }
    let data = data?;
    if !data.is_object() || !matches!(&args[at..], [P(')')] | [P(')'), P(';'), ..]) {
        return None;
    }
    if let Some(name) = save_as {
        saved.insert(name.clone(), data.clone());
    }
    Some(data)
}

pub(super) fn arguments(code: &str, saved: &mut HashMap<String, Value>) -> Vec<Value> {
    let ts = tokens(code);
    let mut vars = HashMap::new();
    let mut calls = Vec::new();
    let mut nesting = 0usize;
    for (i, token) in ts.iter().enumerate() {
        match token {
            Token::P('(' | '[' | '{') => nesting += 1,
            Token::P(')' | ']' | '}') => nesting = nesting.saturating_sub(1),
            _ => {}
        }
        // A write we cannot interpret invalidates the earlier object literal.
        if let (
            Some(Token::Word(name)),
            Some(Token::P('.')),
            Some(Token::Word(key)),
            Some(Token::P('=')),
        ) = (ts.get(i), ts.get(i + 1), ts.get(i + 2), ts.get(i + 3))
        {
            // Only replay a standalone, unconditional assignment. A write in
            // a branch or callback may never have run.
            let standalone = nesting == 0 && (i == 0 || ts[i - 1] == Token::P(';'));
            if !standalone || vars.get_mut(name)
                .and_then(|object| apply_literal_replace(object, name, key, &ts[i + 4..])).is_none() {
                vars.remove(name);
            }
        }
        if let Some(Token::Word(name)) = ts.get(i) {
            if ts.get(i + 1) == Some(&Token::P('=')) && ts.get(i + 2) != Some(&Token::P('=')) {
                let mut at = i + 2;
                vars.remove(name);
                if let Some(v) = value(&ts, &mut at, &vars, saved, 0) {
                    if matches!(ts.get(at), Some(Token::P(';' | ',' | ')')) | None) {
                        vars.insert(name.clone(), v);
                    }
                }
            }
        }
        if word(ts.get(i), "store") && ts.get(i + 1) == Some(&Token::P('(')) {
            if let (Some(Token::Text(key)), Some(Token::P(','))) = (ts.get(i + 2), ts.get(i + 3)) {
                let mut at = i + 4;
                saved.remove(key);
                if let Some(v) = value(&ts, &mut at, &vars, saved, 0) {
                    if ts.get(at) == Some(&Token::P(')')) {
                        saved.insert(key.clone(), v);
                    }
                }
            }
        }
        if nesting == 0 && (i == 0 || ts[i - 1] == Token::P(';')) && word(Some(token), "await") {
            if let Some(args) = forwarded_wait(&ts[i..], &vars, saved) {
                calls.push(args);
            }
        }
        if word(ts.get(i), "tools")
            && ts.get(i + 1) == Some(&Token::P('.'))
            && word(ts.get(i + 2), "mcp__linger__wait_for_user_input")
            && ts.get(i + 3) == Some(&Token::P('('))
        {
            let mut at = i + 4;
            if let Some(v) = value(&ts, &mut at, &vars, saved, 0) {
                if v.is_object() && ts.get(at) == Some(&Token::P(')')) {
                    calls.push(v);
                }
            }
        }
    }
    calls
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn stored_wait_helper_requires_an_unconditional_call_and_unchanged_arguments() {
        let mut saved = HashMap::new();
        let invoke = "await eval(load('helper'))({message:'answer'})";
        for prefix in ["if(flag)", "args.message='changed';", "return;"] {
            let code = format!("store('helper', `async (args)=>{{{prefix}await tools.mcp__linger__wait_for_user_input(args)}}`);{invoke}");
            assert!(arguments(&code, &mut saved).is_empty());
        }
        let define = "store('helper', `async (args)=>{await tools.mcp__linger__wait_for_user_input(args)}`)";
        assert!(arguments(define, &mut saved).is_empty());
        assert!(arguments(&format!("if(flag) {invoke}"), &mut saved).is_empty());
        assert!(arguments("await eval(load('helper'))(compute())", &mut saved).is_empty());
        assert!(arguments(&format!("store('helper', other);{invoke}"), &mut saved).is_empty());
    }

    #[test]
    fn chatgpt_exec_wait_arguments_support_literals_variables_and_saved_renewals() {
        let mut saved = HashMap::new();
        let args = json!({"message":"答复\n好了", "title":"项目", "followups":["检查本轮参数", "运行推荐回归测试"]});
        assert_eq!(arguments("const args={message:'答复\\n好了',title:\"项目\",followups:['检查本轮参数','运行推荐回归测试']};store('delivery',args);const r=await tools.mcp__linger__wait_for_user_input(args);", &mut saved), vec![args.clone()]);
        assert_eq!(
            arguments(
                "await tools.mcp__linger__wait_for_user_input(load('delivery'));",
                &mut saved
            ),
            vec![args.clone()]
        );
        assert_eq!(
            arguments(
                &format!("text(await tools.mcp__linger__wait_for_user_input({args}));"),
                &mut saved
            ),
            vec![args]
        );
    }
    #[test]
    fn chatgpt_exec_diagnostics_comments_and_dynamic_arguments_are_not_evidence() {
        let mut saved = HashMap::new();
        for code in [
            "await tools.exec_command({cmd:'tools.mcp__linger__wait_for_user_input({message: \"答复\"})'});",
            "// tools.mcp__linger__wait_for_user_input({message:'答复'})",
            "/* tools.mcp__linger__wait_for_user_input({message:'答复'}) */",
            "const args={message:'答复'};args=makeOtherArgs();await tools.mcp__linger__wait_for_user_input(args);",
            "const args={message:'答复'};args.message='别的';await tools.mcp__linger__wait_for_user_input(args);",
            "const args={message:'answer'};args.message=args.message.replace(/a/g,'A');await tools.mcp__linger__wait_for_user_input(args);",
            "const args={message:'answer'};args.message=args.message.replace('a','$&a');await tools.mcp__linger__wait_for_user_input(args);",
            "const args={message:'answer'};args.message=args.message.replace('a','A') + tail;await tools.mcp__linger__wait_for_user_input(args);",
            "const args={message:'answer'};if(flag) args.message=args.message.replace('a','A');await tools.mcp__linger__wait_for_user_input(args);",
            "const args={message:'answer'};if(flag){other();args.message=args.message.replace('a','A');}await tools.mcp__linger__wait_for_user_input(args);",
            "await tools.mcp__linger__wait_for_user_input({message: compute()});",
        ] { assert!(arguments(code, &mut saved).is_empty(), "{code}"); }
    }

    #[test]
    fn chatgpt_exec_wait_preserves_markdown_backticks_and_known_shorthand() {
        let mut saved = HashMap::new();
        assert_eq!(arguments(r#"const message = `Fixed \`src/main.rs\` and 'settings'.`;
            const title = 'Fix result'; const followups = ['Verify reply routing'];
            await tools.mcp__linger__wait_for_user_input({message, title, followups});"#, &mut saved),
            vec![json!({"message":"Fixed `src/main.rs` and 'settings'.","title":"Fix result","followups":["Verify reply routing"]})]);
        assert!(arguments("await tools.mcp__linger__wait_for_user_input({message: 'known', title});", &mut saved).is_empty());
        assert!(arguments("const message = compute(); await tools.mcp__linger__wait_for_user_input({message});", &mut saved).is_empty());
    }
}
