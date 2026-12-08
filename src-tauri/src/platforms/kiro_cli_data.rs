//! Read documented CLI catalog and /usage output; no model prompt is submitted.
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use serde_json::{json, Value};

fn run(args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("kiro-cli");
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)] {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().map_err(|_| "Kiro CLI 未安装或无法启动".to_string())?;
    let started = Instant::now();
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() { break; }
        if started.elapsed() > Duration::from_secs(20) {
            let _ = child.kill(); let _ = child.wait();
            return Err("Kiro CLI 数据读取超时".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() { return Err("Kiro CLI 无法读取账户数据，请检查登录状态".into()); }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn parse_models(text: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(text.trim()).map_err(|_| "Kiro 模型清单格式无法识别".to_string())?;
    let rows = value["models"].as_array().ok_or("Kiro 未提供模型清单")?;
    let models = rows.iter().filter_map(|row| {
        let id = row["model_id"].as_str().filter(|s| !s.is_empty())?;
        Some(json!({"id":id,"name":row["model_name"].as_str().unwrap_or(id),"label":row["model_name"].as_str().unwrap_or(id)}))
    }).collect::<Vec<_>>();
    if models.is_empty() { return Err("Kiro 未提供可用模型".into()); }
    Ok(json!({"ok":true,"engine":"kiro","model":value["default_model"],"models":models,"modes":[],"efforts":[]}))
}

pub fn models() -> Result<Value, String> {
    static CACHE: OnceLock<Mutex<Option<(Instant, Value)>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(|| Mutex::new(None)).lock().map_err(|e| e.to_string())?;
    if let Some((at, value)) = cache.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(60)) { let _ = at; return Ok(value.clone()); }
    let value = parse_models(&run(&["chat", "--agent-engine", "v2", "--list-models", "--format", "json"])?)?;
    *cache = Some((Instant::now(), value.clone()));
    Ok(value)
}

fn parse_usage(text: &str) -> Result<Value, String> {
    let header = text.lines().find(|line| line.contains("resets on")).ok_or("Kiro 未返回用量周期")?;
    let parts = header.split('|').map(str::trim).collect::<Vec<_>>();
    let reset = parts.iter().find_map(|part| part.strip_prefix("resets on ")).unwrap_or("");
    let credit = text.lines().find(|line| line.trim_start().starts_with("Credits (")).ok_or("Kiro 未返回 Credits 用量")?;
    let inside = credit.split_once('(').and_then(|(_, tail)| tail.split_once(')')).map(|(v,_)|v).ok_or("Kiro Credits 格式无法识别")?;
    let (used, rest) = inside.split_once(" of ").ok_or("Kiro Credits 格式无法识别")?;
    let number = |s: &str| s.replace(',', "").parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0);
    let used = number(used.trim()).ok_or("Kiro 已用 Credits 无效")?;
    let limit = number(rest.split_whitespace().next().unwrap_or("")).filter(|n| *n > 0.0).ok_or("Kiro Credits 上限无效")?;
    Ok(json!({"ok":true,"engine":"kiro","plan":parts.last().copied().unwrap_or("Kiro CLI"),"used":used,"limit":limit,
        "usedPercent":(used/limit*100.0).clamp(0.0,100.0),"resetsAtLabel":reset,"updatedAt":crate::store::now_ms(),"error":null}))
}

pub fn usage() -> Result<Value, String> {
    parse_usage(&run(&["chat", "--agent-engine", "v2", "--no-interactive", "--agent", "linger", "/usage"])?)
}

#[cfg(test)] mod tests {
    use super::*;
    #[test]
    #[ignore = "Reads installed Kiro CLI model metadata; sends no model prompts"]
    fn installed_kiro_compose_catalog_matches_native_cli() {
        let raw:Value=serde_json::from_str(&run(&["chat","--agent-engine","v2","--list-models","--format","json"]).unwrap()).unwrap();
        let catalog=parse_models(&raw.to_string()).unwrap();
        assert_eq!(catalog["model"],raw["default_model"]);
        let native=raw["models"].as_array().unwrap();
        let rows=catalog["models"].as_array().unwrap();
        assert_eq!(rows.len(),native.len());
        for (row,actual) in rows.iter().zip(native){assert_eq!(row["id"],actual["model_id"]);assert_eq!(row["label"],actual["model_name"]);}
        assert_eq!(catalog["efforts"],json!([]));assert_eq!(catalog["modes"],json!([]));
        println!("Kiro native models: {}; names/order/default match; no prompts sent",rows.len());
    }
    #[test] fn kiro_usage_preserves_real_zero_and_exhaustion_and_rejects_missing_data() {
        for (used, percent) in [("0.00", 0.0),("2000.00",100.0)] {
            let value=parse_usage(&format!("Estimated Usage | resets on 2026-11-01 | KIRO PRO+\nCredits ({used} of 2000 covered in plan), {percent}%\nAdditional credits:")).unwrap();
            assert_eq!(value["usedPercent"],percent); assert_eq!(value["resetsAtLabel"],"2026-11-01");
        }
        assert!(parse_usage("not logged in").is_err());
    }
    #[test] fn kiro_catalog_uses_cli_ids_and_default() {
        let value=parse_models(r#"{"models":[{"model_id":"actual-model","model_name":"Actual"}],"default_model":"actual-model"}"#).unwrap();
        assert_eq!(value["model"],"actual-model"); assert_eq!(value["models"][0]["id"],"actual-model");
        assert!(parse_models("{}").is_err());
    }
}
