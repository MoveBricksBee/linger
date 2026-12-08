//! Portable output files. Only explicitly published links/attachments are cached;
//! readers accept an opaque content ID, never an arbitrary filesystem path.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const MAX_BYTES: u64 = 128 * 1024 * 1024;
pub const PREFIX: &str = "/__linger_artifacts/";
static ROOT: OnceLock<PathBuf> = OnceLock::new();
#[cfg(test)]
thread_local! { static TEST_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) }; }
fn root() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(root) = TEST_ROOT.with(|root| root.borrow().clone()) {
        return Some(root);
    }
    ROOT.get().cloned()
}
#[cfg(test)]
pub(crate) fn with_test_root<T>(path: &Path, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_ROOT.with(|root| *root.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(TEST_ROOT.with(|root| root.replace(Some(path.to_owned()))));
    run()
}
pub fn init(data_dir: &Path) {
    let _ = ROOT.set(data_dir.join("artifacts"));
}

fn mime(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "md" | "markdown" | "mdown" | "mkd" => "text/markdown",
        "txt" | "py" | "js" | "ts" | "rs" | "css" | "xml" | "log" | "yml" | "yaml" | "toml"
        | "sh" => "text/plain",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "doc" => "application/msword",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn decode(s: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let h = (bytes.next()? as char).to_digit(16)?;
            let l = (bytes.next()? as char).to_digit(16)?;
            out.push((h * 16 + l) as u8);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

fn publish(root: &Path, name: &str, bytes: &[u8]) -> Option<String> {
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("output.bin");
    let mut hash = Sha256::new();
    hash.update(name.as_bytes());
    hash.update([0]);
    hash.update(bytes);
    let id = format!("{:x}", hash.finalize());
    fs::create_dir_all(root).ok()?;
    let path = root.join(&id);
    if !path.is_file() {
        write_once(&path, bytes)?;
    }
    let meta = root.join(format!("{id}.json"));
    if !meta.is_file() {
        write_once(
            &meta,
            json!({"name":name,"mime":mime(name),"size":bytes.len()})
                .to_string()
                .as_bytes(),
        )?;
    }
    Some(format!("{PREFIX}{id}/{}", encode(name)))
}

fn write_once(path: &Path, bytes: &[u8]) -> Option<()> {
    let temp = path.with_extension(crate::store::gen_id("artifact-tmp-"));
    fs::write(&temp, bytes).ok()?;
    if fs::rename(&temp, path).is_err() {
        let _ = fs::remove_file(&temp);
        if !path.is_file() {
            return None;
        }
    }
    Some(())
}

pub(crate) fn local_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim().trim_start_matches('<').trim_end_matches('>');
    if raw.starts_with(PREFIX) {
        return None;
    }
    let raw = decode(raw.strip_prefix("file://").unwrap_or(raw))?;
    let raw = if raw.starts_with('/') && raw.as_bytes().get(2) == Some(&b':') {
        &raw[1..]
    } else {
        &raw
    };
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        None
    }
}

fn publish_path(root: &Path, raw: &str) -> Option<String> {
    publish_path_in(root, raw, None)
}

fn publish_path_in(root: &Path, raw: &str, workspace: Option<&Path>) -> Option<String> {
    let path = local_path(raw).or_else(|| {
        let raw = decode(raw.trim().trim_start_matches('<').trim_end_matches('>'))?;
        // Relative links belong to the conversation workspace, never the app's cwd.
        if raw.is_empty()
            || raw.contains(':')
            || raw.starts_with(['#', '?'])
            || Path::new(&raw).has_root()
        {
            return None;
        }
        let workspace = workspace.filter(|path| path.is_absolute())?;
        Some(workspace.join(raw))
    })?;
    publish_file(root, &path, None)
}

fn publish_file(root: &Path, path: &Path, expected_hash: Option<&str>) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() || file.metadata().ok()?.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if expected_hash.is_some_and(|expected| format!("{:x}", Sha256::digest(&bytes)) != expected) {
        return None;
    }
    let link = publish(root, path.file_name()?.to_str()?, &bytes)?;
    // Keep local provenance separately so phone metadata never exposes host paths.
    if let Some(source) = fs::canonicalize(path)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
    {
        let id = link.strip_prefix(PREFIX)?.split('/').next()?;
        let _ = write_once(
            &root.join(format!("{id}.source.json")),
            json!(source).to_string().as_bytes(),
        );
    }
    Some(link)
}

pub(crate) fn publish_goal_outputs(
    workspace: &Path, outputs: &[String], expected_hash: &str,
) -> Result<Vec<(String, String)>, String> {
    if outputs.is_empty() { return Ok(vec![]); }
    let workspace = workspace.canonicalize().map_err(|error| error.to_string())?;
    let snapshot = crate::session_autonomy::snapshot_artifacts(&workspace, outputs)?;
    if snapshot.hash != expected_hash { return Err("交付产物已变化，请重新检查结果".into()); }
    let root = root().ok_or("产物缓存尚未就绪")?;
    let mut published = vec![];
    for (relative, hash) in snapshot.files {
        let path = Path::new(&relative);
        // The snapshot also contains the rest of the project for tamper checking.
        if hash.is_empty() || !outputs.iter().any(|output| path.starts_with(Path::new(output))) { continue; }
        let file = workspace.join(path).canonicalize().map_err(|_| "交付文件已移除，请重新检查结果")?;
        if !file.starts_with(&workspace) { return Err("交付文件已离开项目范围".into()); }
        let link = publish_file(&root, &file, Some(&hash)).ok_or("交付文件已变化或无法发布，请重新检查结果")?;
        published.push((relative, link));
    }
    Ok(published)
}

/// Rewrite Markdown destinations, preserving prose and code examples. Balanced
/// parentheses and angle-wrapped paths support spaces and Chinese filenames.
fn enrich_at(root: &Path, body: &str) -> String {
    enrich_in(root, body, None)
}

fn enrich_in(root: &Path, body: &str, workspace: Option<&Path>) -> String {
    let mut out = String::new();
    let mut fenced = false;
    let mut fence_char = b'`';
    for line in body.split_inclusive('\n') {
        let trim = line.trim_start();
        if trim.starts_with("```") || trim.starts_with("~~~") {
            if !fenced {
                fenced = true;
                fence_char = trim.as_bytes()[0];
            } else if trim.as_bytes()[0] == fence_char {
                fenced = false;
            }
            out.push_str(line);
            continue;
        }
        if fenced {
            out.push_str(line);
            continue;
        }
        let bytes = line.as_bytes();
        let mut pos = 0;
        let mut copied = 0;
        let mut inline_ticks = 0;
        while pos < bytes.len() {
            if bytes[pos] == b'`' {
                let count = bytes[pos..].iter().take_while(|b| **b == b'`').count();
                if inline_ticks == 0 {
                    inline_ticks = count;
                } else if inline_ticks == count {
                    inline_ticks = 0;
                }
                pos += count;
                continue;
            }
            if inline_ticks == 0 && bytes[pos] == b'[' && (pos == 0 || bytes[pos - 1] != b'\\') {
                if let Some(label_end) = line[pos..].find("](") {
                    let start = pos + label_end + 2;
                    let mut end = start;
                    let mut depth = 1;
                    while end < bytes.len() {
                        match bytes[end] {
                            b'(' => depth += 1,
                            b')' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        end += 1;
                    }
                    if depth == 0 {
                        let raw = &line[start..end];
                        let url = if raw.starts_with(PREFIX) {
                            let id = raw[PREFIX.len()..].split('/').next().unwrap_or("");
                            (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                                .then(|| raw.to_owned())
                        } else if let Some((declared_mime, _)) = raw
                            .strip_prefix("data:")
                            .and_then(|s| s.split_once(";base64,"))
                        {
                            let label = line[pos + 1..start - 2]
                                .chars()
                                .take(100)
                                .collect::<String>();
                            publish_base64_at(
                                root,
                                raw,
                                declared_mime,
                                if label.is_empty() { "output" } else { &label },
                            )
                        } else {
                            publish_path_in(root, raw, workspace)
                        };
                        if let Some(url) = url {
                            // Images become output links; the shared viewer supplies
                            // their thumbnail and full-size/download actions.
                            let begin = if pos > 0 && bytes[pos - 1] == b'!' {
                                pos - 1
                            } else {
                                pos
                            };
                            out.push_str(&line[copied..begin]);
                            out.push_str(&line[pos..start]);
                            out.push_str(&url);
                            out.push(')');
                            copied = end + 1;
                        }
                        pos = end + 1;
                        continue;
                    }
                }
            }
            pos += 1;
        }
        out.push_str(&line[copied..]);
    }
    out
}

pub fn enrich(body: &str) -> String {
    enrich_with_workspace(body, None)
}

/// Common assistant-output boundary for every client. Only explicit destinations
/// are cached; user prompts, code samples and unrelated JSON remain untouched.
pub fn enrich_with_workspace(body: &str, workspace: Option<&Path>) -> String {
    root()
        .map(|root| enrich_in(&root, body, workspace))
        .unwrap_or_else(|| body.to_owned())
}

pub fn body_with_images(body: &str, images: &[Value]) -> String {
    let mut body = enrich(body);
    let mut embedded = Vec::new();
    for image in images {
        let path = image.as_str().or_else(|| image["path"].as_str());
        if let Some(path) = path {
            if let Some(url) = root().and_then(|root| publish_path(&root, path)) {
                let id = url.split('/').nth(2).unwrap_or("");
                if !body.contains(id) {
                    body.push_str(&format!("\n\n[查看图片]({url})"));
                }
                continue;
            }
            if let Some(image) = crate::wait::load_cursor_image(path) {
                embedded.push(image);
            } else if image.is_object() {
                embedded.push(image.clone());
            }
        } else {
            embedded.push(image.clone());
        }
    }
    enrich(&crate::wait::markdown_body_with_images(&body, &embedded))
}

/// Only typed, public output blocks are inspected. Text is never parsed as
/// instructions/JSON, and reasoning fields are never traversed.
pub fn output_links(value: &Value) -> String {
    let Some(root) = root() else {
        return String::new();
    };
    let mut links = Vec::new();
    output_links_at(&root, value, 0, &mut links);
    links.dedup();
    links.join("\n\n")
}

pub(crate) fn append_unique_links(body: &mut String, links: &str) {
    for link in links.split("\n\n").filter(|link| !link.is_empty()) {
        if !body.contains(link) {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(link);
            body.push_str("\n\n");
        }
    }
}

fn output_links_at(root: &Path, value: &Value, depth: usize, links: &mut Vec<String>) {
    if depth > 4 || links.len() >= 64 {
        return;
    }
    if let Some(blocks) = value.as_array() {
        for block in blocks.iter().take(64) {
            output_links_at(root, block, depth + 1, links);
        }
        return;
    }
    let block = value;
    let kind = block["type"].as_str().unwrap_or("");
    // MCP result envelopes and ACP ToolCallContent are public content only.
    if kind.is_empty() || kind == "content" {
        if block["content"].is_array() || block["content"].is_object() {
            output_links_at(root, &block["content"], depth + 1, links);
        }
        return;
    }
    if matches!(kind, "image" | "input_image" | "audio" | "input_audio") {
        let raw = block["image_url"]
            .as_str()
            .or_else(|| block["image_url"]["url"].as_str())
            .or_else(|| block["data"].as_str())
            .or_else(|| block["input_audio"]["data"].as_str())
            .unwrap_or("");
        let mime = raw
            .strip_prefix("data:")
            .and_then(|r| r.split_once(";base64,").map(|v| v.0))
            .or_else(|| block["mimeType"].as_str())
            .or_else(|| block["mime_type"].as_str())
            .unwrap_or(if kind.contains("audio") {
                "audio/wav"
            } else {
                "image/png"
            });
        if let Some(url) = publish_base64_at(
            root,
            raw,
            mime,
            &format!(
                "output-{}.{}",
                links.len() + 1,
                mime_extension(mime).unwrap_or("bin")
            ),
        ) {
            links.push(format!("[查看产物]({url})"));
        }
    } else if kind == "resource_link" {
        if let Some(url) = block["uri"]
            .as_str()
            .and_then(|path| publish_path(root, path))
        {
            links.push(format!("[查看产物]({url})"));
        }
    } else if kind == "resource" {
        let resource = &block["resource"];
        if let Some(raw) = resource["blob"].as_str() {
            let name = resource["uri"]
                .as_str()
                .unwrap_or("output.bin")
                .rsplit('/')
                .next()
                .unwrap_or("output.bin");
            if let Some(url) = publish_base64_at(
                root,
                raw,
                resource["mimeType"]
                    .as_str()
                    .unwrap_or("application/octet-stream"),
                name,
            ) {
                links.push(format!("[查看产物]({url})"));
            }
        } else if let Some(text) = resource["text"].as_str() {
            let name = resource["uri"]
                .as_str()
                .unwrap_or("output.txt")
                .rsplit('/')
                .next()
                .unwrap_or("output.txt");
            let name = name_for_mime(
                &decode(name).unwrap_or_else(|| name.to_owned()),
                resource["mimeType"].as_str().unwrap_or("text/plain"),
            );
            if let Some(url) = publish(root, &name, text.as_bytes()) {
                links.push(format!("[查看产物]({url})"));
            }
        }
    }
}

fn mime_extension(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "application/pdf" => "pdf",
        "text/html" => "html",
        "text/plain" => "txt",
        "text/markdown" => "md",
        "text/csv" => "csv",
        "text/tab-separated-values" => "tsv",
        "application/json" => "json",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        _ => return None,
    })
}

pub fn publish_base64(raw: &str, declared_mime: &str, name: &str) -> Option<String> {
    publish_base64_at(&root()?, raw, declared_mime, name)
}

fn publish_base64_at(root: &Path, raw: &str, declared_mime: &str, name: &str) -> Option<String> {
    if raw.len() as u64 > MAX_BYTES * 4 / 3 + 512 {
        return None;
    }
    let raw = if raw.starts_with("data:") {
        raw.split_once(";base64,")?.1
    } else {
        raw
    };
    let bytes = STANDARD.decode(raw).ok()?;
    let name = name_for_mime(name, declared_mime);
    publish(root, &name, &bytes)
}

fn name_for_mime(name: &str, declared_mime: &str) -> String {
    if mime(name) == "application/octet-stream" {
        mime_extension(declared_mime)
            .map(|ext| format!("{name}.{ext}"))
            .unwrap_or_else(|| name.to_owned())
    } else {
        name.to_owned()
    }
}

pub fn read(id: &str) -> Result<Value, String> {
    read_at(&root().ok_or("产物缓存尚未就绪")?, id)
}
fn read_at(root: &Path, id: &str) -> Result<Value, String> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("无效的产物编号".into());
    }
    let mut meta: Value = serde_json::from_slice(
        &fs::read(root.join(format!("{id}.json"))).map_err(|_| "产物文件已不可用")?,
    )
    .map_err(|e| e.to_string())?;
    let file = fs::File::open(root.join(id)).map_err(|_| "产物文件已不可用")?;
    if file.metadata().map_err(|e| e.to_string())?.len() > MAX_BYTES {
        return Err("产物超过 128 MB".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("产物超过 128 MB".into());
    }
    meta["data"] = json!(STANDARD.encode(bytes));
    Ok(meta)
}

#[tauri::command]
pub async fn read_artifact(id: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || read(&id))
        .await
        .map_err(|e| e.to_string())?
}

/// Desktop-only path lookup; do not include host paths in mobile metadata.
#[tauri::command]
pub async fn artifact_file_path(id: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        artifact_reveal_path(ROOT.get().ok_or("产物缓存尚未就绪")?, &id)
            .map(|path| path.to_string_lossy().into_owned())
    }).await.map_err(|e| e.to_string())?
}

/// Register a file selected in the desktop, or already verified against a bound
/// mirror record. Mobile callers only receive the opaque cached reference.
pub(crate) fn preview_local(path: &str) -> Result<Value, String> {
    let root = root().ok_or("文件预览缓存尚未就绪")?;
    let url = publish_path(&root, path).ok_or("文件不存在、无法读取或超过 128 MB")?;
    let id = url.strip_prefix(PREFIX).and_then(|s| s.split('/').next()).ok_or("文件预览编号无效")?;
    let mut meta: Value = serde_json::from_slice(&fs::read(root.join(format!("{id}.json"))).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    meta["id"] = json!(id);
    meta["url"] = json!(url);
    Ok(meta)
}

#[tauri::command]
pub async fn preview_local_file(path: String) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || preview_local(&path)).await.map_err(|e|e.to_string())?
}

// Only cached files can be handed to the OS association. Never accept
// a caller-supplied path or expose this desktop operation through mobile HTTP.
fn artifact_open_path(root: &Path, id: &str) -> Result<PathBuf, String> {
    let value = read_at(root, id)?;
    let name = value["name"].as_str().unwrap_or("");
    let extension = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if extension.len() > 20 || !extension.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err("文件扩展名无法用于默认程序打开，请下载原文件".into());
    }
    if matches!(
        extension.as_str(),
        "exe"
            | "com"
            | "bat"
            | "cmd"
            | "ps1"
            | "vbs"
            | "vbe"
            | "js"
            | "jse"
            | "wsf"
            | "wsh"
            | "scr"
            | "msi"
            | "msp"
            | "lnk"
            | "url"
            | "hta"
            | "cpl"
            | "reg"
            | "sh"
            | "py"
            | "jar"
            | "application"
            | "appref-ms"
    ) {
        return Err("此类型请下载后选择编辑或运行工具".into());
    }
    materialize_artifact(root, id, &value)
}

fn materialize_artifact(root: &Path, id: &str, value: &Value) -> Result<PathBuf, String> {
    let original = value["name"].as_str().unwrap_or("output.bin");
    let name: String = original
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("output.bin")
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim_end_matches(['.', ' ']);
    // Prefix also handles Windows reserved device names and empty basenames.
    let name = format!("产物-{}", if name.is_empty() { "output.bin" } else { name });
    let dir = root.join("opened").join(id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Keep edits made through earlier versions' generic cache filenames.
    if let Some(extension) = original.rsplit('.').next().filter(|ext| {
        !ext.is_empty() && ext.len() <= 20 && ext.bytes().all(|c| c.is_ascii_alphanumeric())
    }) {
        let legacy = dir.join(format!("产物.{}", extension.to_ascii_lowercase()));
        if legacy.is_file() {
            return Ok(legacy);
        }
    }
    let path = dir.join(name);
    if !path.exists() {
        let bytes = STANDARD
            .decode(value["data"].as_str().ok_or("文档内容不可用")?)
            .map_err(|e| e.to_string())?;
        let temporary = dir.join(crate::store::gen_id("opening-"));
        fs::write(&temporary, bytes).map_err(|e| e.to_string())?;
        if let Err(error) = fs::rename(&temporary, &path) {
            let _ = fs::remove_file(&temporary);
            if !path.exists() {
                return Err(error.to_string());
            }
        }
    }
    Ok(path)
}

fn artifact_reveal_path(root: &Path, id: &str) -> Result<PathBuf, String> {
    let value = read_at(root, id)?; // Validate the opaque ID before any path joins.
    let source = fs::read(root.join(format!("{id}.source.json")))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PathBuf>(&bytes).ok());
    if let Some(path) = source.filter(|p| p.is_absolute() && p.is_file()) {
        // Explorer does not understand the Windows extended-length path prefix.
        #[cfg(windows)]
        if let Some(raw) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            return Ok(PathBuf::from(
                raw.strip_prefix(r"UNC\")
                    .map(|s| format!(r"\\{s}"))
                    .unwrap_or_else(|| raw.to_owned()),
            ));
        }
        return Ok(path);
    }
    materialize_artifact(root, id, &value)
}

#[tauri::command]
pub async fn reveal_artifact(app: tauri::AppHandle, id: String) -> Result<(), String> {
    let path = tauri::async_runtime::spawn_blocking(move || {
        artifact_reveal_path(ROOT.get().ok_or("产物缓存尚未就绪")?, &id)
    })
    .await
    .map_err(|e| e.to_string())??;
    crate::commands::linger_show_in_folder(app, path.to_string_lossy().into_owned())?;
    Ok(())
}

#[tauri::command]
pub async fn open_artifact(app: tauri::AppHandle, id: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let path = tauri::async_runtime::spawn_blocking(move || {
        artifact_open_path(ROOT.get().ok_or("产物缓存尚未就绪")?, &id)
    })
    .await
    .map_err(|e| e.to_string())??;
    app.opener()
        .open_path(path.to_string_lossy().to_string(), None::<&str>)
        .map_err(|e| format!("无法使用默认程序打开，请检查本机文件关联：{e}"))
}

pub fn repair(store: &crate::store::Store) -> Result<bool, String> {
    store.mutate_sessions_if_dirty(|data| {
        let mut dirty = false;
        for session in &mut data.sessions {
            for message in &mut session.messages {
                if message.role != "assistant" {
                    continue;
                }
                let body = enrich_with_workspace(
                    &message.body,
                    session.workspace.as_deref().map(Path::new),
                );
                if body != message.body {
                    message.body = body;
                    dirty = true;
                }
            }
        }
        (dirty, dirty)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_client_uses_the_same_assistant_output_boundary() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-common-output-"));
        let workspace = dir.join("project");
        fs::create_dir_all(workspace.join("exports")).unwrap();
        fs::write(workspace.join("exports/report.md"), "# 可交付文档").unwrap();
        let cache = dir.join("cache");
        with_test_root(&cache, || {
            let store = crate::store::Store::load(dir.join("store"));
            let body = "[报告](exports/report.md)\n\n![预览](data:image/png;base64,aGVsbG8=)";
            for (index, id) in [
                "cursor-composer",
                "mcp-1-1",
                "chatgpt-1",
                "claude-1",
                "kiro-1",
                "grok-1",
                "grokbot-1",
                "antigravity-1",
            ]
            .iter()
            .enumerate()
            {
                store.op_upsert_empty_session(id).unwrap();
                store
                    .mutate_sessions(|data| {
                        data.sessions
                            .iter_mut()
                            .find(|s| s.id == *id)
                            .unwrap()
                            .workspace = Some(workspace.to_string_lossy().into())
                    })
                    .unwrap();
                store
                    .op_append_message(id, "user".into(), body.into(), false)
                    .unwrap();
                match index % 3 {
                    0 => {
                        store
                            .op_append_message(id, "assistant".into(), body.into(), false)
                            .unwrap();
                    }
                    1 => {
                        store
                            .op_append_message_unless(
                                id,
                                "assistant".into(),
                                body.into(),
                                false,
                                |_, _| false,
                            )
                            .unwrap();
                    }
                    _ => {
                        store.op_settle_turn_assistant(id, body.into()).unwrap();
                    }
                }
                let messages = store.read(|data| {
                    data.sessions
                        .sessions
                        .iter()
                        .find(|s| s.id == *id)
                        .unwrap()
                        .messages
                        .clone()
                });
                assert_eq!(
                    messages[0].body, body,
                    "user attachments must remain sendable"
                );
                let output = &messages[1].body;
                assert_eq!(output.matches(PREFIX).count(), 2, "{id}: {output}");
                assert!(!output.contains("data:image/") && !output.contains("!["));
                assert_eq!(store.assistant_output(id, output), *output);
                for link in output.split(PREFIX).skip(1) {
                    assert!(read(link.split('/').next().unwrap()).is_ok());
                }
            }
            // Repair a pre-existing client reply without changing identity or user content.
            let before = store.read(|data| data.sessions.sessions[0].messages[1].clone());
            store
                .mutate_sessions(|data| data.sessions[0].messages[1].body = body.into())
                .unwrap();
            assert!(repair(&store).unwrap());
            let repaired = store.read(|data| data.sessions.sessions[0].messages[1].clone());
            assert_eq!(repaired.id, before.id);
            assert_eq!(repaired.ts, before.ts);
            assert_eq!(repaired.extra, before.extra);
            assert_eq!(repaired.body, before.body);
            assert!(!repair(&store).unwrap());
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shared_typed_adapter_accepts_public_mcp_and_acp_content_only() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-typed-output-"));
        with_test_root(&dir, || {
            let image = json!({"type":"image","mimeType":"image/png","data":"aW1hZ2U="});
            let value = json!({"content":[
                {"type":"content","content":image},
                {"type":"audio","mime_type":"audio/mpeg","data":"YXVkaW8="},
                {"type":"resource","resource":{"uri":"memory:///报告.md","mimeType":"text/markdown","text":"# 文档"}},
                {"type":"reasoning","content":[image]},
                {"type":"text","text":image.to_string()}
            ],"reasoning":[image]});
            let links = output_links(&value);
            assert_eq!(links.matches(PREFIX).count(), 3);
            let files = links
                .split(PREFIX)
                .skip(1)
                .map(|s| read(s.split('/').next().unwrap()).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(files[0]["mime"], "image/png");
            assert_eq!(files[1]["mime"], "audio/mpeg");
            assert_eq!(files[2]["name"], "报告.md");
            assert_eq!(
                STANDARD.decode(files[2]["data"].as_str().unwrap()).unwrap(),
                "# 文档".as_bytes()
            );
            assert!(
                output_links(&json!({"rawInput":{"content":[image]},"thought":[image]})).is_empty()
            );
            assert!(output_links(&json!(value.to_string())).is_empty());
            assert!(!files.iter().any(|file| file.get("source").is_some()));
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn inline_outputs_are_portable_idempotent_and_leave_code_and_remote_links_alone() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-inline-output-"));
        with_test_root(&dir, || {
            let image = "![截图](data:image/png;base64,aGVsbG8=)";
            let body = format!("{image}\n`{image}`\n```md\n{image}\n```\n[web](https://example.invalid/image.png)\n[anchor](#section)\n![bad](data:image/png;base64,%%%)");
            let output = enrich(&body);
            assert_eq!(output.matches(PREFIX).count(), 1);
            assert!(output.contains(&format!("`{image}`")));
            assert!(output.contains("https://example.invalid/image.png"));
            assert!(output.contains("![bad](data:image/png;base64,%%%)"));
            assert_eq!(enrich(&output), output);
            let link = output.lines().next().unwrap();
            assert_eq!(enrich(&format!("!{link}")), link);
            let attachment = body_with_images(
                "正文",
                &[json!({"name":"附件.png","mimeType":"image/png","data":"aGVsbG8="})],
            );
            assert_eq!(attachment.matches(PREFIX).count(), 1);
            assert!(!attachment.contains("base64"));
        });
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn reveal_uses_original_file_and_falls_back_to_named_cache() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-reveal-"));
        fs::create_dir_all(&root).unwrap();
        let original = root.join("源文件 (测试).md");
        fs::write(&original, b"original bytes").unwrap();
        let cache = root.join("cache");
        let link = publish_path(&cache, original.to_str().unwrap()).unwrap();
        let id = link.split('/').nth(2).unwrap();
        let revealed = artifact_reveal_path(&cache, id).unwrap();
        assert_eq!(
            fs::canonicalize(revealed).unwrap(),
            fs::canonicalize(&original).unwrap()
        );
        assert!(read_at(&cache, id).unwrap().get("source").is_none());
        fs::remove_file(&original).unwrap();
        let fallback = artifact_reveal_path(&cache, id).unwrap();
        assert_eq!(fallback.file_name().unwrap(), "产物-源文件 (测试).md");
        assert_eq!(fs::read(&fallback).unwrap(), b"original bytes");
        assert_eq!(artifact_open_path(&cache, id).unwrap(), fallback);
        fs::write(&fallback, b"local edits").unwrap();
        assert_eq!(
            fs::read(artifact_reveal_path(&cache, id).unwrap()).unwrap(),
            b"local edits"
        );
        // Revealing a script or extensionless file must never need to execute it.
        for name in ["script.ps1", "LICENSE", "CON", "../bad:name.txt"] {
            let link = publish(&cache, name, b"cached bytes").unwrap();
            let path = artifact_reveal_path(&cache, link.split('/').nth(2).unwrap()).unwrap();
            assert!(path.starts_with(cache.join("opened")));
            assert_eq!(fs::read(path).unwrap(), b"cached bytes");
        }
        assert!(artifact_reveal_path(&cache, "../sessions.json").is_err());
        let legacy = fallback.parent().unwrap().join("产物.md");
        fs::write(&legacy, b"previous version edits").unwrap();
        assert_eq!(artifact_reveal_path(&cache, id).unwrap(), legacy);
        assert_eq!(artifact_open_path(&cache, id).unwrap(), legacy);
        assert_eq!(fs::read(legacy).unwrap(), b"previous version edits");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_open_preserves_extension_bytes_and_rejects_other_paths() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-word-"));
        for name in [
            "../测试.DOC",
            "测试.docx",
            "表格.xlsx",
            "演示.pptx",
            "报告.pdf",
            "图片.png",
            "音乐.mp3",
            "附件.zip",
            "设计.psd",
            "说明.md",
            "数据.csv",
            "配置.json",
        ] {
            let link = publish(&root, name, b"word bytes").unwrap();
            let id = link.split('/').nth(2).unwrap();
            let path = artifact_open_path(&root, id).unwrap();
            assert!(path.starts_with(root.join("opened").join(id)));
            assert_eq!(fs::read(&path).unwrap(), b"word bytes");
            fs::write(&path, b"local edits").unwrap();
            assert_eq!(
                fs::read(artifact_open_path(&root, id).unwrap()).unwrap(),
                b"local edits"
            );
        }
        let other = publish(&root, "program.exe", b"no").unwrap();
        assert!(artifact_open_path(&root, other.split('/').nth(2).unwrap()).is_err());
        assert!(artifact_open_path(&root, "../sessions.json").is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn output_cache_roundtrip_code_paths_and_unavailable_files() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-artifacts-"));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("产物 (v2).txt");
        fs::write(&file, "正文<test>").unwrap();
        let link = format!("[查看](<{}>)", file.display());
        let body = format!(
            "{link}\n`{link}`\n``{link}``\n```md\n{link}\n```\n[missing]({}/missing.txt)",
            root.display()
        );
        let enriched = enrich_at(&root.join("cache"), &body);
        assert_eq!(enriched.matches(PREFIX).count(), 1);
        assert!(enriched.contains(&format!("`{link}`")));
        assert_eq!(enrich_at(&root.join("cache"), &enriched), enriched);
        let id = enriched
            .split(PREFIX)
            .nth(1)
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        fs::remove_file(&file).unwrap();
        let value = read_at(&root.join("cache"), id).unwrap();
        assert_eq!(value["name"], "产物 (v2).txt");
        assert_eq!(
            STANDARD.decode(value["data"].as_str().unwrap()).unwrap(),
            "正文<test>".as_bytes()
        );
        assert!(read_at(&root, "../sessions.json").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn output_mimes_and_immutable_revisions_are_preserved() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-artifact-types-"));
        for (name, expected) in [
            ("a.pdf", "application/pdf"),
            ("a.png", "image/png"),
            ("a.wav", "audio/wav"),
            ("a.mp4", "video/mp4"),
            (
                "a.docx",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            ),
            (
                "a.xlsx",
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            ),
            (
                "a.pptx",
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            ),
            ("a.html", "text/html"),
        ] {
            let a = publish(&root, name, b"v1").unwrap();
            let b = publish(&root, name, b"v2").unwrap();
            assert_ne!(a, b);
            assert_eq!(publish(&root, name, b"v1").unwrap(), a);
            let id = a.split('/').nth(2).unwrap();
            let value = read_at(&root, id).unwrap();
            assert_eq!(value["mime"], expected);
            assert_eq!(value["data"], "djE=");
        }
        let empty = publish(&root, "empty.txt", b"").unwrap();
        assert_eq!(
            read_at(&root, empty.split('/').nth(2).unwrap()).unwrap()["size"],
            0
        );
        assert!(read_at(&root, &"f".repeat(64)).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
