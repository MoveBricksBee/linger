use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{File, Metadata},
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};

const BLOCK_BYTES: u64 = 64 * 1024;
const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;
const ANCHOR_BYTES: u64 = 4096;

#[cfg(test)]
thread_local! {
    pub(crate) static SCANNED_LOG_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct InputPosition {
    step_index: u32,
    created_at_seconds: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NativeInputIdentity {
    position: InputPosition,
    trajectory_id: String,
    nanos: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct LoggedInput {
    step_index: Option<u32>,
    seconds: Option<i64>,
    trajectory_id: Option<String>,
    nanos: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_digest: Option<String>,
}

impl LoggedInput {
    fn from_record(record: &Value, thread: &str) -> io::Result<Self> {
        let step_index = record["step_index"].as_u64().and_then(|value| u32::try_from(value).ok());
        let time = record["created_at"].as_str().and_then(|value| {
            let seconds = crate::quota::parse_rfc3339_ms(value)?.div_euclid(1_000);
            let nanos = value.get(19..)?.strip_prefix('.').and_then(|fraction| {
                let digits = fraction.split(['Z', 'z', '+', '-']).next()?;
                let scale = 9usize.checked_sub(digits.len())?;
                Some(digits.parse::<u32>().ok()? * 10u32.pow(scale as u32))
            });
            Some((seconds, nanos))
        });
        let trajectory_id = record.get("source_trajectory_step_info")
            .filter(|source| !source.is_null())
            .map(|source| {
                if source["cascade_id"] != thread || step_index.is_none()
                    || source["step_index"].as_u64() != step_index.map(u64::from)
                {
                    return Err(invalid());
                }
                source["trajectory_id"].as_str().filter(|id| !id.is_empty() && id.len() <= 256)
                    .map(str::to_owned).ok_or_else(invalid)
            }).transpose()?;
        let content_digest = record["content"].as_str()
            .filter(|_| !record["truncated_fields"].as_array().is_some_and(|fields| fields.iter().any(|field| field == "content")))
            .map(|body| digest(body.as_bytes()));
        Ok(Self {
            step_index,
            seconds: time.map(|(seconds, _)| seconds),
            trajectory_id,
            nanos: time.and_then(|(_, nanos)| nanos),
            content_digest,
        })
    }

    pub(super) fn has_identity(&self) -> bool {
        self.has_position() && self.trajectory_id.is_some() && self.nanos.is_some()
    }

    pub(super) fn matches_saved(&self, saved: &Self) -> bool {
        self.step_index == saved.step_index && self.seconds == saved.seconds
            && self.trajectory_id == saved.trajectory_id && self.nanos == saved.nanos
            && saved.content_digest.as_ref().is_none_or(|digest| self.content_digest.as_ref() == Some(digest))
    }

    pub(super) fn has_position(&self) -> bool {
        self.step_index.is_some() && self.seconds.is_some()
    }

    pub(super) fn matches(&self, input: &NativeInputIdentity) -> bool {
        self.step_index.is_none_or(|index| index == input.position.step_index)
            && self.seconds.is_none_or(|seconds| seconds == input.position.created_at_seconds)
            && self.trajectory_id.as_ref().is_none_or(|id| id == &input.trajectory_id)
            && self.nanos.is_none_or(|nanos| nanos == input.nanos)
    }

    pub(super) fn native_identity(self) -> Option<NativeInputIdentity> {
        Some(NativeInputIdentity {
            position: InputPosition { step_index: self.step_index?, created_at_seconds: self.seconds? },
            trajectory_id: self.trajectory_id?,
            nanos: self.nanos?,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(crate) struct Cursor {
    file: String,
    offset: u64,
    anchor: String,
}

impl Cursor {
    pub(super) fn follows(&self, earlier: &Self) -> bool {
        self.file == earlier.file && self.offset > earlier.offset
    }

    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }
}

pub(crate) fn checked(path: &Path, cursor: &Cursor) -> bool {
    File::open(path)
        .and_then(|mut file| cursor_at(&mut file, cursor.offset))
        .is_ok_and(|current| current == *cursor)
}

fn file_id(metadata: &Metadata) -> io::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        Ok(format!("{:?}", metadata.created()?))
    }
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Antigravity 原生日志位置已变化或不完整",
    )
}

fn cursor_at(file: &mut File, offset: u64) -> io::Result<Cursor> {
    let start = offset.saturating_sub(ANCHOR_BYTES);
    let mut bytes = vec![0; (offset - start) as usize];
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(&mut bytes)?;
    if offset > 0 && bytes.last() != Some(&b'\n') {
        return Err(invalid());
    }
    Ok(Cursor {
        file: file_id(&file.metadata()?)?,
        offset,
        anchor: digest(&bytes),
    })
}

pub(super) fn checkpoint(path: &Path) -> io::Result<Cursor> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    cursor_at(&mut file, len)
}

// Skip native fields such as thinking and tool metadata without allocating
// their contents. Keep a separate bound on each field we actually consume.
fn read_field(
    reader: &mut BufReader<&mut File>,
    end: u64,
    limit: usize,
) -> io::Result<Option<Value>> {
    let start = reader.stream_position()?;
    let mut capture = FieldReader {
        reader: (&mut *reader).take(end.saturating_sub(start)),
        prefix: Vec::new(),
        limit,
        count: 0,
    };
    let mut field =
        serde_json::Deserializer::from_reader(&mut capture).into_iter::<serde::de::IgnoredAny>();
    field.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
    let consumed = field.byte_offset();
    let FieldReader { count, prefix, .. } = capture;
    if count != consumed {
        // A streaming JSON value can peek at the following delimiter.
        reader.seek_relative(consumed as i64 - count as i64)?;
    }
    if limit == 0 || consumed > limit {
        return Ok(None);
    }
    serde_json::from_slice(&prefix[..consumed])
        .map(Some)
        .map_err(|_| invalid())
}

struct FieldReader<R> {
    reader: R,
    prefix: Vec<u8>,
    limit: usize,
    count: usize,
}

impl<R: Read> Read for FieldReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = self.reader.read(bytes)?;
        self.count += read;
        let keep = read.min(self.limit - self.prefix.len());
        self.prefix.extend_from_slice(&bytes[..keep]);
        Ok(read)
    }
}

fn record_delimiter(reader: &mut BufReader<&mut File>, end: u64) -> io::Result<Option<u8>> {
    while reader.stream_position()? < end {
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        if !byte[0].is_ascii_whitespace() {
            return Ok(Some(byte[0]));
        }
    }
    Ok(None)
}

fn large_record(file: &mut File, start: u64, end: u64) -> io::Result<Value> {
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file);
    if record_delimiter(&mut reader, end)? != Some(b'{') {
        return Err(invalid());
    }
    let mut record = serde_json::Map::new();
    loop {
        let key = read_field(&mut reader, end, 128)?;
        if record_delimiter(&mut reader, end)? != Some(b':') {
            return Err(invalid());
        }
        let name = key.as_ref().and_then(Value::as_str).unwrap_or("");
        let limit = match name {
            "type" | "status" => 128,
            "step_index" | "created_at" => 128,
            "source_trajectory_step_info" => 2048,
            "content" => MAX_RECORD_BYTES as usize,
            "tool_calls" | "truncated_fields" => 32 * 1024,
            _ => 0,
        };
        let field = read_field(&mut reader, end, limit)?;
        match (name, field) {
            (_, Some(value)) => {
                if record.insert(name.to_owned(), value).is_some() {
                    return Err(invalid());
                }
            }
            ("content", None) => {
                record.insert("oversized".into(), Value::Bool(true));
            }
            ("tool_calls" | "truncated_fields", None) => {
                record.insert(name.to_owned(), serde_json::json!(["content"]));
            }
            ("source_trajectory_step_info", None) => {
                record.insert(name.to_owned(), Value::Bool(false));
            }
            ("type" | "status", None) => return Err(invalid()),
            _ => {}
        }
        match record_delimiter(&mut reader, end)? {
            Some(b'}') => break,
            Some(b',') => {}
            _ => return Err(invalid()),
        }
    }
    if record_delimiter(&mut reader, end)?.is_some() {
        return Err(invalid());
    }
    Ok(Value::Object(record))
}

fn record_at(
    file: &mut File,
    start: u64,
    end: u64,
    block_start: u64,
    block: &[u8],
) -> io::Result<Option<Value>> {
    let len = end - start;
    if len > MAX_RECORD_BYTES {
        return large_record(file, start, end).map(Some);
    }
    let owned;
    let line = if start >= block_start && end - block_start <= block.len() as u64 {
        &block[(start - block_start) as usize..(end - block_start) as usize]
    } else {
        let mut bytes = vec![0; len as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut bytes)?;
        owned = bytes;
        &owned
    };
    if line.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(line)
        .map(Some)
        .map_err(|_| invalid())
}

fn scan_back(
    file: &mut File,
    lower: u64,
    upper: u64,
    mut visit: impl FnMut(u64, u64, Value) -> io::Result<bool>,
) -> io::Result<()> {
    let mut block_end = upper;
    let mut record_end = upper;
    let mut block = vec![0; BLOCK_BYTES as usize];
    while block_end > lower {
        let block_start = block_end.saturating_sub(BLOCK_BYTES).max(lower);
        let bytes = &mut block[..(block_end - block_start) as usize];
        file.seek(SeekFrom::Start(block_start))?;
        file.read_exact(bytes)?;
        #[cfg(test)]
        SCANNED_LOG_BYTES.set(SCANNED_LOG_BYTES.get() + bytes.len() as u64);
        for (index, _) in bytes
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, byte)| **byte == b'\n')
        {
            let start = block_start + index as u64 + 1;
            if start == record_end {
                continue;
            }
            if let Some(value) = record_at(file, start, record_end, block_start, bytes)? {
                if visit(start, record_end, value)? {
                    return Ok(());
                }
            }
            record_end = start;
        }
        if block_start == lower && lower < record_end {
            if let Some(value) = record_at(file, lower, record_end, block_start, bytes)? {
                visit(lower, record_end, value)?;
            }
        }
        block_end = block_start;
    }
    Ok(())
}

pub(super) struct MatchedInput {
    pub(super) cursor: Cursor,
    pub(super) body: String,
    pub(super) identity: LoggedInput,
}

pub(super) fn matching_input(
    path: &Path,
    thread: &str,
    after: Option<&Cursor>,
    expected: &str,
) -> io::Result<MatchedInput> {
    let mut file = File::open(path)?;
    let upper = file.metadata()?.len();
    cursor_at(&mut file, upper)?;
    let lower = if let Some(cursor) = after {
        if upper < cursor.offset || cursor_at(&mut file, cursor.offset)? != *cursor {
            return Err(invalid());
        }
        cursor.offset
    } else {
        0
    };
    let mut matched = None;
    let mut first_matches = false;
    scan_back(&mut file, lower, upper, |_, end, record| {
        if record["type"] == "USER_INPUT" {
            let body = record["content"]
                .as_str()
                .filter(|_| {
                    !record["truncated_fields"]
                        .as_array()
                        .is_some_and(|fields| !fields.is_empty())
                })
                .ok_or_else(invalid)?;
            first_matches = digest(body.as_bytes()) == expected;
            if first_matches {
                let entry = (end, body.to_owned(), LoggedInput::from_record(&record, thread)?);
                if matched.replace(entry).is_some() {
                    return Err(invalid());
                }
            }
        }
        Ok(false)
    })?;
    let (end, body, identity) = matched.filter(|_| first_matches).ok_or_else(invalid)?;
    Ok(MatchedInput { cursor: cursor_at(&mut file, end)?, body, identity })
}

struct TurnCheckpoint {
    boundary: Cursor,
    turn: Arc<Turn>,
    modified: Option<SystemTime>,
}

pub(super) fn latest_input_cursor(path: &Path) -> io::Result<Cursor> {
    Ok(latest_turn(path)?.cursor.clone())
}

pub(crate) fn planner_completed(record: &Value) -> bool {
    record["type"] == "PLANNER_RESPONSE"
        && matches!(record["status"].as_str(), Some("DONE" | "COMPLETE"))
        && record["content"]
            .as_str()
            .is_some_and(|content| !content.trim().is_empty())
        && (record["tool_calls"].is_null()
            || record["tool_calls"].as_array().is_some_and(Vec::is_empty))
}

pub(crate) struct Turn {
    pub(crate) cursor: Cursor,
    input_start: u64,
    pub(crate) input: Arc<Value>,
    pub(crate) last: Arc<Value>,
    pub(crate) output: Option<Arc<Value>>,
    pub(crate) output_end: Option<u64>,
    pub(crate) failed_at: Option<u64>,
    pub(crate) end: u64,
}

impl Turn {
    pub(super) fn logged_input(&self, thread: &str) -> io::Result<LoggedInput> {
        LoggedInput::from_record(&self.input, thread)
    }

    // Appending a result can reuse a cached input. Re-read that record before
    // trusting the result because the cursor only hashes the end of the input.
    pub(super) fn reread_logged_input(&self, path: &Path, thread: &str) -> io::Result<LoggedInput> {
        let mut file = File::open(path)?;
        if cursor_at(&mut file, self.cursor.offset)? != self.cursor {
            return Err(invalid());
        }
        let record = record_at(&mut file, self.input_start, self.cursor.offset, self.input_start, &[])?
            .filter(|record| record["type"] == "USER_INPUT" && record["content"] == self.input["content"])
            .ok_or_else(invalid)?;
        LoggedInput::from_record(&record, thread)
    }

    pub(crate) fn terminal_failure_after(&self, checkpoint: Option<&Cursor>) -> bool {
        self.failed_at == Some(self.end) && checkpoint.is_none_or(|before| self.end > before.offset())
    }

    pub(super) fn terminal_completion_after(&self, checkpoint: Option<&Cursor>) -> bool {
        planner_completed(&self.last) && self.output_end == Some(self.end)
            && checkpoint.is_none_or(|before| self.end > before.offset())
    }
}

pub(crate) fn latest_turn(path: &Path) -> io::Result<Arc<Turn>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<TurnCheckpoint>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let upper = metadata.len();
    let modified = metadata.modified().ok();
    let boundary = cursor_at(&mut file, upper)?;
    let saved = cache
        .lock()
        .unwrap_or_else(|lock| lock.into_inner())
        .get(path)
        .cloned();
    let previous = saved.clone().filter(|entry| {
        let old = &entry.boundary;
        if old.file != boundary.file || old.offset > upper {
            return false;
        }
        let valid_boundary = if old.offset == upper {
            *old == boundary && modified.is_some() && entry.modified == modified
        } else {
            cursor_at(&mut file, old.offset).is_ok_and(|current| current == *old)
        };
        let input = &entry.turn.cursor;
        valid_boundary
            && (input == old
                || cursor_at(&mut file, input.offset).is_ok_and(|current| current == *input))
    });
    if let Some(entry) = &previous {
        if entry.boundary == boundary {
            return Ok(entry.turn.clone());
        }
    }
    let lower = previous.as_ref().map_or(0, |entry| entry.boundary.offset);
    let (mut input, mut last, mut output) = (None, None, None);
    let mut failed_at = None;
    scan_back(&mut file, lower, upper, |start, end, mut record| {
        let is_input = record["type"] == "USER_INPUT";
        let is_planner = record["type"] == "PLANNER_RESPONSE";
        if let Some(fields) = record.as_object_mut() {
            fields.retain(|name, _| {
                matches!(name.as_str(), "type" | "status")
                    || (is_input || is_planner)
                        && matches!(
                            name.as_str(),
                            "content"
                                | "truncated_fields"
                                | "oversized"
                                | "step_index"
                                | "created_at"
                                | "source_trajectory_step_info"
                        )
                    || is_planner && name == "tool_calls"
            });
        }
        let record = Arc::new(record);
        if last.is_none() {
            last = Some(record.clone());
        }
        if is_input {
            input = Some((start, end, record));
            return Ok(true);
        }
        if output.is_none() {
            if is_planner && failed_at.is_none()
                && matches!(record["status"].as_str(), Some("ERROR" | "FAILED"))
            {
                failed_at = Some(end);
            }
            if planner_completed(&record)
                || is_planner
                    && (record["oversized"] == true
                        || (record["truncated_fields"]
                            .as_array()
                            .is_some_and(|fields| fields.iter().any(|field| field == "content"))
                            && matches!(record["status"].as_str(), Some("DONE" | "COMPLETE"))
                            && (record["tool_calls"].is_null()
                                || record["tool_calls"].as_array().is_some_and(Vec::is_empty))))
            {
                output = Some((end, record));
            }
        }
        Ok(false)
    })?;
    let (cursor, input_start, input, last) = if let Some((start, end, input)) = input {
        (
            cursor_at(&mut file, end)?,
            start,
            input,
            last.expect("input is a record"),
        )
    } else {
        let prior = &previous.as_ref().ok_or_else(invalid)?.turn;
        if output.is_none() {
            failed_at = failed_at.or(prior.failed_at);
            output = prior.output_end.zip(prior.output.clone());
        }
        (
            prior.cursor.clone(),
            prior.input_start,
            prior.input.clone(),
            last.unwrap_or_else(|| prior.last.clone()),
        )
    };
    let (output_end, output) =
        output.map_or((None, None), |(end, record)| (Some(end), Some(record)));
    let turn = Arc::new(Turn {
        cursor,
        input_start,
        input,
        last,
        output,
        output_end,
        failed_at,
        end: upper,
    });
    let mut cache = cache.lock().unwrap_or_else(|lock| lock.into_inner());
    if cache.len() >= 64 && !cache.contains_key(path) {
        if let Some(key) = cache.keys().next().cloned() {
            cache.remove(&key);
        }
    }
    // A concurrent reader may already have seen a later append on this file.
    if cache.get(path).is_none_or(|entry| {
        saved
            .as_ref()
            .is_some_and(|saved| Arc::ptr_eq(saved, entry))
            || entry.boundary.file != boundary.file
            || entry.boundary.offset <= upper
    }) {
        cache.insert(
            path.to_owned(),
            Arc::new(TurnCheckpoint {
                boundary,
                turn: turn.clone(),
                modified,
            }),
        );
    }
    Ok(turn)
}

pub(crate) fn full_record_for(compact_path: &Path, expected: &Value) -> io::Result<Option<Value>> {
    if compact_path.file_name().and_then(|name| name.to_str()) != Some("transcript.jsonl") {
        return Ok(None);
    }
    let Some(expected_type) = expected["type"].as_str() else {
        return Ok(None);
    };
    let Some(expected_step) = expected["step_index"].as_u64() else {
        return Ok(None);
    };
    let Some(expected_created_at) = expected["created_at"].as_str().filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let expected_status = expected["status"].as_str();
    let expected_source = expected
        .get("source_trajectory_step_info")
        .filter(|value| !value.is_null());
    let full_path = compact_path.with_file_name("transcript_full.jsonl");
    let mut file = match File::open(&full_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    let upper = metadata.len();
    if upper == 0 {
        return Ok(None);
    }
    let fid = file_id(&metadata)?;
    let modified = metadata.modified().ok();
    let lookup_key = (
        expected_type.to_owned(),
        expected_step,
        expected_created_at.to_owned(),
        expected_status.map(str::to_owned),
        expected_source.map(Value::to_string),
    );
    #[derive(Clone)]
    struct FullCacheEntry {
        file: String,
        len: u64,
        modified: Option<SystemTime>,
        lookup: (String, u64, String, Option<String>, Option<String>),
        result: Option<Value>,
    }
    static FULL_CACHE: OnceLock<Mutex<HashMap<PathBuf, FullCacheEntry>>> = OnceLock::new();
    let cache = FULL_CACHE.get_or_init(Mutex::default);
    if let Some(cached) = cache
        .lock()
        .unwrap_or_else(|lock| lock.into_inner())
        .get(&full_path)
    {
        if cached.file == fid
            && cached.len == upper
            && modified.is_some()
            && cached.modified == modified
            && cached.lookup == lookup_key
        {
            return Ok(cached.result.clone());
        }
    }
    // Skip an incomplete trailing line while the client is still appending.
    let mut scan_upper = upper;
    let mut last_byte = [0u8; 1];
    file.seek(SeekFrom::Start(upper - 1))?;
    file.read_exact(&mut last_byte)?;
    if last_byte[0] != b'\n' {
        let mut back = upper;
        let mut buf = vec![0u8; BLOCK_BYTES.min(upper) as usize];
        scan_upper = 0;
        while back > 0 {
            let start = back.saturating_sub(buf.len() as u64);
            let slice = &mut buf[..(back - start) as usize];
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(slice)?;
            if let Some(pos) = slice.iter().rposition(|b| *b == b'\n') {
                scan_upper = start + pos as u64 + 1;
                break;
            }
            back = start;
        }
    }
    let mut found = None;
    if scan_upper > 0 {
        scan_back(&mut file, 0, scan_upper, |_, _, mut record| {
            let actual_source = record
                .get("source_trajectory_step_info")
                .filter(|value| !value.is_null());
            if record["type"].as_str() != Some(expected_type)
                || record["step_index"].as_u64() != Some(expected_step)
                || record["created_at"].as_str() != Some(expected_created_at)
                || expected_status.is_some_and(|status| record["status"].as_str() != Some(status))
                || actual_source != expected_source
            {
                return Ok(false);
            }
            if let Some(fields) = record.as_object_mut() {
                fields.retain(|name, _| {
                    matches!(
                        name.as_str(),
                        "type"
                            | "status"
                            | "step_index"
                            | "created_at"
                            | "source_trajectory_step_info"
                            | "content"
                            | "tool_calls"
                            | "truncated_fields"
                            | "oversized"
                    )
                });
            }
            let still_truncated = record["oversized"] == true
                || record["truncated_fields"]
                    .as_array()
                    .is_some_and(|fields| {
                        fields
                            .iter()
                            .any(|field| field == "content" || field == "tool_calls")
                    });
            if !still_truncated {
                found = Some(record);
            }
            Ok(true)
        })?;
    }
    let mut guard = cache.lock().unwrap_or_else(|lock| lock.into_inner());
    if guard.len() >= 64 && !guard.contains_key(&full_path) {
        if let Some(oldest) = guard.keys().next().cloned() {
            guard.remove(&oldest);
        }
    }
    guard.insert(
        full_path,
        FullCacheEntry {
            file: fid,
            len: upper,
            modified,
            lookup: lookup_key,
            result: found.clone(),
        },
    );
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    #[test]
    fn cursors_distinguish_repeated_inputs_and_rotated_logs() {
        let dir = std::env::temp_dir().join(crate::store::gen_id(&format!(
            "antigravity-{}-",
            std::process::id()
        )));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("transcript.jsonl");
        let input = b"{\"type\":\"USER_INPUT\",\"content\":\"continue\"}\n";
        fs::write(&path, input).unwrap();
        let first = checkpoint(&path).unwrap();
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(input).unwrap();
        let expected = digest(b"continue");
        let next = matching_input(&path, "thread", Some(&first), &expected).unwrap().cursor;
        assert!(next.offset > first.offset);
        assert_eq!(latest_turn(&path).unwrap().cursor, next);
        drop(file);
        fs::rename(&path, dir.join("rotated.jsonl")).unwrap();
        fs::write(&path, input.repeat(2)).unwrap();
        assert!(matching_input(&path, "thread", Some(&first), &expected).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn witnessed_input_survives_a_later_distinct_prompt_but_not_a_replay() {
        let path = std::env::temp_dir().join(crate::store::gen_id("antigravity-later-input-"));
        let first = "{\"type\":\"USER_INPUT\",\"content\":\"original\"}\n";
        let later = "{\"type\":\"USER_INPUT\",\"content\":\"later\"}\n";
        fs::write(&path, "").unwrap();
        let fence = checkpoint(&path).unwrap();
        fs::write(&path, format!("{first}{later}")).unwrap();
        let original = matching_input(&path, "thread", Some(&fence), &digest(b"original")).unwrap();
        assert_eq!(original.cursor.offset, first.len() as u64);
        assert_eq!(original.body, "original");
        assert!(matching_input(&path, "thread", Some(&fence), &digest(b"later")).is_err());
        fs::write(&path, format!("{first}{later}{first}")).unwrap();
        assert!(matching_input(&path, "thread", Some(&fence), &digest(b"original")).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn oversized_user_input_metadata_keeps_the_native_message_identity() {
        let path = std::env::temp_dir().join(crate::store::gen_id("antigravity-large-input-"));
        let input = serde_json::json!({
            "type":"USER_INPUT", "step_index":15,"created_at":"2026-12-05T04:12:30.123456789Z", "content":"continue",
            "source_trajectory_step_info":{"cascade_id":"thread","trajectory_id":"trajectory","step_index":15},
            "metadata":"x".repeat(MAX_RECORD_BYTES as usize),
        });
        fs::write(&path, format!("{input}\n")).unwrap();
        let turn = latest_turn(&path).unwrap();
        let matched = matching_input(&path, "thread", None, &digest(b"continue")).unwrap();
        let identity = matched.identity.native_identity().unwrap();
        assert_eq!(identity.trajectory_id, "trajectory");
        assert_eq!(identity.nanos, 123_456_789);
        assert_eq!(Some(identity), turn.logged_input("thread").unwrap().native_identity());
        assert!(matching_input(&path, "another-thread", None, &digest(b"continue")).is_err());
        assert_eq!(matched.cursor, turn.cursor);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn oversized_native_metadata_keeps_bounded_visible_planner_output() {
        let path = std::env::temp_dir().join(crate::store::gen_id("antigravity-large-planner-"));
        let input = b"{\"type\":\"USER_INPUT\",\"content\":\"Dispatch: work\"}\n";
        let padding = "x".repeat(MAX_RECORD_BYTES as usize + 1);
        let mut file = File::create(&path).unwrap();
        file.write_all(input).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::json!({
                "type":"PLANNER_RESPONSE","status":"DONE","content":"visible result",
                "thinking":padding,"tool_calls":[]
            })
        )
        .unwrap();
        let result = latest_turn(&path).unwrap();
        assert!(planner_completed(&result.last));
        assert_eq!(result.output.as_ref().unwrap()["content"], "visible result");
        writeln!(
            file,
            "{}",
            serde_json::json!({
                "type":"PLANNER_RESPONSE","status":"DONE","content":padding,
            })
        )
        .unwrap();
        let result = latest_turn(&path).unwrap();
        assert!(!planner_completed(&result.last));
        assert_eq!(result.output.as_ref().unwrap()["oversized"], true);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn repeated_stop_projections_scan_only_log_appends_for_multiple_long_turns() {
        let root = std::env::temp_dir().join(crate::store::gen_id("antigravity-stop-projection-"));
        fs::create_dir(&root).unwrap();
        let paths = [root.join("a.jsonl"), root.join("b.jsonl")];
        let prompt = b"{\"type\":\"USER_INPUT\",\"content\":\"continue\"}\n";
        let tool = serde_json::json!({"type":"TOOL_RESULT","content":"x".repeat(64 * 1024)});
        let cursors = paths.each_ref().map(|path| {
            let mut file = File::create(path).unwrap();
            file.write_all(prompt).unwrap();
            for _ in 0..66 {
                writeln!(file, "{tool}").unwrap();
            }
            latest_input_cursor(path).unwrap()
        });
        SCANNED_LOG_BYTES.set(0);
        let started = std::time::Instant::now();
        for _ in 0..20 {
            for (path, cursor) in paths.iter().zip(&cursors) {
                assert_eq!(latest_input_cursor(path).unwrap(), *cursor);
            }
        }
        assert_eq!(SCANNED_LOG_BYTES.get(), 0);
        eprintln!(
            "40 unchanged long-turn projections took {:?}",
            started.elapsed()
        );
        let appended = b"{\"type\":\"TOOL_RESULT\",\"content\":\"tail\"}\n";
        for (path, cursor) in paths.iter().zip(&cursors) {
            let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
            file.write_all(appended).unwrap();
            assert_eq!(latest_input_cursor(path).unwrap(), *cursor);
        }
        assert_eq!(SCANNED_LOG_BYTES.get(), (2 * appended.len()) as u64);
        fs::rename(&paths[0], root.join("rotated.jsonl")).unwrap();
        fs::write(&paths[0], prompt).unwrap();
        assert_ne!(latest_input_cursor(&paths[0]).unwrap(), cursors[0]);
        fs::write(&paths[1], &prompt[..prompt.len() - 1]).unwrap();
        assert!(latest_input_cursor(&paths[1]).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
