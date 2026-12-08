use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    context::{hash, REVIEW_EVIDENCE_PAGE_BYTES},
    types::{ReviewEvidence, ReviewEvidenceKind, ReviewEvidenceMode, WorkflowRun},
    workspace::{display_path, Workspace},
    Result,
};

const FILE_PAGE_BYTES: usize = 24_000;
const MAX_PAGE_JSON_BYTES: usize = 28_000;

struct DiffFile<'a> {
    start: usize,
    end: usize,
    header: &'a str,
}

fn diff_files(diff: &str) -> impl Iterator<Item = DiffFile<'_>> {
    let mut boundaries = std::iter::once(0)
        .chain(
            diff.match_indices("\ndiff --git ")
                .map(|(offset, _)| offset + 1),
        )
        .peekable();
    std::iter::from_fn(move || {
        let start = boundaries.next()?;
        if start == diff.len() {
            return None;
        }
        let end = boundaries.peek().copied().unwrap_or(diff.len());
        let header = diff[start..end]
            .lines()
            .next()
            .filter(|line| line.starts_with("diff --git "))
            .unwrap_or("patch");
        Some(DiffFile { start, end, header })
    })
}

fn file_entry(file: &DiffFile<'_>) -> Value {
    json!({
        "header": file.header.chars().take(512).collect::<String>(),
        "offset": file.start,
        "endOffset": file.end,
    })
}

pub(super) fn snapshot_baseline(run: &WorkflowRun) -> Result<Option<String>> {
    if run.code_snapshot_id.is_none() {
        return Ok(None);
    }
    let Some(review) = run.review_directory() else {
        return Ok(None);
    };
    let root = review.parent().ok_or("review_workspace_missing")?;
    if !root
        .join("owner.json")
        .try_exists()
        .map_err(|error| error.to_string())?
    {
        return Ok(None);
    }
    Ok(Some(Workspace::load(root)?.baseline))
}

pub(super) fn file_manifest(diff: &str) -> Value {
    let mut files = diff_files(diff);
    let first: Vec<_> = files.by_ref().take(24).map(|f| file_entry(&f)).collect();
    json!({"fileCount": first.len() + files.count(), "firstFiles": first})
}

pub(super) fn manifest_path(review: &Path, dispatch: &str) -> Result<PathBuf> {
    if dispatch.is_empty()
        || !dispatch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("invalid_review_dispatch".into());
    }
    Ok(review
        .join(format!(".linger-review-{dispatch}"))
        .join("manifest.json"))
}

pub(super) fn write_snapshot_files(
    workspace: &Workspace,
    run: &WorkflowRun,
    dispatch: &str,
    evidence: &ReviewEvidence,
) -> Result<()> {
    let diff = &run.code_diff;
    if diff.len() != evidence.bytes || hash(diff) != evidence.sha256 {
        return Err("review_evidence_hash_mismatch".into());
    }
    let manifest_path = manifest_path(&workspace.review(), dispatch)?;
    let directory = manifest_path
        .parent()
        .ok_or("review_manifest_directory_missing")?;
    // The name must be new inside the reset review checkout, including when
    // the candidate itself contains a path with that name.
    fs::create_dir(directory).map_err(|error| error.to_string())?;
    let write = |path: &Path, text: &str| -> Result<()> {
        File::create_new(path)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(|error| error.to_string())
    };
    let mut index = String::new();
    let mut index_pages = 0;
    let mut part_count = 0;
    let mut file_count = 0;
    let mut flush = |index: &mut String| -> Result<()> {
        if !index.is_empty() {
            index_pages += 1;
            write(
                &directory.join(format!("files-{index_pages:06}.jsonl")),
                index,
            )?;
            index.clear();
        }
        Ok(())
    };
    for file in diff_files(diff) {
        file_count += 1;
        let first_part = part_count + 1;
        let mut offset = file.start;
        while offset < file.end {
            let end = page_end(diff, offset, (offset + FILE_PAGE_BYTES).min(file.end))?;
            part_count += 1;
            write(
                &directory.join(format!("part-{part_count:06}.patch")),
                &diff[offset..end],
            )?;
            offset = end;
        }
        let mut entry = file_entry(&file);
        entry["firstPart"] = json!(first_part);
        entry["lastPart"] = json!(part_count);
        let entry = entry.to_string();
        if index.len() + entry.len() + 1 > FILE_PAGE_BYTES {
            flush(&mut index)?;
        }
        index.push_str(&entry);
        index.push('\n');
    }
    flush(&mut index)?;
    write(
        &manifest_path,
        &json!({
            "baseline": workspace.baseline,
            "snapshot": run.code_snapshot_id,
            "sha256": evidence.sha256,
            "bytes": evidence.bytes,
            "fileCount": file_count,
            "indexPages": index_pages,
            "partCount": part_count,
            "directory": display_path(directory),
        })
        .to_string(),
    )
}

fn page_end(payload: &str, offset: usize, mut end: usize) -> Result<usize> {
    while !payload.is_char_boundary(end) {
        end -= 1;
    }
    if end == offset && offset != payload.len() {
        return Err("review_evidence_length_smaller_than_character".into());
    }
    Ok(end)
}

pub(super) fn page(
    payload: &str,
    evidence: &ReviewEvidence,
    offset: usize,
    length: usize,
    confirmed: Option<usize>,
) -> Result<Value> {
    if length == 0 || !payload.is_char_boundary(offset) {
        return Err("invalid_review_evidence_range".into());
    }
    let file = if evidence.mode == ReviewEvidenceMode::Checkpointed
        && evidence.kind == ReviewEvidenceKind::CodeDiff
    {
        diff_files(payload).find(|file| offset < file.end)
    } else {
        None
    };
    let file_end = file.as_ref().map_or(payload.len(), |file| file.end);
    let file = file.as_ref().map(file_entry);
    let mut end = file_end.min(offset.saturating_add(length.min(REVIEW_EVIDENCE_PAGE_BYTES)));
    loop {
        end = page_end(payload, offset, end)?;
        let eof = confirmed.map_or(end == payload.len(), |cursor| {
            cursor == payload.len() && offset == cursor
        });
        let mut page = json!({
            "text": &payload[offset..end], "offset": offset, "nextOffset": end,
            "eof": eof, "totalBytes": evidence.bytes, "sha256": evidence.sha256,
        });
        if let Some(cursor) = confirmed {
            page["confirmedOffset"] = json!(cursor);
            page["file"] = json!(file);
        }
        let bytes = page.to_string().len();
        if bytes <= MAX_PAGE_JSON_BYTES {
            return Ok(page);
        }
        // Count the actual escaped JSON, including metadata. The native and
        // code-mode output limits are separate from the UTF-8 payload budget.
        end = offset + (end - offset) * MAX_PAGE_JSON_BYTES / bytes;
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Checkpoint {
    pub(super) confirmed: usize,
    dispatch: String,
    pending: Option<usize>,
}

impl Checkpoint {
    pub(super) fn read(
        &mut self,
        dispatch: &str,
        payload: &str,
        evidence: &ReviewEvidence,
        offset: usize,
        length: usize,
    ) -> Result<Value> {
        if length == 0
            || !payload.is_char_boundary(offset)
            || !payload.is_char_boundary(self.confirmed)
        {
            return Err("invalid_review_evidence_range".into());
        }
        if self.dispatch != dispatch {
            self.dispatch = dispatch.into();
            self.pending = None;
        }
        if offset == 0 && self.confirmed > 0 && self.pending.is_none() {
            return Ok(json!({
                "text": "", "offset": 0, "nextOffset": self.confirmed,
                "confirmedOffset": self.confirmed, "resumed": true,
                "eof": self.confirmed == payload.len(),
                "totalBytes": evidence.bytes, "sha256": evidence.sha256,
            }));
        }
        if offset > self.confirmed {
            if self.pending != Some(offset) {
                return Err(format!(
                    "read_workflow_evidence_expected_offset:{}",
                    self.confirmed
                ));
            }
            self.confirmed = offset;
            self.pending = None;
        }
        let result = page(payload, evidence, offset, length, Some(self.confirmed))?;
        let next = result["nextOffset"]
            .as_u64()
            .ok_or("review_evidence_next_offset_missing")? as usize;
        if next > self.confirmed {
            self.pending = Some(next);
        }
        Ok(result)
    }
}
