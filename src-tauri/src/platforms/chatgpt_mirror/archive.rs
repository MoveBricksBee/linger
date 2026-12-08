//! On-demand history and full visible bodies. The live feed remains bounded;
//! this index keeps only small step summaries and exact JSONL record locations.
use super::*;
use std::io::{BufRead, BufReader};
use sha2::{Digest,Sha256};

const PAGE: usize = 100;
const BODY_PAGE: usize = 16_000;

#[derive(Clone, Copy)]
struct Span {
    at: u64,
    len: usize,
}
struct Row {
    step: Value,
    first: Span,
    latest: Span,
    supplement: Option<Value>,
    backing:Option<Box<Row>>,
}
struct Archive {
    path: PathBuf,
    offset: u64,
    reader: Reader,
    rows: HashMap<String, Row>,
    issues: std::collections::BTreeSet<String>,
    supplement_ids: HashSet<String>,
    supplement_removed: HashMap<String,u64>,
    supplement_cursor:u64,
    source_generation:String,
    reset_floor:u64,
    source_created:Option<std::time::SystemTime>,
    turn_start: u64,
}

impl Archive {
    fn new(path: PathBuf) -> Self {
        Self {
            reader: Reader::new(path.clone()),
            path,
            offset: 0,
            rows: HashMap::new(),
            issues: std::collections::BTreeSet::new(),
            supplement_ids:HashSet::new(),supplement_removed:HashMap::new(),supplement_cursor:0,
            source_generation:crate::store::gen_id("archive-source-"),reset_floor:0,source_created:None,turn_start:0,
        }
    }

    fn allocate_cursor(&mut self,source:u64)->u64{
        self.supplement_cursor=self.supplement_cursor.max(source).saturating_add(1);self.supplement_cursor
    }
    fn reset_source_index(&mut self){
        let floor=self.allocate_cursor(self.offset);
        self.offset=0;self.rows.clear();self.issues.clear();self.supplement_ids.clear();self.supplement_removed.clear();
        self.supplement_cursor=floor;self.reset_floor=floor;
        self.source_generation=crate::store::gen_id("archive-source-");self.reader=Reader::new(self.path.clone());self.source_created=None;self.turn_start=0;
    }
    fn select_source(&mut self,path:Option<PathBuf>){
        // A temporary DB miss keeps the last verified source and index. Only an
        // actual new source resets all clients, independently of their timing.
        if let Some(path)=path{if path!=self.path{self.path=path;self.reset_source_index();}}
    }

    fn refresh(&mut self) -> Result<(), String> {
        let file = fs::File::open(&self.path).map_err(|e| e.to_string())?;
        let metadata=file.metadata().map_err(|e|e.to_string())?;
        let created=metadata.created().ok();
        if metadata.len() < self.offset || self.source_created.is_some_and(|previous|created.is_some_and(|now|now!=previous)) {
            self.reset_source_index();
        }
        self.source_created=created;
        let mut input = BufReader::new(file);
        input
            .seek(SeekFrom::Start(self.offset))
            .map_err(|e| e.to_string())?;
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = input
                .read_until(b'\n', &mut line)
                .map_err(|e| e.to_string())?;
            if n == 0 || line.last() != Some(&b'\n') {
                break;
            }
            let span = Span {
                at: self.offset,
                len: n,
            };
            self.offset += n as u64;
            let Ok(record) = serde_json::from_slice::<Value>(&line) else {
                self.issues.insert("存在无法解析的执行记录".into());
                continue;
            };
            let p = &record["payload"];
            // Retain the turn boundary without exporting user scaffolding.
            let next_turn = p["turn_id"].as_str().filter(|id| !id.is_empty());
            if ((record["type"] == "turn_context" || record["type"] == "event_msg" && p["type"] == "task_started")
                && next_turn.is_some_and(|id| id != self.reader.turn))
                || record["type"] == "event_msg" && (p["type"] == "user_message" || p["item"]["type"] == "UserMessage")
            { self.turn_start = span.at; }
            if record["type"] == "event_msg" && p["item"].is_object() {
                let kind=p["item"]["type"].as_str().unwrap_or("");
                if !matches!(kind,"UserMessage"|"AgentMessage"|"Plan"|"Reasoning"|"ContextCompaction"|"SubAgentActivity"|"CollabAgentToolCall"|"CommandExecution"|"FileChange"|"McpToolCall"|"ImageView"|"Extension") {
                    self.issues.insert(format!("未识别的客户端事件：{}",clip(kind,80)));
                }
            }
            // Only the client's published summary, never raw_content or
            // encrypted reasoning. The list preview is separate from its body.
            if record["type"] == "event_msg"
                && matches!(p["type"].as_str(), Some("item_started" | "item_completed"))
                && matches!(
                    p["item"]["type"].as_str(),
                    Some("Reasoning" | "ContextCompaction")
                )
            {
                if let Some(id) = p["item"]["id"].as_str() {
                    let compact = p["item"]["type"] == "ContextCompaction";
                    let text = if compact {
                        "客户端已整理上下文".into()
                    } else {
                        published_summary(&p["item"])
                    };
                    {
                        let id = format!("codex-item-{id}");
                        let first = self.rows.get(&id).map(|row| row.first).unwrap_or(span);
                        let at = self
                            .rows
                            .get(&id)
                            .map(|row| row.step["createdAt"].clone())
                            .unwrap_or_else(|| record["timestamp"].clone());
                        let cursor=self.allocate_cursor(span.at);
                        self.rows.insert(id.clone(),Row { first,latest:span,supplement:None,backing:None,step:json!({"bubbleId":id,"nativeCursor":cursor,
                            "kind":"text","label":if compact{"上下文整理"}else if text.is_empty(){"思考"}else{"思考摘要"},
                            "detail":if text.is_empty(){"客户端思考阶段".into()}else{clip(&text,600)},"expandable":true,
                            "createdAt":at,"sequence":first.at,"revision":format!("{}:{}",span.at,span.len)}) });
                    }
                }
                continue;
            }
            if record["type"] == "event_msg"
                && matches!(p["type"].as_str(), Some("task_complete" | "task_aborted" | "turn_aborted"))
            {
                let cursor=self.allocate_cursor(span.at);
                for row in self.rows.values_mut() {
                    if row.supplement.is_none() && row.step["status"] == "loading" {
                        row.step["status"] = json!(if p["type"] != "task_complete" {
                            "cancelled"
                        } else {
                            "completed"
                        });
                        row.step["live"] = json!(false);
                        row.step["nativeCursor"] = json!(cursor);
                    }
                }
            }
            // A call result updates its original id, even after its large body
            // has been discarded from the metadata index.
            if let Some(id) = p["call_id"]
                .as_str()
                .and_then(|id| self.reader.calls.get(id))
            {
                if let Some(row) = self.rows.get(id) {
                    self.reader.bubbles.insert(
                        id.clone(),
                        tool(
                            id.clone(),
                            row.step["createdAt"].as_str().unwrap_or(""),
                            row.step["label"].as_str().unwrap_or("工具"),
                            "",
                            "",
                            "loading",
                        ),
                    );
                }
            }
            self.reader.record(&record);
            for (id, bubble) in std::mem::take(&mut self.reader.bubbles) {
                let Some(step) = crate::mirror::model::step_from_stream(&bubble, "") else {
                    continue;
                };
                let mut step = step.to_json();
                let turn = self.rows.get(&id).and_then(|row| row.step["facet"]["sourceTurnId"].as_str())
                    .filter(|id| !id.is_empty()).unwrap_or(&self.reader.turn);
                if !turn.is_empty() { step["facet"]["sourceTurnId"] = json!(turn); }
                step["nativeCursor"] = json!(self.allocate_cursor(span.at));
                step["detail"] = json!(clip(step["detail"].as_str().unwrap_or(""), 600));
                step["expandable"] = json!(true);
                if let Some(row) = self.rows.get_mut(&id) {
                    if let Some(backing)=row.backing.take(){row.first=backing.first;}
                    step["createdAt"] = row.step["createdAt"].clone();
                    step["sequence"] = json!(row.first.at);
                    step["revision"] = json!(format!("{}:{}", span.at, span.len));
                    row.step = step;
                    row.latest = span;
                    row.supplement=None;
                } else {
                    step["sequence"] = json!(span.at);
                    step["revision"] = json!(format!("{}:{}", span.at, span.len));
                    self.rows.insert(
                        id,
                        Row {
                            step,
                            first: span,
                            latest: span,
                            supplement:None,
                            backing:None,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    fn history(&self, session: &str, before: Option<&str>) -> Result<Value, String> {
        let mut rows = self.rows.values().collect::<Vec<_>>();
        rows.sort_by_key(|row| row.first.at);
        let end = match before.filter(|s| !s.is_empty()) {
            Some(id) => rows
                .iter()
                .position(|row| row.step["bubbleId"] == id)
                .ok_or("记录已更新，请刷新历史")?,
            None => rows.len(),
        };
        let start = end.saturating_sub(PAGE);
        Ok(
            json!({"composerId":session,"steps":rows[start..end].iter().map(|row| &row.step).collect::<Vec<_>>(),
            "totalSteps":rows.len(),"hasMore":start>0,"before":rows.get(start).map(|row| &row.step["bubbleId"])}),
        )
    }

    fn record_at(&self, span: Span) -> Result<Value, String> {
        let mut file = fs::File::open(&self.path).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(span.at))
            .map_err(|e| e.to_string())?;
        let mut bytes = vec![0; span.len];
        file.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    fn merge_file_supplement(&mut self,records:Vec<Value>,cwd:&str){
        let mut keep=HashSet::new();
        for record in records{
            // Reuse an existing exact item identity. A patchUpdated snapshot
            // replaces an older rollout preview instead of creating a duplicate.
            let existing=self.rows.iter().filter(|(_,row)|row.step["facet"]["activity"]=="file"
                && row.step["facet"]["sourceThreadId"]==record["threadId"]
                && row.step["facet"]["sourceTurnId"]==record["turnId"]
                && row.step["facet"]["sourceItemId"]==record["itemId"]).min_by_key(|(_,row)|row.supplement.is_some());
            let id=existing.map(|(id,_)|id.clone()).unwrap_or_else(||format!("codex-item-native-file-{}",sha_key(&record)));
            keep.insert(id.clone());
            // A terminal rollout event can arrive after the last captured
            // in-progress event. Never regress that authoritative completion.
            if existing.is_some_and(|(_,row)|row.supplement.is_none() && row.step["status"]!="loading" && record["status"]=="inProgress"){continue;}
            let revision=format!("sdk-file:{}",record["revision"].as_str().unwrap_or(""));
            if self.rows.get(&id).is_some_and(|row|row.supplement.is_some() && row.step["revision"]==revision){continue;}
            let normalized=normalized_file_record(&record,&id);
            let mut reader=Reader::new(PathBuf::new());reader.cwd=cwd.into();
            reader.thread=record["threadId"].as_str().unwrap_or("").into();reader.turn=record["turnId"].as_str().unwrap_or("").into();
            reader.record(&normalized);
            let Some(bubble)=reader.bubbles.remove(&id)else{continue;};
            let Some(step)=crate::mirror::model::step_from_stream(&bubble,"")else{continue;};
            let mut step=step.to_json();
            step["nativeCursor"]=json!(self.allocate_cursor(self.offset));step["revision"]=json!(revision);step["expandable"]=json!(true);
            let at=record["createdAt"].as_str().unwrap_or("");
            let sequence=self.rows.get(&id).map(|row|row.first.at).unwrap_or_else(||self.rows.values().filter(|row|
                row.supplement.is_none() && row.step["createdAt"].as_str().is_some_and(|value|value<=at)).map(|row|row.first.at).max().unwrap_or(0)+1);
            step["sequence"]=json!(sequence);
            step["facet"]["previewComplete"]=record["previewComplete"].clone();
            step["facet"]["sourceItemId"]=record["itemId"].clone();
            let backing=self.rows.remove(&id).and_then(|mut previous|{
                if previous.supplement.is_some(){previous.backing.take()}else{Some(Box::new(previous))}
            });
            self.rows.insert(id,Row{step,first:Span{at:sequence,len:0},latest:Span{at:self.offset,len:0},supplement:Some(normalized),backing});
        }
        for removed in self.supplement_ids.difference(&keep).cloned().collect::<Vec<_>>(){
            if self.rows.get(&removed).is_some_and(|row|row.supplement.is_some()){
                let mut previous=self.rows.remove(&removed).expect("existing supplement row");
                let cursor=self.allocate_cursor(self.offset);
                if let Some(mut backing)=previous.backing.take(){
                    backing.step["nativeCursor"]=json!(cursor);
                    self.rows.insert(removed.clone(),*backing);self.supplement_removed.remove(&removed);
                }else{self.supplement_removed.insert(removed,cursor);}
            }
        }
        self.supplement_ids=keep;
        if self.supplement_removed.len()>256{let floor=self.supplement_cursor.saturating_sub(256);self.supplement_removed.retain(|_,cursor|*cursor>=floor);}
    }

    // Cursor-based native presentation has no recent-window limit. Large bodies
    // stay on disk and use the revision-checked body reader.
    fn native(&self, since: u64) -> Value {
        let cursor=self.offset.max(self.supplement_cursor);
        let reset = since > cursor || (since!=0 && since<self.reset_floor);
        let since = if reset { 0 } else { since };
        let mut steps = Vec::new();
        let mut removed = Vec::new();
        removed.extend(self.supplement_removed.iter().filter(|(_,cursor)|since!=0 && **cursor>=since).map(|(id,_)|id.as_str()));
        let mut total = 0;
        for (id, row) in &self.rows {
            let native = id.starts_with("codex-output-") || id.starts_with("codex-item-")
                && (row.step["facet"]["type"] == "chatgpt"
                    || (row.step["kind"] == "text" && row.step["label"] == "回复"));
            let pending = id.starts_with("codex-call-") && row.step["label"] == "exec"
                && row.step["status"] == "loading";
            if native || pending { total += 1; }
            let changed = row.step["nativeCursor"].as_u64().unwrap_or(row.latest.at);
            if since != 0 && changed < since { continue; }
            if native || pending { steps.push(row.step.clone()); }
            else if id.starts_with("codex-call-") { removed.push(id); }
        }
        steps.sort_by_key(|step| step["sequence"].as_u64().unwrap_or(0));
        json!({"steps":steps,"removed":removed,"totalSteps":total,
            "cursor":cursor,"reset":reset,"turnStart":self.turn_start,"turnId":self.reader.turn,
            "sourceGeneration":self.source_generation,"warning":self.issues.iter().cloned().collect::<Vec<_>>().join("；")})
    }

    // Detail entry is one read, just like the transcript. Do not replay the
    // bounded live reader or make a network round trip for every paragraph.
    // Tool output stays lazy; the visible text uses the same exact body reader.
    fn snapshot(&self, session: &str) -> Result<Value, String> {
        let mut snapshot = self.native(0);
        for step in snapshot["steps"].as_array_mut().expect("native steps") {
            if step["kind"] != "text" || step["facet"]["activity"] != "text" { continue; }
            let id = step["bubbleId"].as_str().ok_or("执行记录标识无效")?;
            let row = self.rows.get(id).ok_or("找不到这条执行记录")?;
            let first = self.record_at(row.first)?;
            let latest = if row.first.at == row.latest.at { first.clone() } else { self.record_at(row.latest)? };
            step["detail"] = json!(full_body(&first, &latest));
            step["_fullRevision"] = step["revision"].clone();
        }
        snapshot["composerId"] = json!(session);
        snapshot["order"] = json!(snapshot["steps"].as_array().expect("native steps").iter().map(|step| &step["bubbleId"]).collect::<Vec<_>>());
        snapshot["archiveSnapshot"] = json!(true);
        snapshot["ts"] = json!(crate::store::now_ms());
        Ok(snapshot)
    }

    fn file_body(&self, id: &str, path: &str, revision: Option<&str>) -> Result<Value, String> {
        let row = self.rows.get(id).ok_or("找不到这条文件修改记录")?;
        let rev = row_revision(row);
        if revision.filter(|v| !v.is_empty()).is_some_and(|v| v != rev) {
            return Err("文件修改记录已更新，请重试".into());
        }
        let record = if let Some(record)=&row.supplement{record.clone()}else{self.record_at(row.latest)?};
        let item = &record["payload"]["item"];
        if item["type"] != "FileChange" { return Err("此步骤不是文件修改".into()); }
        let change = item["changes"].as_object().and_then(|files| files.get(path))
            .ok_or("该步骤没有此文件的修改")?;
        let diff = file_diff(change);
        let mut lines = Vec::new();
        let mut number = 0usize;
        let mut in_hunk = false;
        for line in diff.lines() {
            if line.starts_with("@@") {
                in_hunk = true;
                number = line.split(" +").nth(1).and_then(|s| s.split([',', ' ']).next())
                    .and_then(|s| s.parse().ok()).unwrap_or(0);
                continue;
            }
            if !in_hunk && (line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff --git ")
                || line.starts_with("index ")) || line.starts_with("\\ No newline") { continue; }
            let (kind, text) = match line.chars().next() {
                Some('+') => ("+", &line[1..]),
                Some('-') => ("-", &line[1..]),
                Some(' ') => (" ", &line[1..]),
                _ => continue,
            };
            lines.push(json!({"t":kind,"n":if kind == "-" {None}else{Some(number)},"s":text}));
            if kind != "-" { number += 1; }
        }
        Ok(json!({"kind":"diff","lines":lines,"total":lines.len(),"truncated":false,
            "partial":change["unified_diff"].is_string(),"revision":rev}))
    }

    fn body(&self, id: &str, offset: usize, revision: Option<&str>) -> Result<Value, String> {
        let row = self.rows.get(id).ok_or("找不到这条执行记录")?;
        let rev = row_revision(row);
        if revision.filter(|v| !v.is_empty()).is_some_and(|v| v != rev) {
            return Err("步骤内容已更新，请刷新正文".into());
        }
        let first = if let Some(record)=&row.supplement{record.clone()}else{self.record_at(row.first)?};
        let latest = if row.supplement.is_some() || row.first.at == row.latest.at {
            first.clone()
        } else {
            self.record_at(row.latest)?
        };
        let text = if id.starts_with("codex-output-") {
            let p = &latest["payload"];
            crate::artifacts::output_links(if latest["type"] == "response_item" { &p["output"] } else { &p["item"]["result"] })
        } else { full_body(&first, &latest) };
        let total = text.chars().count();
        if offset > total {
            return Err("正文位置已失效，请刷新正文".into());
        }
        let part = text
            .chars()
            .skip(offset)
            .take(BODY_PAGE)
            .collect::<String>();
        let next = offset + part.chars().count();
        let mut page = json!({"bubbleId":id,"text":part,"offset":offset,"nextOffset":next,"totalChars":total,
            "done":next==total,"revision":rev});
        let item = &latest["payload"]["item"];
        if first["type"] != "response_item" && item["type"] == "CommandExecution" {
            let raw = command(item);
            let (script, start) = super::command_script(item).unwrap_or((&raw, 0));
            page["terminal"] = json!({"commandStart":start,"commandChars":script.chars().count(),
                "outputStart":raw.chars().count()+2,
                "outputChars":item["aggregated_output"].as_str().unwrap_or("").chars().count(),
                "shell":super::command_shell(item),"exitCode":item["exit_code"]});
        }
        if first["type"] == "response_item" {
            let input = first["payload"]["input"].as_str().or_else(||first["payload"]["arguments"].as_str()).unwrap_or("");
            page["presentation"] = json!({"inputChars":input.chars().count(),"outputStart":input.chars().count()+2,
                "language":if matches!(first["payload"]["name"].as_str(),Some("exec"|"wait")){"javascript"}else{""}});
        } else if item["type"] == "McpToolCall" {
            let input = item["arguments"].to_string();
            page["presentation"] = json!({"inputChars":input.chars().count(),"outputStart":input.chars().count()+2,"language":"json"});
        } else if item["type"] == "ImageView" {
            page["presentation"] = json!({"inputChars":0,"outputStart":total,"view":"image","path":row.step["facet"]["fullPath"]});
        } else if item["type"] == "Extension" {
            page["presentation"] = json!({"inputChars":0,"outputStart":0,"view":"web"});
        }
        Ok(page)
    }

    fn preview(&self, id: &str, requested: &str) -> Result<Value, String> {
        let row = self.rows.get(id).ok_or("找不到这条执行记录")?;
        let facet = &row.step["facet"];
        let path = if facet["view"] == "image" {
            let path = facet["fullPath"].as_str().ok_or("图片没有路径")?;
            if requested != path { return Err("文件不属于这条记录".into()); }
            path
        } else {
            facet["files"].as_array().and_then(|files|files.iter().find(|file|
                file["changePath"].as_str()==Some(requested)||file["fullPath"].as_str()==Some(requested)))
                .and_then(|file|file["fullPath"].as_str()).ok_or("文件不属于这条记录")?
        };
        let path = PathBuf::from(path);
        let path = if path.is_absolute() {path} else {PathBuf::from(&self.reader.cwd).join(path)};
        if !path.is_absolute() {return Err("文件没有完整路径".into());}
        crate::artifacts::preview_local(&path.to_string_lossy())
    }
}

fn row_revision(row:&Row)->String{
    if row.supplement.is_some(){row.step["revision"].as_str().unwrap_or("").into()}else{format!("{}:{}",row.latest.at,row.latest.len)}
}
fn sha_key(record:&Value)->String{
    format!("{:x}",Sha256::digest(serde_json::to_vec(&json!([record["threadId"],record["turnId"],record["itemId"]])).unwrap_or_default()))
}
fn normalized_file_record(record:&Value,id:&str)->Value{
    let mut changes=serde_json::Map::new();
    for change in record["changes"].as_array().into_iter().flatten(){
        if let (Some(path),Some(kind),Some(diff))=(change["path"].as_str(),change["kind"]["type"].as_str(),change["diff"].as_str()){
            let mut value=match kind{
                "add"|"delete"=>json!({"type":kind,"content":diff}),
                "update"=>json!({"type":kind,"unified_diff":diff}),
                _=>continue,
            };
            if kind=="update"{if let Some(path)=change["kind"].get("move_path"){value["move_path"]=path.clone();}}
            changes.insert(path.into(),value);
        }
    }
    json!({"timestamp":record["createdAt"],"type":"event_msg","payload":{"type":"item_completed",
        "item":{"type":"FileChange","id":id.strip_prefix("codex-item-").unwrap_or(id),"status":record["status"],
            "changes":changes,"stderr":record["previewError"]}}})
}
pub(super) fn file_supplement_bubbles(records:&[Value],cwd:&str)->Vec<Value>{
    records.iter().filter_map(|record|{
        let id=format!("codex-item-native-file-{}",sha_key(record));
        let mut reader=Reader::new(PathBuf::new());reader.cwd=cwd.into();
        reader.thread=record["threadId"].as_str()?.into();reader.turn=record["turnId"].as_str()?.into();
        reader.record(&normalized_file_record(record,&id));
        let mut bubble=reader.bubbles.remove(&id)?;
        bubble["tool"]["display"]["sourceItemId"]=record["itemId"].clone();
        bubble["tool"]["display"]["previewComplete"]=record["previewComplete"].clone();
        Some(bubble)
    }).collect()
}

pub(super) fn full_text(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    if v.is_object() {
        return full_text(&v["content"]);
    }
    v.as_array()
        .map(|rows| {
            rows.iter()
                .filter(|row| {
                    matches!(
                        row["type"].as_str(),
                        Some("Text" | "text" | "input_text" | "output_text")
                    )
                })
                .filter_map(|row| row["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn full_result(v: &Value) -> String {
    let mut parts = Vec::new();
    let text = full_text(v);
    if !text.is_empty() {
        parts.push(text);
    }
    for key in ["structuredContent", "error"] {
        if let Some(value) = v.get(key).filter(|value| !value.is_null()) {
            parts.push(format!(
                "{key}\n{}",
                serde_json::to_string_pretty(value).unwrap_or_default()
            ));
        }
    }
    if parts.is_empty() && !v.is_null() && !v.is_string() {
        parts.push(serde_json::to_string_pretty(v).unwrap_or_default());
    }
    parts.join("\n\n")
}

fn command(item: &Value) -> String {
    item["command"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            item["command"].as_array().map(|parts| {
                parts
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            item["parsed_cmd"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|r| r["cmd"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        })
}

fn published_summary(item: &Value) -> String {
    if let Some(text) = item["summary_text"].as_str() {
        return text.to_owned();
    }
    item["summary_text"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn full_body(first: &Value, latest: &Value) -> String {
    let p = &latest["payload"];
    if first["type"] == "response_item" {
        let arg = first["payload"]["input"]
            .as_str()
            .or_else(|| first["payload"]["arguments"].as_str())
            .unwrap_or("");
        return format!(
            "{}\n\n{}",
            arg,
            if p["output"].is_null() {
                String::new()
            } else {
                full_result(&p["output"])
            }
        );
    }
    let item = &p["item"];
    match item["type"].as_str().unwrap_or("") {
        "AgentMessage" => crate::artifacts::enrich(&full_text(&item["content"])),
        "Plan" => crate::artifacts::enrich(&full_text(&item["text"])),
        "CommandExecution" => format!(
            "{}\n\n{}{}",
            command(item),
            item["aggregated_output"].as_str().unwrap_or(""),
            item["exit_code"]
                .as_i64()
                .map(|code| format!("\n\n退出码：{code}"))
                .unwrap_or_default()
        ),
        "FileChange" => format!(
            "{}\n\n{}\n{}",
            item["changes"]
                .as_object()
                .map(|files| {
                    files
                        .iter()
                        .map(|(path, c)| {
                            format!("{path}\n{}", file_diff(c))
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n")
                })
                .unwrap_or_default(),
            item["stdout"].as_str().unwrap_or(""),
            item["stderr"].as_str().unwrap_or("")
        ),
        "McpToolCall" => format!("{}\n\n{}", item["arguments"], full_result(&item["result"])),
        "ImageView" => item["path"].as_str().unwrap_or("").to_owned(),
        "Reasoning" => {
            let summary = published_summary(item);
            if summary.is_empty() {
                "客户端思考阶段".into()
            } else {
                summary
            }
        }
        "ContextCompaction" => "客户端已整理上下文".into(),
        "SubAgentActivity" => subagent_summary(item),
        "CollabAgentToolCall" => collab_body(item),
        "Extension" if item["kind"] == "image_gen.generation" => {
            item["result"].as_str().and_then(|raw| crate::artifacts::publish_base64(raw,
                "image/png", &format!("{}.png",item["id"].as_str().unwrap_or("generated"))))
                .map(|url| format!("[生成图片]({url})")).unwrap_or_default()
        }
        "Extension" => {
            let mut visible = serde_json::Map::new();
            for key in ["kind", "query", "action", "results"] {
                if let Some(value) = item.get(key) {
                    visible.insert(key.into(), value.clone());
                }
            }
            serde_json::to_string_pretty(&visible).unwrap_or_default()
        }
        _ => String::new(), // Never exports user scaffolding or reasoning payloads.
    }
}

static CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<Archive>>>>> = OnceLock::new();

fn cache_key(store: &Store, session: &str, thread: &str) -> PathBuf {
    store.dir().join("chatgpt-native").join(format!("archive-{:x}",
        Sha256::digest(serde_json::to_vec(&(session,thread)).unwrap_or_default())))
}

pub(super) fn forget(store: &Store, session: &str, thread: &str) {
    if let Some(cache) = CACHE.get() {
        cache.lock().unwrap().remove(&cache_key(store, session, thread));
    }
}

fn cached(key: PathBuf) -> Arc<Mutex<Archive>> {
    let mut cache = CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    if let Some(archive) = cache.get(&key) {
        return archive.clone();
    }
    if cache.len() >= 4 {
        if let Some(key) = cache.keys().next().cloned() {
            cache.remove(&key);
        }
    }
    let archive = Arc::new(Mutex::new(Archive::new(PathBuf::new())));
    cache.insert(key, archive.clone());
    archive
}

pub fn query(app: &tauri::AppHandle, session: &str, request: &Value) -> Result<Value, String> {
    query_store(&app.state::<Store>(), session, request)
}

fn query_store(store: &Store, session: &str, request: &Value) -> Result<Value, String> {
    if crate::platforms::chatgpt_lifecycle::is_deleted(store, session) {
        return Err("原会话已在 ChatGPT 删除".into());
    }
    if !crate::commands::session_is_chatgpt(store, session) {
        return Err("此会话暂不支持完整执行记录".into());
    }
    if !crate::platforms::chatgpt_native::is_silent(store, session) {
        crate::platforms::chatgpt_desktop::resolve_thread_binding(store, session);
    }
    let supplements = crate::platforms::chatgpt_native::file_change_history(store, session);
    let sdk_source = crate::platforms::chatgpt_workspaces::rollout_source(store, session);
    let thread=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).and_then(|s|s.extra.get("chatgptThreadId")).and_then(Value::as_str).map(str::to_owned)).unwrap_or_default();
    let key=cache_key(store, session, &thread);
    let archive = cached(key);
    let mut archive = archive.lock().map_err(|e| e.to_string())?;
    let sdk_path=sdk_source.and_then(|(path,indexed)|if indexed || !archive.path.is_file(){Some(path)}else{None});
    archive.select_source(sdk_path);
    if !archive.path.as_os_str().is_empty() {
        archive.refresh()?;
    } else if archive.rows.is_empty() && supplements.is_empty() {
        // A phone can open a new turn before Codex has created or indexed its rollout.
        if request["kind"] != "native" {
            return Err("尚未找到此会话的执行记录".into());
        }
        let has_reply = !thread.is_empty() && store.read(|data| {
            data.sessions.sessions.iter().find(|row| row.id == session).is_some_and(|row| {
                row.messages.iter().any(|message| {
                    message.role == "assistant" && !message.body.trim_start().starts_with('⏳')
                })
            })
        });
        if has_reply && !crate::platforms::chatgpt_desktop::is_generating(session) {
            return Err("此会话的执行记录暂时不可用".into());
        }
        return Ok(json!({"sourcePending": true}));
    }
    archive.merge_file_supplement(supplements,&store.session_workspace(session).unwrap_or_default());
    let changed=request["sourceGeneration"].as_str().is_some_and(|value|value!=archive.source_generation);
    if changed && request["kind"]!="native" && request["kind"]!="snapshot"{return Err("执行记录来源已更新，请刷新后重试".into());}
    let result=if request["kind"] == "snapshot" {
        archive.snapshot(session)
    } else if request["kind"] == "native" {
        let mut value=archive.native(if changed{0}else{request["since"].as_u64().unwrap_or(0)});
        if changed{value["reset"]=json!(true);}Ok(value)
    } else if request["kind"] == "preview" {
        archive.preview(request["bubbleId"].as_str().unwrap_or(""),request["path"].as_str().unwrap_or(""))
    } else if request["kind"] == "file" {
        archive.file_body(request["bubbleId"].as_str().unwrap_or(""),
            request["path"].as_str().unwrap_or(""), request["revision"].as_str())
    } else if request["kind"] == "body" {
        archive.body(
            request["bubbleId"].as_str().unwrap_or(""),
            request["offset"].as_u64().unwrap_or(0) as usize,
            request["revision"].as_str(),
        )
    } else {
        let mut page = archive.history(session, request["before"].as_str())?;
        page["watched"] = json!(request["watch"]
            .as_array()
            .into_iter()
            .flatten()
            .take(32)
            .filter_map(Value::as_str)
            .filter_map(|id| archive.rows.get(id))
            .map(|row| &row.step)
            .collect::<Vec<_>>());
        Ok(page)
    };
    let mut value=result?;value["sourceGeneration"]=json!(archive.source_generation);Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    #[test]
    fn archive_lookup_distinguishes_initial_delay_from_missing_history_and_recovers() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-archive-source-test-"));
        let store = Store::load(root.join("store"));
        let path = root.join("rollout.jsonl");
        let session = crate::store::gen_id("chatgpt-archive-source-test-");
        let thread = crate::store::gen_id("archive-source-test-thread-");
        store.mutate_sessions(|data| {
            data.sessions = serde_json::from_value(json!([{
                "id": session, "title": "Archive source", "platform": "chatgpt",
                "chatgptThreadId": thread, "chatgptTransport": "silent",
                "workspace": root, "workspace_source": "authoritative",
                "chatgptNativeRolloutPath": path,
                "messages": [{"id":"q","role":"user","ts":1,"body":"Check the rollout"}]
            }])).unwrap();
        }).unwrap();
        let request = json!({"kind": "native"});
        assert_eq!(query_store(&store, &session, &request).unwrap(), json!({"sourcePending": true}));
        store.mutate_sessions(|data| {
            data.sessions[0].messages.push(serde_json::from_value(json!({
                "id":"a","role":"assistant","ts":2,"body":"Execution completed"
            })).unwrap());
        }).unwrap();
        assert_eq!(query_store(&store, &session, &request).unwrap_err(), "此会话的执行记录暂时不可用");

        fs::write(&path, format!("{}\n{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":thread,"cwd":root}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-fixture"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{
                "id":"command","type":"CommandExecution","command":"echo fixture","status":"completed"
            }}})
        )).unwrap();
        let recovered = query_store(&store, &session, &request).unwrap();
        assert_eq!(recovered["totalSteps"], 1);
        assert_eq!(recovered["steps"][0]["bubbleId"], "codex-item-command");
        fs::remove_file(path).unwrap();
        assert!(query_store(&store, &session, &request).is_err(), "A previously opened source that disappears is a read failure");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bound_silent_archive_follows_its_profile_before_and_after_indexing() {
        use crate::platforms::chatgpt_workspaces::{rollout_path, rollout_source};
        use rusqlite::Connection;

        let root = std::env::temp_dir().join(crate::store::gen_id("linger-bound-rollout-"));
        let store = Store::load(root.join("store"));
        let bound = root.join("bound-profile");
        let active = root.join("active-profile");
        let workspace = root.join("project");
        for directory in [store.dir().to_owned(), bound.join("sessions"), active.join("sessions"), workspace.clone()] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::write(store.dir().join("codex-client-accounts.json"), json!({
            "selectionVersion": 1, "revision": 2, "generation": 2, "activeId": "active",
            "automatic": false, "note": "",
            "accounts": [
                { "id": "bound", "directory": bound, "userId": "bound-user", "accountId": "bound-account", "label": "Bound" },
                { "id": "active", "directory": active, "userId": "active-user", "accountId": "active-account", "label": "Active" }
            ]
        }).to_string()).unwrap();

        let session = "chatgpt-bound-rollout";
        let thread = "bound-thread";
        let bound_path = bound.join("sessions/rollout.jsonl");
        let active_path = active.join("sessions/rollout.jsonl");
        let meta = |thread: &str| json!({"type":"session_meta","payload":{"id":thread,"cwd":workspace}});
        let command = |id: &str| json!({"type":"event_msg","payload":{"type":"item_completed","item":{
            "id":id,"type":"CommandExecution","command":"echo fixture","status":"completed"
        }}});
        fs::write(&active_path, format!("{}\n{}\n", meta(thread), command("other-profile"))).unwrap();
        store.mutate_sessions(|data| {
            data.sessions = serde_json::from_value(json!([{
                "id": session, "title": "Bound silent rollout", "platform": "chatgpt",
                "chatgptThreadId": thread, "chatgptTransport": "silent",
                "workspace": workspace, "workspace_source": "authoritative",
                "chatgptNativeRolloutPath": active_path,
                "chatgptClientAccountBinding": {"id":"bound","userId":"bound-user","accountId":"bound-account","generation":1}
            }])).unwrap();
        }).unwrap();
        let native = json!({"kind":"native"});
        assert_eq!(query_store(&store, session, &native).unwrap(), json!({"sourcePending":true}));

        store.mutate_sessions(|data| {
            data.sessions[0].extra.insert("chatgptNativeRolloutPath".into(), json!(bound_path));
        }).unwrap();
        fs::write(&bound_path, format!("{}\n", meta("different-thread"))).unwrap();
        assert!(rollout_path(&store, session).is_none());

        fs::write(&bound_path, format!("{}\n{}\n", meta(thread), command("first"))).unwrap();
        let canonical = bound_path.canonicalize().unwrap();
        assert_eq!(rollout_source(&store, session), Some((canonical.clone(), false)));
        let initial = query_store(&store, session, &native).unwrap();
        assert_eq!(initial["steps"][0]["bubbleId"], "codex-item-first");

        let db = Connection::open(bound.join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT);").unwrap();
        db.execute("INSERT INTO threads VALUES (?1, ?2)", rusqlite::params![thread, canonical.to_str().unwrap()]).unwrap();
        store.mutate_sessions(|data| {
            data.sessions[0].extra.remove("chatgptNativeRolloutPath");
        }).unwrap();
        assert_eq!(rollout_source(&store, session), Some((canonical, true)));
        let mut file = fs::OpenOptions::new().append(true).open(bound_path).unwrap();
        writeln!(file, "{}", command("second")).unwrap();
        let delta = query_store(&store, session, &json!({
            "kind":"native","since":initial["cursor"],"sourceGeneration":initial["sourceGeneration"]
        })).unwrap();
        assert_eq!(delta["totalSteps"], 2);
        assert_eq!(delta["steps"].as_array().unwrap().len(), 1);
        assert_eq!(delta["steps"][0]["bubbleId"], "codex-item-second");
        drop(file);
        drop(db);
        forget(&store, session, thread);
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }

    fn supplement_file(turn:&str,item:&str,revision:&str,diff:&str)->Value {
        json!({"source":"sdk","threadId":"thread-owned","turnId":turn,"itemId":item,"status":"inProgress",
            "revision":revision,"previewComplete":true,"previewError":"","createdAt":"2026-10-27T00:00:00Z","updatedAt":1,
            "changes":[{"path":"src/a.rs","kind":{"type":"update","move_path":null},"diff":diff}]})
    }

    #[test]
    fn reviewed_archive_late_source_resets_every_old_cursor_and_keeps_one_canonical_file() {
        let mut archive=Archive::new(PathBuf::new());
        let supplement=supplement_file("turn-late","file-late","sdk-late","@@ -1 +1 @@\n-old\n+SUPPLEMENT_LATE");
        archive.merge_file_supplement(vec![supplement.clone()],"C:/fixture");
        let before=archive.native(0);let cursor=before["cursor"].as_u64().unwrap();
        let generation=before["sourceGeneration"].clone();
        let (path,_)=fixture(&[
            json!({"type":"session_meta","payload":{"id":"thread-owned","cwd":"C:/fixture"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-late"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"file-late","type":"FileChange","status":"completed","changes":{"src/a.rs":{"type":"update","unified_diff":"@@ -1 +1 @@\n-old\n+CANONICAL_LATE"}}}}})]);
        archive.select_source(Some(path.clone()));archive.refresh().unwrap();archive.merge_file_supplement(vec![supplement],"C:/fixture");
        for stale in [cursor,cursor] {
            let next=archive.native(stale);assert_eq!(next["reset"],true,"each client independently resets its own pre-source cursor");
            assert_ne!(next["sourceGeneration"],generation);assert_eq!(next["totalSteps"],1);
            assert_eq!(next["steps"].as_array().unwrap().len(),1);assert!(next["cursor"].as_u64().unwrap()>cursor);
        }
        let current=archive.native(0);let current_cursor=current["cursor"].as_u64().unwrap();let current_generation=current["sourceGeneration"].clone();
        archive.select_source(None);archive.refresh().unwrap();
        assert_eq!(archive.path,path,"temporary DB miss retains the verified file");
        assert_eq!(archive.native(current_cursor)["sourceGeneration"],current_generation);
        assert_eq!(archive.native(current_cursor)["reset"],false);
        archive.merge_file_supplement(vec![],"C:/fixture");
        let canonical=archive.native(0);assert_eq!(canonical["totalSteps"],1);
        let id=canonical["steps"][0]["bubbleId"].as_str().unwrap();
        assert!(archive.body(id,0,None).unwrap()["text"].as_str().unwrap().contains("CANONICAL_LATE"));
        let _=fs::remove_file(path);
    }

    #[test]
    fn reviewed_archive_short_replacement_keeps_terminal_updates_above_every_previous_cursor() {
        let (path,_)=fixture(&[
            json!({"type":"session_meta","payload":{"id":"thread-owned","cwd":"C:/fixture"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"short-turn"}}),
            json!({"type":"event_msg","payload":{"type":"item_started","item":{"id":"command","type":"CommandExecution","command":"echo fixture","status":"inProgress"}}})]);
        let mut archive=Archive::new(PathBuf::new());archive.supplement_cursor=1_000_000;
        archive.select_source(Some(path.clone()));archive.refresh().unwrap();
        let loading=archive.native(0);let cursor=loading["cursor"].as_u64().unwrap();let generation=loading["sourceGeneration"].clone();
        assert!(cursor>1_000_000);assert_eq!(loading["steps"][0]["status"],"loading");
        let mut file=fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file,"{}",json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"short-turn"}})).unwrap();file.flush().unwrap();
        archive.refresh().unwrap();let completed=archive.native(cursor);
        assert!(completed["cursor"].as_u64().unwrap()>cursor);assert_eq!(completed["steps"][0]["status"],"completed","terminal mutation cannot disappear below a previous source's cursor floor");
        let fresh_cursor=completed["cursor"].as_u64().unwrap();
        fs::write(&path,format!("{}\n",json!({"type":"session_meta","payload":{"id":"thread-owned","cwd":"C:/fixture"}}))).unwrap();
        archive.refresh().unwrap();let truncated=archive.native(fresh_cursor);
        assert_eq!(truncated["reset"],true);assert_ne!(truncated["sourceGeneration"],generation);assert!(truncated["cursor"].as_u64().unwrap()>fresh_cursor);
        assert_eq!(archive.native(cursor)["reset"],true,"an independently delayed old client must also reset after same-path truncation");
        let _=fs::remove_file(path);
    }

    #[test]
    fn sdk_file_supplement_updates_exact_item_with_revision_checked_body_and_files() {
        let mut archive=Archive::new(PathBuf::new());
        let first=supplement_file("turn-one","same-item","v1","@@ -1 +1 @@\n-old\n+FIRST_SDK_DIFF");
        archive.merge_file_supplement(vec![first.clone()],"C:/fixture");
        let native=archive.native(0);let id=native["steps"][0]["bubbleId"].as_str().unwrap().to_owned();
        assert_eq!(native["steps"][0]["status"],"loading","approval/published intent cannot claim applied");
        assert!(archive.body(&id,0,Some("sdk-file:v1")).unwrap()["text"].as_str().unwrap().contains("FIRST_SDK_DIFF"));
        assert!(archive.file_body(&id,"src/a.rs",Some("sdk-file:v1")).unwrap().to_string().contains("FIRST_SDK_DIFF"));
        assert!(archive.file_body(&id,"../unrelated",None).is_err());assert!(archive.preview(&id,"C:/outside/secret.txt").is_err());
        let cursor=native["cursor"].as_u64().unwrap();let mut patch=first;patch["revision"]=json!("v2");
        patch["changes"][0]["diff"]=json!("@@ -1 +1 @@\n-old\n+SECOND_SDK_DIFF");
        let other=supplement_file("turn-two","same-item","other","@@ -1 +1 @@\n-old\n+OTHER_TURN");
        archive.merge_file_supplement(vec![patch,other],"C:/fixture");
        assert_eq!(archive.native(0)["totalSteps"],2,"the same item ID in another turn is a separate record");
        assert!(archive.native(cursor)["steps"].as_array().unwrap().iter().any(|s|s["bubbleId"]==id && s["revision"]=="sdk-file:v2"));
        assert!(archive.body(&id,0,Some("sdk-file:v1")).is_err());assert!(archive.file_body(&id,"src/a.rs",Some("sdk-file:v1")).is_err());
        assert!(archive.file_body(&id,"src/a.rs",Some("sdk-file:v2")).unwrap().to_string().contains("SECOND_SDK_DIFF"));
        assert_eq!(archive.history("session",None).unwrap()["totalSteps"],2);
    }

    #[test]
    fn sdk_file_overlay_eviction_restores_canonical_rollout_instead_of_deleting_history() {
        let (path,mut archive)=fixture(&[
            json!({"type":"session_meta","payload":{"id":"thread-owned","cwd":"C:/fixture"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-one"}}),
            json!({"type":"event_msg","payload":{"type":"item_started","item":{"id":"file-one","type":"FileChange","status":"inProgress","changes":{"src/a.rs":{"type":"update","unified_diff":"@@ -1 +1 @@\n-old\n+CANONICAL_ORIGINAL"}}}}})]);
        let native=archive.native(0);let id=native["steps"][0]["bubbleId"].as_str().unwrap().to_owned();
        archive.merge_file_supplement(vec![supplement_file("turn-one","file-one","overlay","@@ -1 +1 @@\n-old\n+OVERLAY_PATCH"),
            supplement_file("turn-only","file-only","only","@@ -1 +1 @@\n-old\n+SUPPLEMENT_ONLY")],"C:/fixture");
        assert_eq!(archive.native(0)["totalSteps"],2,"canonical and exact-key supplement deduplicate");
        assert!(archive.body(&id,0,None).unwrap()["text"].as_str().unwrap().contains("OVERLAY_PATCH"));
        archive.merge_file_supplement(vec![],"C:/fixture");
        assert_eq!(archive.native(0)["totalSteps"],1,"eviction removes supplement-only rows, preserving published rollout history");
        assert!(archive.body(&id,0,None).unwrap()["text"].as_str().unwrap().contains("CANONICAL_ORIGINAL"));
        let _=fs::remove_file(path);
    }

    #[test]
    fn sdk_file_raw_add_delete_content_and_update_diff_preserve_bound_preview_semantics() {
        let dir=std::env::temp_dir().join(format!("linger-sdk-raw-file-{}-{}",std::process::id(),NEXT.fetch_add(1,std::sync::atomic::Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();fs::write(dir.join("raw-add.txt"),"raw one\n\n  raw two  \n").unwrap();
        fs::write(dir.join("unrelated.txt"),"not part of this item").unwrap();
        let mut records=Vec::new();
        for (item,path,kind,diff) in [
            ("add","raw-add.txt","add","raw one\n\n  raw two  \n"),
            ("delete","raw-delete.txt","delete","removed one\n\n  removed two  "),
            ("update","raw-update.txt","update","@@ -1 +1 @@\n-old update\n+new update")] {
            let mut record=supplement_file("raw-turn",item,"raw-v1",diff);
            record["changes"]=json!([{"path":path,"kind":{"type":kind},"diff":diff}]);records.push(record);
        }
        let mut archive=Archive::new(PathBuf::new());archive.merge_file_supplement(records.clone(),dir.to_str().unwrap());
        let native=archive.native(0);
        let id=|item:&str|native["steps"].as_array().unwrap().iter().find(|s|s["facet"]["sourceItemId"]==item).unwrap()["bubbleId"].as_str().unwrap().to_owned();
        let add_id=id("add");let add=archive.file_body(&add_id,"raw-add.txt",Some("sdk-file:raw-v1")).unwrap();
        assert_eq!(add["partial"],false);let lines=add["lines"].as_array().unwrap();assert_eq!(lines.len(),3);
        assert_eq!(lines[0]["s"],"raw one");assert_eq!(lines[1]["s"],"");assert_eq!(lines[2]["s"],"  raw two  ");
        assert!(lines.iter().all(|line|line["t"]=="+"));
        let delete=archive.file_body(&id("delete"),"raw-delete.txt",None).unwrap();
        assert_eq!(delete["partial"],false);assert_eq!(delete["lines"][1]["s"],"");
        assert!(delete["lines"].as_array().unwrap().iter().all(|line|line["t"]=="-"));
        let update=archive.file_body(&id("update"),"raw-update.txt",None).unwrap();
        assert_eq!(update["partial"],true);assert_eq!(update["lines"][0]["t"],"-");assert_eq!(update["lines"][1]["s"],"new update");
        crate::artifacts::with_test_root(&dir.join("artifacts"),||{
            assert_eq!(archive.preview(&add_id,"raw-add.txt").unwrap()["name"],"raw-add.txt");
            assert!(archive.preview(&add_id,&dir.join("unrelated.txt").to_string_lossy()).is_err());
        });
        records[0]["revision"]=json!("raw-v2");records[0]["changes"][0]["diff"]=json!("replacement raw content");
        archive.merge_file_supplement(records,dir.to_str().unwrap());
        assert!(archive.file_body(&add_id,"raw-add.txt",Some("sdk-file:raw-v1")).is_err());
        assert!(archive.file_body(&add_id,"unrelated.txt",None).is_err());
        assert_eq!(archive.file_body(&add_id,"raw-add.txt",Some("sdk-file:raw-v2")).unwrap()["lines"][0]["s"],"replacement raw content");
        let _=fs::remove_dir_all(dir);
    }
    #[test]
    fn native_files_keep_paths_types_and_isolated_revision_checked_bodies() {
        let edit = |diff: &str| json!({"type":"event_msg","payload":{"type":"item_completed","item":{
            "id":"files","type":"FileChange","changes":{
                "src/a.ts":{"type":"update","unified_diff":diff,"move_path":"src/renamed.ts"},
                "notes.md":{"type":"add","content":"# New plan\n🦅"},
                "big.ts":{"type":"add","content":format!("{}{}END🦅", "const n = 1;\n".repeat(1201), "长行".repeat(1200))},
                "empty.md":{"type":"add","content":""},
                "gone.py":{"type":"delete","content":"old_python = 1"}
            }}}});
        let diff = "--- a/src/a.ts\n+++ b/src/a.ts\n@@ -5,2 +5,2 @@\n const keep = 1;\n-old_ts\n+new_ts\n@@ -30 +30 @@\n---old_prefix\n+++new_prefix";
        let (path, mut archive) = fixture(&[
            json!({"type":"session_meta","payload":{"cwd":"C:/bound/project"}}),edit(diff)]);
        let native = archive.native(0);
        assert_eq!(native["totalSteps"],1);
        let step = &native["steps"][0];
        assert_eq!(step["facet"]["activity"],"file");
        let files = step["facet"]["files"].as_array().unwrap();
        let renamed = files.iter().find(|f| f["changePath"] == "src/a.ts").unwrap();
        assert_eq!(renamed["path"],"src/renamed.ts");
        assert_eq!(renamed["fullPath"],"C:/bound/project/src/renamed.ts");
        assert_eq!(renamed["added"],2);
        assert_eq!(renamed["removed"],2);
        let rev = step["revision"].as_str().unwrap().to_owned();
        let ts = archive.file_body("codex-item-files","src/a.ts",Some(&rev)).unwrap();
        assert_eq!(ts["lines"].as_array().unwrap().len(),5);
        assert_eq!(ts["lines"][0]["n"],5);
        assert_eq!(ts["lines"][4]["s"],"++new_prefix");
        assert!(!ts.to_string().contains("New plan"));
        let md = archive.file_body("codex-item-files","notes.md",Some(&rev)).unwrap();
        assert_eq!(md["lines"][0]["s"],"# New plan");
        assert_eq!(md["lines"][1]["s"],"🦅");
        assert_eq!(md["partial"],false);
        let big = archive.file_body("codex-item-files","big.ts",Some(&rev)).unwrap();
        assert_eq!(big["lines"].as_array().unwrap().len(),1202);
        assert!(big["lines"][1201]["s"].as_str().unwrap().ends_with("END🦅"));
        assert!(big["lines"][1201]["s"].as_str().unwrap().chars().count() > 2400);
        assert_eq!(archive.file_body("codex-item-files","empty.md",None).unwrap()["lines"],json!([]));
        assert_eq!(archive.file_body("codex-item-files","gone.py",None).unwrap()["lines"][0]["t"],"-");
        assert!(archive.file_body("codex-item-files","../outside",None).is_err());
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file,"{}",edit("@@ -1 +1 @@\n-old\n+updated")).unwrap();
        archive.refresh().unwrap();
        assert!(archive.file_body("codex-item-files","src/a.ts",Some(&rev)).is_err());
        assert!(archive.file_body("codex-item-files","src/a.ts",None).unwrap().to_string().contains("updated"));
        let _ = fs::remove_file(path);
    }
    #[test]
    fn chatgpt_mirror_archive_terminal_boundaries_preserve_full_scripts_and_output() {
        let script = format!("$message = '🦅'\n\n{}\nWrite-Output $message", "# 长命令\n".repeat(4000));
        let output = format!("{}\nOUTPUT_END🦅", "output🦅\n".repeat(20000));
        let launcher = "C:/测试/PowerShell/pwsh.exe";
        let raw = format!("{launcher} -Command {script}");
        let (path, archive) = fixture(&[json!({"type":"event_msg","payload":{"type":"item_completed",
            "item":{"id":"terminal","type":"CommandExecution","command":[launcher,"-Command",script],
                "aggregated_output":output,"exit_code":7}}})]);
        let page = archive.body("codex-item-terminal",0,None).unwrap();
        let meta = &page["terminal"];
        assert_eq!(meta["shell"],launcher);
        assert_eq!(meta["exitCode"],7);
        let full = all_body(&archive,"codex-item-terminal");
        assert_eq!(full,format!("{raw}\n\n{output}\n\n退出码：7"));
        let chars: Vec<char> = full.chars().collect();
        let slice = |start: &str, count: &str| chars.iter().skip(meta[start].as_u64().unwrap() as usize)
            .take(meta[count].as_u64().unwrap() as usize).collect::<String>();
        assert_eq!(slice("commandStart","commandChars"),script);
        assert_eq!(slice("outputStart","outputChars"),output);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn chatgpt_mirror_image_urls_preview_from_live_and_expanded_records() {
        let directory = std::env::temp_dir().join(format!("linger-image-uri-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&directory).unwrap();
        let image = directory.join("截图 (1).png");
        fs::write(&image, b"fixture image").unwrap();
        let uri = tauri::Url::from_file_path(&image).unwrap().to_string();
        let cwd = tauri::Url::from_directory_path(&directory).unwrap().to_string();
        for (index, source) in [uri.clone(), uri.replace("C:", "C%3A"), "截图 (1).png".into()].into_iter().enumerate() {
            let (log, archive) = fixture(&[
                json!({"type":"turn_context","payload":{"cwd":cwd}}),
                json!({"type":"event_msg","payload":{"type":"item_completed","item":{
                    "id":"image","type":"ImageView","path":source}}}),
                json!({"type":"response_item","payload":{"type":"function_call","name":"view_image",
                    "call_id":"image-call","arguments":json!({"path":source}).to_string()}}),
            ]);
            crate::artifacts::with_test_root(&directory.join(format!("cache-{index}")), || {
                for id in ["codex-item-image", "codex-call-image-call"] {
                    let full_path = archive.rows[id].step["facet"]["fullPath"].as_str().unwrap();
                    assert_eq!(PathBuf::from(full_path), image);
                    assert_eq!(archive.preview(id, full_path).unwrap()["name"], "截图 (1).png");
                    assert!(archive.preview(id, "C:/outside/secret.png").is_err());
                }
                let page = archive.body("codex-item-image", 0, None).unwrap();
                assert_eq!(page["presentation"]["path"], archive.rows["codex-item-image"].step["facet"]["fullPath"]);
                // Body presentation must send the same authorized path as the collapsed card.
                archive.preview("codex-item-image", page["presentation"]["path"].as_str().unwrap()).unwrap();
            });
            fs::remove_file(log).unwrap();
        }
        let output = artifact_bubble("codex-output-image", "", "[截图](/__linger_artifacts/id/sample.png)");
        assert_eq!(crate::mirror::model::step_from_stream(&output, "").unwrap().live, false);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn chatgpt_mirror_archive_tool_formats_keep_unicode_sections_and_bound_file_previews() {
        let args=json!({"query":"🦅 test","path":"file.json"});
        let (path, archive)=fixture(&[json!({"type":"event_msg","payload":{"type":"item_completed","item":{
            "id":"json","type":"McpToolCall","arguments":args,"server":"demo","tool":"lookup",
            "result":{"content":[{"type":"text","text":"{\"ok\":true}"}]}}}})]);
        let page=archive.body("codex-item-json",0,None).unwrap();
        let full=all_body(&archive,"codex-item-json");
        let input=full.chars().take(page["presentation"]["inputChars"].as_u64().unwrap() as usize).collect::<String>();
        let output=full.chars().skip(page["presentation"]["outputStart"].as_u64().unwrap() as usize).collect::<String>();
        assert_eq!(serde_json::from_str::<Value>(&input).unwrap(),args);
        assert_eq!(output,"{\"ok\":true}");
        assert_eq!(page["presentation"]["language"],"json");
        assert!(archive.preview("codex-item-json","C:/outside/secret.txt").is_err());
        let directory=std::env::temp_dir().join(format!("linger-format-preview-{}",NEXT.fetch_add(1,Ordering::Relaxed)));
        fs::create_dir_all(&directory).unwrap();
        let image=directory.join("sample.png");fs::write(&image,b"fixture image").unwrap();
        let image_path=image.to_string_lossy().into_owned();
        let (log, images)=fixture(&[json!({"type":"event_msg","payload":{"type":"item_completed","item":{
            "id":"image","type":"ImageView","path":image_path}}})]);
        crate::artifacts::with_test_root(&directory.join("cache"),||{
            assert!(images.preview("codex-item-image","C:/outside/secret.txt").is_err());
            let preview=images.preview("codex-item-image",&image_path).unwrap();
            assert_eq!(preview["name"],"sample.png");
            assert_eq!(preview["id"].as_str().unwrap().len(),64);
            assert!(!preview.to_string().contains(&image_path));
            assert_eq!(images.body("codex-item-image",0,None).unwrap()["presentation"]["view"],"image");
        });
        let _=fs::remove_file(path);let _=fs::remove_file(log);let _=fs::remove_dir_all(directory);
    }

    fn fixture(records: &[Value]) -> (PathBuf, Archive) {
        let path = std::env::temp_dir().join(format!(
            "linger-archive-{}-{}.jsonl",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut f = fs::File::create(&path).unwrap();
        for record in records {
            writeln!(f, "{record}").unwrap();
        }
        let mut a = Archive::new(path.clone());
        a.refresh().unwrap();
        (path, a)
    }
    fn event(i: usize, text: String) -> Value {
        json!({"type":"event_msg","timestamp":"2026-10-23T00:00:00Z","payload":{"type":"item_completed",
            "item":{"id":format!("item-{i}"),"type":"AgentMessage","phase":"commentary","content":[{"type":"Text","text":text}]}}})
    }
    fn all_body(a: &Archive, id: &str) -> String {
        let mut result = String::new();
        let mut offset = 0;
        let mut revision = String::new();
        loop {
            let page = a.body(id, offset, Some(&revision)).unwrap();
            result.push_str(page["text"].as_str().unwrap());
            offset = page["nextOffset"].as_u64().unwrap() as usize;
            revision = page["revision"].as_str().unwrap().to_owned();
            if page["done"] == true {
                assert_eq!(
                    result.chars().count(),
                    page["totalChars"].as_u64().unwrap() as usize
                );
                break;
            }
        }
        result
    }
    #[test]
    fn detail_execution_keeps_turn_boundaries_and_late_old_updates_separate() {
        let command = |state: &str| json!({"type":"event_msg","payload":{"type":state,
            "item":{"type":"CommandExecution","id":"old-command","command":"echo old","aggregated_output":"old result"}}});
        let (path, mut archive) = fixture(&[
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"old-turn"}}),
            command("item_started"), event(0,"old note".into()),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"current-turn"}}),
            event(1,"current note".into()), command("item_completed"),
        ]);
        let snapshot = archive.snapshot("chatgpt-turns").unwrap();
        assert_eq!(snapshot["turnId"],"current-turn");
        let boundary = snapshot["turnStart"].as_u64().unwrap();
        let rows = snapshot["steps"].as_array().unwrap();
        assert_eq!(rows.iter().find(|row| row["bubbleId"]=="codex-item-old-command").unwrap()["facet"]["sourceTurnId"],"old-turn");
        let current = rows.iter().filter(|row| row["sequence"].as_u64().unwrap()>=boundary).collect::<Vec<_>>();
        assert_eq!(current.len(),1);
        assert_eq!(current[0]["detail"],"current note");
        assert_eq!(current[0]["facet"]["sourceTurnId"],"current-turn");
        // A repeated context for the same turn must not discard its first work.
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file,"{}",json!({"type":"turn_context","payload":{"turn_id":"current-turn"}})).unwrap();
        file.flush().unwrap(); archive.refresh().unwrap();
        assert_eq!(archive.snapshot("chatgpt-turns").unwrap()["turnStart"],boundary);
        drop(file); fs::remove_file(path).unwrap();
    }

    #[test]
    fn detail_execution_snapshot_reads_the_whole_index_and_full_text() {
        let long = format!("{}END🦅", "完整段落🦅e\u{301}".repeat(4000));
        let mut records = vec![json!({"type":"response_item","payload":{"type":"reasoning",
            "encrypted_content":"PRIVATE_MUST_NOT_EXPORT".repeat(READ_LIMIT as usize / 20 + 100)}})];
        records.extend((0..601).map(|i| event(i, if i == 0 { long.clone() } else { format!("row-{i}") })));
        let (path, archive) = fixture(&records);
        let snapshot = archive.snapshot("chatgpt-detail").unwrap();
        assert_eq!(snapshot["composerId"], "chatgpt-detail");
        assert_eq!(snapshot["archiveSnapshot"], true);
        assert_eq!(snapshot["totalSteps"], 601);
        assert_eq!(snapshot["order"].as_array().unwrap().len(), 601);
        assert_eq!(snapshot["steps"][0]["detail"], long);
        assert_eq!(snapshot["steps"][600]["detail"], "row-600");
        assert!(snapshot["cursor"].as_u64().unwrap() > READ_LIMIT);
        assert!(snapshot["steps"].as_array().unwrap().iter().all(|step| step["revision"] == step["_fullRevision"]));
        assert!(!snapshot.to_string().contains("PRIVATE_MUST_NOT_EXPORT"));
        assert_eq!(archive.native(snapshot["cursor"].as_u64().unwrap())["steps"], json!([]));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_mirror_has_no_recent_window_and_resumes_old_record_updates() {
        let long = format!("{}END🦅", "完整段落".repeat(18_000));
        let mut records = (0..601).map(|i| event(i, format!("row-{i}"))).collect::<Vec<_>>();
        records[0] = event(0, long.clone());
        let (path, mut archive) = fixture(&records);
        let first = archive.native(0);
        assert_eq!(first["steps"].as_array().unwrap().len(), 601);
        assert_eq!(first["steps"][0]["bubbleId"], "codex-item-item-0");
        assert_eq!(all_body(&archive, "codex-item-item-0"), long);
        let cursor = first["cursor"].as_u64().unwrap();
        assert!(archive.native(cursor)["steps"].as_array().unwrap().is_empty());
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{}", event(0, "corrected old paragraph".into())).unwrap();
        writeln!(file, "{}", event(601, "new after reconnect".into())).unwrap();
        archive.refresh().unwrap();
        let resumed = archive.native(cursor);
        assert_eq!(resumed["steps"].as_array().unwrap().len(), 2);
        assert_eq!(resumed["totalSteps"], 602);
        assert_eq!(all_body(&archive, "codex-item-item-0"), "corrected old paragraph");
        let reset = archive.native(u64::MAX);
        assert_eq!(reset["reset"], true);
        assert_eq!(reset["steps"].as_array().unwrap().len(), 602);
        drop(file);fs::remove_file(path).unwrap();
    }

    #[test]
    fn native_mirror_reports_transport_removal_and_terminal_task_state() {
        let call=json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"wrapper","name":"exec","input":"await tools.exec_command({cmd:'pwd'});"}});
        let started=json!({"type":"event_msg","payload":{"type":"item_started","item":{"type":"CommandExecution","id":"command","command":"pwd"}}});
        let (path,mut archive)=fixture(&[call,started]);
        let cursor=archive.native(0)["cursor"].as_u64().unwrap();
        let mut file=fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file,"{}",json!({"type":"event_msg","payload":{"type":"turn_aborted"}})).unwrap();
        archive.refresh().unwrap();
        let page=archive.native(cursor);
        assert!(page["removed"].as_array().unwrap().contains(&json!("codex-call-wrapper")));
        assert_eq!(page["steps"][0]["status"],"cancelled");
        drop(file);fs::remove_file(path).unwrap();
    }

    #[test]
    fn mirror_archive_paginates_every_step_beyond_the_live_window_in_source_order() {
        let mut records = (0..361)
            .map(|i| event(i, format!("progress-{i}")))
            .collect::<Vec<_>>();
        records[0]["timestamp"] = json!("2026-10-23T23:59:59Z");
        let (p, a) = fixture(&records);
        let mut ids = HashSet::new();
        let mut before = None;
        let mut pages = Vec::new();
        loop {
            let page = a.history("session", before.as_deref()).unwrap();
            assert_eq!(page["totalSteps"], 361);
            let steps = page["steps"].as_array().unwrap();
            assert!(steps.len() <= PAGE);
            pages.push(
                steps
                    .iter()
                    .map(|s| s["bubbleId"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>(),
            );
            for step in steps {
                assert!(ids.insert(step["bubbleId"].as_str().unwrap().to_owned()));
            }
            if page["hasMore"] != true {
                break;
            }
            before = page["before"].as_str().map(str::to_owned);
        }
        assert_eq!(ids.len(), 361);
        let ordered = pages.into_iter().rev().flatten().collect::<Vec<_>>();
        assert_eq!(ordered[0], "codex-item-item-0");
        assert_eq!(ordered[360], "codex-item-item-360");
        assert_eq!(all_body(&a, &ordered[0]), "progress-0");
        let _ = fs::remove_file(p);
    }
    #[test]
    fn mirror_archive_returns_complete_unicode_bodies_arguments_outputs_and_diffs() {
        let text = format!("{}正文末尾", "长🦅".repeat(20_000));
        let input = format!("{}参数末尾", "a".repeat(20_000));
        let output = format!("{}输出末尾", "out\n".repeat(12_000));
        let diff = format!("{}DIFF_END", "+line\n".repeat(1400));
        let records = vec![
            event(1, text.clone()),
            json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"call","name":"exec","input":input}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call","output":[{"type":"text","text":output}]}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"edit","type":"FileChange","changes":{"a.rs":{"unified_diff":diff}},"stderr":"edit-error-end"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"structured","type":"McpToolCall","server":"example","tool":"query","result":{"content":[],"structuredContent":{"value":"structured-tail"}}}}}),
        ];
        let (p, a) = fixture(&records);
        assert_eq!(all_body(&a, "codex-item-item-1"), text);
        assert_eq!(
            all_body(&a, "codex-call-call"),
            format!("{input}\n\n{output}")
        );
        let body = all_body(&a, "codex-item-edit");
        assert!(body.contains(&diff));
        assert!(body.ends_with("edit-error-end"));
        assert!(all_body(&a, "codex-item-structured").contains("structured-tail"));
        assert!(a.body("other-session-id", 0, None).is_err());
        let _ = fs::remove_file(p);
    }
    #[test]
    fn mirror_archive_updates_same_call_and_rejects_stale_body_cursors() {
        let records = vec![
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"c","name":"query","arguments":"args"}}),
        ];
        let (p, mut a) = fixture(&records);
        let old = a.body("codex-call-c", 0, None).unwrap();
        let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
        let record=json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":"complete"}}).to_string();
        write!(f, "{}", &record[..record.len() / 2]).unwrap();
        a.refresh().unwrap();
        assert_eq!(a.rows.len(), 1);
        assert_eq!(a.rows["codex-call-c"].step["status"], "loading");
        writeln!(f, "{}", &record[record.len() / 2..]).unwrap();
        a.refresh().unwrap();
        assert_eq!(a.rows.len(), 1);
        assert_eq!(a.rows["codex-call-c"].step["status"], "completed");
        assert!(a.body("codex-call-c", 1, old["revision"].as_str()).is_err());
        assert_eq!(all_body(&a, "codex-call-c"), "args\n\ncomplete");
        drop(f);
        let _ = fs::remove_file(p);
    }
    #[test]
    fn mirror_archive_plan_updates_one_step_and_preserves_complete_unicode_markdown() {
        let (path, mut archive) = fixture(&[json!({"type":"event_msg","timestamp":"2026-10-29T00:00:00Z",
            "payload":{"type":"item_started","item":{"type":"Plan","id":"plan","text":"# 计划\n准备中"}}})]);
        let before = archive.native(0);
        assert_eq!(before["warning"], "");
        assert_eq!(before["steps"][0]["live"], true);
        let old_body = archive.body("codex-item-plan", 0, None).unwrap();
        let text = format!("# 实施计划\n\n{}\n```rust\nfn main() {{}}\n```\n计划末尾🦅", "- 公开计划🦅\n".repeat(6_000));
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{}", json!({"type":"event_msg","timestamp":"2026-10-29T00:00:01Z",
            "payload":{"type":"item_completed","item":{"type":"Plan","id":"plan","text":text,
                "raw_content":"PRIVATE_MUST_NOT_EXPORT","encrypted_content":"PRIVATE_MUST_NOT_EXPORT"}}})).unwrap();
        archive.refresh().unwrap();
        let after = archive.native(before["cursor"].as_u64().unwrap());
        assert_eq!(after["warning"], "");
        assert_eq!(after["totalSteps"], 1);
        assert_eq!(after["steps"].as_array().unwrap().len(), 1);
        let step = &after["steps"][0];
        assert_eq!(step["kind"], "text");
        assert_eq!(step["live"], false);
        assert_eq!(step["facet"]["phase"], "plan");
        assert_eq!(step["facet"]["totalChars"], text.chars().count());
        assert_eq!(step["createdAt"], before["steps"][0]["createdAt"]);
        assert!(step["detail"].as_str().unwrap().chars().count() <= 600);
        assert!(archive.body("codex-item-plan", 1, old_body["revision"].as_str()).is_err());
        assert_eq!(all_body(&archive, "codex-item-plan"), text);
        assert_eq!(archive.history("fixture", None).unwrap()["totalSteps"], 1);
        drop(file);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn mirror_archive_recognizes_context_and_native_subagent_notifications() {
        let mut records = vec![json!({"type":"event_msg","payload":{"type":"item_completed",
            "item":{"type":"ContextCompaction","id":"context"}}})];
        for (index, kind) in ["started", "interacted", "completed", "interrupted"].iter().enumerate() {
            records.push(json!({"type":"event_msg","payload":{"type":"item_completed",
                "item":{"type":"SubAgentActivity","id":format!("agent-{index}"),"kind":kind,
                    "agent_path":"/root/review","model":"test-model","reasoning_effort":"high",
                    "raw_content":"PRIVATE_MUST_NOT_EXPORT"}}}));
        }
        let (path, archive) = fixture(&records);
        let page = archive.native(0);
        assert_eq!(page["warning"], "");
        assert_eq!(page["steps"].as_array().unwrap().len(), 4);
        assert_eq!(archive.history("fixture", None).unwrap()["totalSteps"], 5);
        for step in page["steps"].as_array().unwrap() {
            assert_eq!(step["facet"]["activity"], "subagent");
            assert_eq!(step["status"], "completed");
            let body = all_body(&archive, step["bubbleId"].as_str().unwrap());
            assert!(body.contains("/root/review"));
            assert!(!body.contains("PRIVATE_MUST_NOT_EXPORT"));
        }
        assert!(all_body(&archive, "codex-item-agent-0").starts_with("已启动子代理"));
        assert!(all_body(&archive, "codex-item-agent-3").starts_with("子代理已中断"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn mirror_archive_recognizes_real_collab_wait_and_retains_unknown_event_warnings() {
        // This is the native shape observed in desktop rollouts. A wait can
        // complete with no receivers or agent states (for example on timeout).
        let records = vec![json!({"type":"event_msg","payload":{"type":"item_completed",
            "thread_id":"parent","turn_id":"turn","item":{"type":"CollabAgentToolCall",
                "id":"collab-wait","tool":"wait","status":"completed","sender_thread_id":"parent",
                "receiver_thread_ids":[],"receiver_agents":[],"agents_states":{}},
            "started_at_ms":1793691421779_u64,"completed_at_ms":1793691431784_u64}})];
        let (path, mut archive) = fixture(&records);
        let native = archive.native(0);
        assert_eq!(native["warning"], "");
        assert_eq!(native["totalSteps"], 1);
        assert_eq!(native["steps"][0]["status"], "completed");
        assert_eq!(native["steps"][0]["facet"]["activity"], "subagent");
        assert_eq!(native["steps"][0]["facet"]["command"], "等待子代理");
        assert!(all_body(&archive, "codex-item-collab-wait").contains("工具：wait"));
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"item_completed",
            "item":{"type":"FutureVisibleItem","id":"future"}}})).unwrap();
        archive.refresh().unwrap();
        assert_eq!(archive.native(0)["warning"], "未识别的客户端事件：FutureVisibleItem");
        drop(file);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn mirror_archive_collab_lifecycle_updates_one_step_and_exports_complete_public_body() {
        let prompt = format!("{}消息末尾", "协作🦅\n".repeat(5_000));
        let mut item = json!({"type":"CollabAgentToolCall","id":"collab-call","tool":"send_input",
            "status":"in_progress","sender_thread_id":"parent","receiver_thread_ids":["child"],
            "prompt":prompt,"agents_states":{},"raw_content":"PRIVATE_MUST_NOT_EXPORT"});
        let (path, mut archive) = fixture(&[json!({"type":"event_msg","timestamp":"2026-11-03T00:00:00Z",
            "payload":{"type":"item_started","item":item}})]);
        let before = archive.native(0);
        let old_body = archive.body("codex-item-collab-call", 0, None).unwrap();
        assert_eq!(before["steps"][0]["status"], "loading");
        item["status"] = json!("completed");
        item["agents_states"] = json!({"child":{"status":"running","message":"已收到任务",
            "raw_content":"PRIVATE_MUST_NOT_EXPORT","encrypted_content":"PRIVATE_MUST_NOT_EXPORT"}});
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{}", json!({"type":"event_msg","timestamp":"2026-11-03T00:00:01Z",
            "payload":{"type":"item_completed","item":item}})).unwrap();
        archive.refresh().unwrap();
        let after = archive.native(before["cursor"].as_u64().unwrap());
        assert_eq!(after["warning"], "");
        assert_eq!(after["totalSteps"], 1);
        assert_eq!(after["steps"].as_array().unwrap().len(), 1);
        assert_eq!(after["steps"][0]["status"], "completed");
        assert_eq!(after["steps"][0]["createdAt"], before["steps"][0]["createdAt"]);
        assert!(archive.body("codex-item-collab-call", 1, old_body["revision"].as_str()).is_err());
        let body = all_body(&archive, "codex-item-collab-call");
        assert!(body.contains(&prompt));
        assert!(body.contains("子代理：child"));
        assert!(body.contains("消息：已收到任务"));
        assert!(!body.contains("PRIVATE_MUST_NOT_EXPORT"));
        drop(file);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn mirror_archive_only_indexes_visible_records_and_published_brief_summaries() {
        let records = vec![
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"hidden","type":"Reasoning","raw_content":["RAW_PRIVATE"],"encrypted_content":"ENCRYPTED_PRIVATE"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"summary","type":"Reasoning","summary_text":["检查项目结构"],"raw_content":["RAW_PRIVATE"]}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"wait","type":"McpToolCall","server":"linger","tool":"wait_for_user_input"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"context","type":"ContextCompaction","raw_content":"RAW_PRIVATE"}}}),
        ];
        let (p, a) = fixture(&records);
        assert_eq!(a.rows.len(), 3);
        let body = all_body(&a, "codex-item-summary");
        assert_eq!(body, "检查项目结构");
        assert!(!body.contains("RAW_PRIVATE"));
        assert_eq!(all_body(&a, "codex-item-hidden"), "客户端思考阶段");
        assert_eq!(all_body(&a, "codex-item-context"), "客户端已整理上下文");
        assert_eq!(a.native(0)["warning"], "");
        let _ = fs::remove_file(p);
    }

    #[test]
    fn mirror_archive_preserves_entire_published_summary_in_every_supported_shape() {
        let long = format!("{}摘要最后一句。", "公开摘要🦅\n".repeat(4_000));
        let records = vec![
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"parts","type":"Reasoning","summary_text":["第一段。",long],"raw_content":["PRIVATE_MUST_NOT_EXPORT"]}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"id":"string","type":"Reasoning","summary_text":long,"encrypted_content":"PRIVATE_MUST_NOT_EXPORT"}}}),
        ];
        let (p, a) = fixture(&records);
        assert_eq!(all_body(&a, "codex-item-parts"), format!("第一段。\n{long}"));
        assert_eq!(all_body(&a, "codex-item-string"), long);
        assert!(a.rows["codex-item-parts"].step["detail"].as_str().unwrap().chars().count() <= 601);
        assert!(!all_body(&a, "codex-item-parts").contains("PRIVATE_MUST_NOT_EXPORT"));
        let _ = fs::remove_file(p);
    }
}
