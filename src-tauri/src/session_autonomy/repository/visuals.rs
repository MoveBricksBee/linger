use super::*;
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};
impl Repository {
    pub fn capture_visual(
        &mut self,
        directory: &Path,
        goal_id: &str,
        relative: &str,
        label: &str,
        report_id: &str,
    ) -> Result<Value> {
        if label.trim().is_empty() || label.len() > 1000 || report_id.len() > 256 {
            return Err("visual_invalid_label".into());
        }
        validate_output_paths(&[relative.to_owned()])?;
        let goal = self.get(goal_id)?;
        let binding = self.binding(goal_id)?.ok_or("autonomy_binding_missing")?;
        let root = Path::new(&binding.workspace)
            .canonicalize()
            .map_err(|_| "visual_workspace_missing")?;
        let path = root
            .join(relative)
            .canonicalize()
            .map_err(|_| "visual_source_missing")?;
        if !path.starts_with(&root)
            || fs::metadata(&path).map_err(|e| e.to_string())?.len() > 8 * 1024 * 1024
        {
            return Err("visual_source_escape_or_size_limit".into());
        }
        let bytes = fs::read(&path).map_err(|e| e.to_string())?;
        if bytes.len() < 33
            || bytes.len() > 8 * 1024 * 1024
            || !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            || &bytes[12..16] != b"IHDR"
        {
            return Err("visual_png_required".into());
        }
        let width = u32::from_be_bytes(bytes[16..20].try_into().map_err(|_| "visual_invalid_png")?);
        let height =
            u32::from_be_bytes(bytes[20..24].try_into().map_err(|_| "visual_invalid_png")?);
        if width == 0
            || height == 0
            || width > 8192
            || height > 16384
            || u64::from(width) * u64::from(height) > 48_000_000
        {
            return Err("visual_dimension_limit".into());
        }
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let id = fingerprint(
            &json!([
                goal.id,
                goal.requirement_revision,
                goal.generation,
                report_id,
                sha
            ])
            .to_string(),
        );
        let folder = directory.join("visual-checkpoints");
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let target = folder.join(format!("{sha}.png"));
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&target)
        {
            Ok(mut file) => file
                .write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|e| e.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if file_hash(&target)? != sha {
                    return Err("visual_archive_changed".into());
                }
            }
            Err(error) => return Err(error.to_string()),
        }
        let record = json!({"id":id,"goalId":goal.id,"requirementRevision":goal.requirement_revision,"generation":goal.generation,"reportId":report_id,"label":label,"relativePath":relative,"sha256":sha,"width":width,"height":height,"createdAtMs":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e|e.to_string())?.as_millis() as u64,"source":"workspace_png_snapshot","verification":"visual_review_required"});
        self.transaction(|tx|{
            let current=get(tx,goal_id)?;if current.requirement_revision!=goal.requirement_revision||current.generation!=goal.generation{return Err("visual_goal_changed".into());}
            let key=format!("visual/{goal_id}");let raw=tx.query_row("SELECT body FROM globals WHERE key=?1",[&key],|row|row.get::<_,String>(0)).optional().map_err(sql)?;let mut records:Vec<Value>=raw.map(decode).transpose()?.unwrap_or_default();
            if let Some(old)=records.iter().find(|r|r["id"]==id){return Ok(old.clone());}
            if records.len()>=100{return Err("visual_checkpoint_limit".into());}records.push(record.clone());
            tx.execute("INSERT INTO globals(key,body) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET body=excluded.body",params![key,encode(&records)?]).map_err(sql)?;
            event(tx,goal_id,"visual_checkpoint",&encode(&record)?)?;Ok(record)
        })
    }
    pub fn visuals(&self, goal_id: &str) -> Result<Value> {
        self.get(goal_id)?;
        Ok(self
            .global(&format!("visual/{goal_id}"))?
            .unwrap_or_else(|| json!([])))
    }
    pub fn visual_image(&self, directory: &Path, goal_id: &str, id: &str) -> Result<Value> {
        let records = self.visuals(goal_id)?;
        let record = records
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["id"] == id)
            .ok_or("visual_not_found")?;
        let sha = record["sha256"]
            .as_str()
            .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("visual_invalid_record")?;
        let path = directory
            .join("visual-checkpoints")
            .join(format!("{sha}.png"));
        if file_hash(&path)? != sha {
            return Err("visual_archive_changed".into());
        }
        use base64::{engine::general_purpose::STANDARD, Engine};
        Ok(
            json!({"id":id,"mime":"image/png","base64":STANDARD.encode(fs::read(path).map_err(|e|e.to_string())?)}),
        )
    }
}
