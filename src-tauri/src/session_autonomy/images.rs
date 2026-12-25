use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path};

pub const MAX_GOAL_IMAGES_PER_ACTION: usize = 8;
pub const MAX_GOAL_IMAGES_TOTAL: usize = 32;
pub const MAX_GOAL_IMAGE_BASE64_BYTES: usize = 12 * 1024 * 1024;
const MAX_GOAL_IMAGE_NAME_LEN: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoalImage {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub sha256: String,
    pub relative_path: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub requirement_revision: u64,
    #[serde(default)]
    pub source: String,
}

impl GoalImage {
    pub fn to_artifact_ref(&self) -> ArtifactRef {
        ArtifactRef {
            label: self.name.clone(),
            sha256: self.sha256.clone(),
            relative_path: self.relative_path.clone(),
        }
    }

    pub fn public_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "mimeType": self.mime_type,
            "sha256": self.sha256,
            "sizeBytes": self.size_bytes,
            "requirementRevision": self.requirement_revision,
            "source": self.source,
        })
    }
}

#[derive(Debug, Clone)]
pub struct DecodedGoalImage {
    pub meta: GoalImage,
    pub bytes: Vec<u8>,
}

fn normalize_image_mime(raw: &str) -> Option<(&'static str, &'static str)> {
    let bare = raw
        .split(';')
        .next()
        .unwrap_or(raw)
        .trim()
        .to_ascii_lowercase();
    match bare.as_str() {
        "image/png" => Some(("image/png", "png")),
        "image/jpeg" | "image/jpg" => Some(("image/jpeg", "jpg")),
        "image/gif" => Some(("image/gif", "gif")),
        "image/webp" => Some(("image/webp", "webp")),
        "image/bmp" => Some(("image/bmp", "bmp")),
        "image/tiff" | "image/x-tiff" => Some(("image/tiff", "tiff")),
        _ => None,
    }
}

fn sanitize_image_name(raw: &str, ext: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '[' | ']'))
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    let mut name = if trimmed.is_empty() {
        format!("image.{ext}")
    } else {
        trimmed.to_owned()
    };
    let has_valid_ext = Path::new(&name)
        .extension()
        .and_then(|v| v.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
            )
        });
    if !has_valid_ext {
        name.push('.');
        name.push_str(ext);
    }
    if name.len() > MAX_GOAL_IMAGE_NAME_LEN {
        let suffix = format!(".{ext}");
        let stem_budget = MAX_GOAL_IMAGE_NAME_LEN.saturating_sub(suffix.len());
        let stem: String = name
            .chars()
            .scan(0usize, |len, ch| {
                *len += ch.len_utf8();
                (*len <= stem_budget).then_some(ch)
            })
            .collect();
        let stem = stem.trim_end_matches('.');
        name = if stem.is_empty() {
            format!("image{suffix}")
        } else {
            format!("{stem}{suffix}")
        };
    }
    name
}

/// Strictly parse base64 image payloads from UI/API requests. Local file paths
/// are intentionally rejected so remote callers cannot read arbitrary files.
pub fn parse_goal_images(
    raw: &[Value],
    source: &str,
    id_revision: u64,
) -> Result<Vec<DecodedGoalImage>> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    if raw.len() > MAX_GOAL_IMAGES_PER_ACTION {
        return Err("autonomy_too_many_images".into());
    }
    if !matches!(source, "goal" | "amend" | "repair") {
        return Err("autonomy_invalid_image_source".into());
    }
    let mut out = Vec::with_capacity(raw.len());
    for (index, item) in raw.iter().enumerate() {
        let obj = item.as_object().ok_or("autonomy_invalid_image")?;
        let payload = obj
            .get("data")
            .or_else(|| obj.get("dataUrl"))
            .or_else(|| obj.get("url"))
            .and_then(Value::as_str)
            .ok_or("autonomy_invalid_image")?;
        let (mime_raw, b64_raw) = if let Some(rest) = payload.strip_prefix("data:") {
            rest.split_once(";base64,")
                .ok_or("autonomy_invalid_image")?
        } else {
            let mime = obj
                .get("mimeType")
                .or_else(|| obj.get("mime_type"))
                .or_else(|| obj.get("type"))
                .and_then(Value::as_str)
                .ok_or("autonomy_unsupported_image_type")?;
            (mime, payload)
        };
        let (mime_type, ext) =
            normalize_image_mime(mime_raw).ok_or("autonomy_unsupported_image_type")?;
        let cleaned: String = b64_raw
            .bytes()
            .filter(|b| !matches!(b, b'\r' | b'\n'))
            .map(char::from)
            .collect();
        if cleaned.is_empty()
            || !cleaned
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return Err("autonomy_invalid_image".into());
        }
        if cleaned.len() > MAX_GOAL_IMAGE_BASE64_BYTES {
            return Err("autonomy_image_too_large".into());
        }
        let bytes = STANDARD
            .decode(&cleaned)
            .map_err(|_| "autonomy_invalid_image")?;
        if bytes.is_empty() {
            return Err("autonomy_invalid_image".into());
        }
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        let name = sanitize_image_name(
            obj.get("name").and_then(Value::as_str).unwrap_or(""),
            ext,
        );
        let id = format!("img-{}-r{}-{}-{}", &sha256[..16], id_revision, source, index);
        out.push(DecodedGoalImage {
            meta: GoalImage {
                id,
                name,
                mime_type: mime_type.into(),
                relative_path: format!("artifacts/{sha256}"),
                size_bytes: bytes.len() as u64,
                sha256,
                requirement_revision: id_revision,
                source: source.into(),
            },
            bytes,
        });
    }
    Ok(out)
}

pub fn validate_goal_images(images: &[GoalImage]) -> Result<()> {
    if images.len() > MAX_GOAL_IMAGES_TOTAL {
        return Err("autonomy_too_many_images".into());
    }
    let mut seen = std::collections::HashSet::new();
    for image in images {
        valid(&image.id)?;
        if !seen.insert(image.id.as_str()) {
            return Err("autonomy_duplicate_image".into());
        }
        if image.name.is_empty()
            || image.name.len() > MAX_GOAL_IMAGE_NAME_LEN
            || image.name.chars().any(char::is_control)
        {
            return Err("autonomy_invalid_image".into());
        }
        if normalize_image_mime(&image.mime_type).is_none() {
            return Err("autonomy_unsupported_image_type".into());
        }
        if image.sha256.len() != 64 || !image.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("autonomy_invalid_image".into());
        }
        if image.relative_path != format!("artifacts/{}", image.sha256) {
            return Err("autonomy_invalid_image".into());
        }
        let max_decoded = (MAX_GOAL_IMAGE_BASE64_BYTES as u64 * 3) / 4 + 3;
        if image.size_bytes == 0 || image.size_bytes > max_decoded {
            return Err("autonomy_image_too_large".into());
        }
        if !matches!(image.source.as_str(), "" | "goal" | "amend" | "repair") {
            return Err("autonomy_invalid_image_source".into());
        }
    }
    Ok(())
}

pub fn archive_goal_images(root: &Path, decoded: &[DecodedGoalImage]) -> Result<()> {
    if decoded.is_empty() {
        return Ok(());
    }
    let folder = root.join("artifacts");
    fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    for item in decoded {
        let target = folder.join(&item.meta.sha256);
        if target.exists() {
            if file_hash(&target)? != item.meta.sha256 {
                return Err("autonomy_artifact_corrupt".into());
            }
            continue;
        }
        let tmp = folder.join(format!(
            "{}.{}-{}.tmp",
            item.meta.sha256,
            std::process::id(),
            next_tmp_seq()
        ));
        let write = (|| -> Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| e.to_string())?;
            file.write_all(&item.bytes)
                .and_then(|_| file.sync_all())
                .map_err(|e| e.to_string())?;
            drop(file);
            if file_hash(&tmp)? != item.meta.sha256 {
                return Err("autonomy_artifact_corrupt".into());
            }
            if let Err(err) = fs::rename(&tmp, &target) {
                let _ = fs::remove_file(&tmp);
                if !target.is_file() {
                    return Err(err.to_string());
                }
            }
            Ok(())
        })();
        if write.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write?;
        if file_hash(&target)? != item.meta.sha256 {
            return Err("autonomy_artifact_corrupt".into());
        }
    }
    Ok(())
}

fn next_tmp_seq() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Attach up to 8 most recent images chronologically while all goal images
/// remain staged on disk in `.linger-inputs/<goal>/`.
pub fn select_dispatch_images(images: &[GoalImage]) -> Vec<GoalImage> {
    if images.len() <= MAX_GOAL_IMAGES_PER_ACTION {
        return images.to_vec();
    }
    images[images.len() - MAX_GOAL_IMAGES_PER_ACTION..].to_vec()
}

pub fn load_goal_image_payloads(root: &Path, images: &[GoalImage]) -> Result<Vec<Value>> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let refs: Vec<ArtifactRef> = images.iter().map(GoalImage::to_artifact_ref).collect();
    verify_artifacts(root, &refs)?;
    let mut out = Vec::with_capacity(images.len());
    for image in images {
        let path = root.join(&image.relative_path);
        let bytes = fs::read(&path).map_err(|e| e.to_string())?;
        out.push(json!({
            "name": image.name,
            "mimeType": image.mime_type,
            "data": STANDARD.encode(bytes),
        }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_png_b64() -> String {
        STANDARD.encode(b"\x89PNG\r\n\x1a\nfake-image-bytes")
    }

    #[test]
    fn parses_supported_images_and_rejects_local_paths_and_invalid_inputs() {
        let b64 = sample_png_b64();
        let parsed = parse_goal_images(
            &[
                json!({"name": "a/b[c].png", "mimeType": "image/png", "data": b64}),
                json!({"name": "shot", "dataUrl": format!("data:image/jpg;base64,{b64}")}),
            ],
            "goal",
            1,
        )
        .unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].meta.name, "abc.png");
        assert_eq!(parsed[0].meta.mime_type, "image/png");
        assert_eq!(parsed[1].meta.name, "shot.jpg");
        assert_eq!(parsed[1].meta.mime_type, "image/jpeg");

        assert_eq!(
            parse_goal_images(&[json!({"path": "/etc/passwd"})], "goal", 1).unwrap_err(),
            "autonomy_invalid_image"
        );
        assert_eq!(
            parse_goal_images(
                &[json!({"name": "x.svg", "mimeType": "image/svg+xml", "data": b64})],
                "goal",
                1
            )
            .unwrap_err(),
            "autonomy_unsupported_image_type"
        );
        assert_eq!(
            parse_goal_images(
                &[json!({"name": "bad.png", "mimeType": "image/png", "data": "not!base64"})],
                "goal",
                1
            )
            .unwrap_err(),
            "autonomy_invalid_image"
        );
        let too_many: Vec<Value> = (0..=MAX_GOAL_IMAGES_PER_ACTION)
            .map(|i| json!({"name": format!("{i}.png"), "mimeType": "image/png", "data": b64}))
            .collect();
        assert_eq!(
            parse_goal_images(&too_many, "goal", 1).unwrap_err(),
            "autonomy_too_many_images"
        );
    }

    #[test]
    fn archives_verifies_stages_and_selects_latest_eight_images() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let decoded = parse_goal_images(
            &[json!({"name": "ui.png", "mimeType": "image/png", "data": sample_png_b64()})],
            "goal",
            1,
        )
        .unwrap();
        let meta: Vec<GoalImage> = decoded.iter().map(|d| d.meta.clone()).collect();
        archive_goal_images(dir.path(), &decoded).unwrap();
        let payloads = load_goal_image_payloads(dir.path(), &meta).unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["mimeType"], "image/png");
        assert_eq!(payloads[0]["data"], sample_png_b64());

        let staged = stage_artifacts(
            workspace.path(),
            "auto-img-test",
            dir.path(),
            &[meta[0].to_artifact_ref()],
        )
        .unwrap();
        assert!(staged[0].is_file());
        assert_eq!(staged[0].extension().and_then(|v| v.to_str()), Some("png"));

        fs::write(dir.path().join(&meta[0].relative_path), b"tampered").unwrap();
        assert_eq!(
            load_goal_image_payloads(dir.path(), &meta).unwrap_err(),
            "autonomy_artifact_changed"
        );

        let many: Vec<GoalImage> = (0..10)
            .map(|i| GoalImage {
                id: format!("img-{i}"),
                name: format!("{i}.png"),
                mime_type: "image/png".into(),
                sha256: "a".repeat(64),
                relative_path: format!("artifacts/{}", "a".repeat(64)),
                size_bytes: 10,
                requirement_revision: 1,
                source: "goal".into(),
            })
            .collect();
        let selected = select_dispatch_images(&many);
        let ids: Vec<&str> = selected.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["img-2", "img-3", "img-4", "img-5", "img-6", "img-7", "img-8", "img-9"]
        );
    }

    #[test]
    fn repository_persists_goal_amend_and_repair_images_with_limits_and_idempotency() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut repo = Repository::open(&dir.path().join("session_autonomy.db")).unwrap();
        let goal = Goal::new("img-goal", "acct", "thread-1", "修好图片展示").unwrap();
        let binding = Binding {
            session_id: "chatgpt-img-1".into(),
            workspace: workspace.path().to_string_lossy().into_owned(),
            permissions: Value::Null,
            model_options: Value::Null,
            original_transport: "silent".into(),
            shared_resources: vec![],
            outputs: vec![],
            checks: vec![],
            artifacts: vec![],
        };
        let b64 = sample_png_b64();
        let enroll_imgs: Vec<GoalImage> =
            parse_goal_images(&[json!({"name": "a.png", "mimeType": "image/png", "data": b64})], "goal", 1)
                .unwrap()
                .into_iter()
                .map(|d| d.meta)
                .collect();
        let enrolled = repo
            .register_with_images("op-enroll", &goal, &binding, None, "registration/img", &enroll_imgs)
            .unwrap();
        assert_eq!(repo.goal_images(&enrolled.id).unwrap(), enroll_imgs);

        // Rejects images on unsupported control actions without changing revision.
        let err = repo
            .control_once_with_images(
                "op-pause-img",
                &enrolled.id,
                enrolled.control_revision,
                ControlAction::Pause,
                &enroll_imgs,
            )
            .unwrap_err();
        assert_eq!(err, "autonomy_images_not_supported_for_action");
        assert_eq!(repo.get(&enrolled.id).unwrap().control_revision, 1);

        // Amend appends images with new requirement revision and idempotent replay.
        let amend_imgs: Vec<GoalImage> = parse_goal_images(
            &[json!({"name": "b.png", "mimeType": "image/png", "data": b64})],
            "amend",
            enrolled.control_revision,
        )
        .unwrap()
        .into_iter()
        .map(|d| d.meta)
        .collect();
        let amended = repo
            .control_once_with_images(
                "op-amend-1",
                &enrolled.id,
                enrolled.control_revision,
                ControlAction::Amend {
                    requirement: "修好图片展示\n\n补充要求：参考图二".into(),
                },
                &amend_imgs,
            )
            .unwrap();
        assert_eq!(amended.requirement_revision, 2);
        let stored = repo.goal_images(&enrolled.id).unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[1].source, "amend");
        assert_eq!(stored[1].requirement_revision, 2);

        // Replay succeeds identically; different images on same op conflict.
        let replay = repo
            .control_once_with_images(
                "op-amend-1",
                &enrolled.id,
                enrolled.control_revision,
                ControlAction::Amend {
                    requirement: "修好图片展示\n\n补充要求：参考图二".into(),
                },
                &amend_imgs,
            )
            .unwrap();
        assert_eq!(replay.control_revision, amended.control_revision);
        assert_eq!(repo.goal_images(&enrolled.id).unwrap().len(), 2);
        assert_eq!(
            repo.control_once_with_images(
                "op-amend-1",
                &enrolled.id,
                enrolled.control_revision,
                ControlAction::Amend {
                    requirement: "修好图片展示\n\n补充要求：参考图二".into(),
                },
                &[],
            )
            .unwrap_err(),
            "autonomy_operation_conflict"
        );
    }
}
