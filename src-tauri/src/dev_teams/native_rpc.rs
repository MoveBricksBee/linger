//! Private installed-client stdio transport. Model providers and credentials remain native-managed.
use super::{native_job::{Input, OwnedChild}, Result};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
const MAX_LINE: u64 = 2 * 1024 * 1024;
pub(super) struct Rpc {
    owned: OwnedChild,
    input: Option<Input>,
    incoming: Receiver<Result<Value>>,
    events: VecDeque<Value>,
    sequence: u64,
    diagnostic: Arc<Mutex<Vec<u8>>>,
}
impl Rpc {
    pub(super) fn start(executable: &Path, cwd: &Path, overrides: &[String]) -> Result<Self> {
        let mut command = Command::new(executable);
        command
            .args(["app-server", "--listen", "stdio://"])
            .current_dir(cwd)
            .env("RUST_LOG", "error");
        for value in overrides {
            command.args(["-c", value]);
        }
        // API-key environment variables must not replace the selected managed ChatGPT sign-in.
        for name in ["OPENAI_API_KEY", "CODEX_API_KEY"] {
            command.env_remove(name);
        }
        let mut rpc = Self::from_command(&mut command)?;
        rpc.request("initialize",json!({"clientInfo":{"name":"linger_development_team","title":"Linger development team","version":"1"},"capabilities":{"experimentalApi":true,"optOutNotificationMethods":["item/agentMessage/delta","item/reasoning/summaryTextDelta","item/reasoning/textDelta","item/commandExecution/outputDelta"]}}),Duration::from_secs(15))?;
        rpc.write(&json!({"method":"initialized"}))?;
        Ok(rpc)
    }
    fn from_command(command: &mut Command) -> Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut owned = OwnedChild::spawn(command)?;
        let (input, output, errors) = owned.take_streams()?;
        let diagnostic = Arc::new(Mutex::new(Vec::<u8>::new()));
        if let Some(error) = errors {
            let diagnostic = diagnostic.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(error);
                let mut buffer = [0u8; 8192];
                while let Ok(n) = reader.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut tail) = diagnostic.lock() {
                        tail.extend_from_slice(&buffer[..n]);
                        if tail.len() > 2048 {
                            let extra = tail.len() - 2048;
                            tail.drain(..extra);
                        }
                    }
                }
            });
        }
        let (sender, incoming) = mpsc::sync_channel(2048);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(output);
            loop {
                let mut line = Vec::new();
                match (&mut reader)
                    .take(MAX_LINE + 1)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => {
                        let _ = sender.send(Err("team_native_read".into()));
                        return;
                    }
                }
                if line.len() as u64 > MAX_LINE || line.last() != Some(&b'\n') {
                    let _ = sender.send(Err("team_native_oversized_frame".into()));
                    return;
                }
                let value: Value = match serde_json::from_slice(&line) {
                    Ok(value) => value,
                    Err(_) => {
                        let _ = sender.send(Err("team_native_invalid_frame".into()));
                        return;
                    }
                };
                // Never collect raw reasoning or encrypted/raw response events.
                let method = value["method"].as_str().unwrap_or("");
                if method.starts_with("item/reasoning/")
                    || method.starts_with("rawResponseItem/")
                    || matches!(
                        method,
                        "item/agentMessage/delta" | "item/commandExecution/outputDelta"
                    )
                {
                    continue;
                }
                if sender.send(Ok(value)).is_err() {
                    return;
                }
            }
            let _ = sender.send(Err("team_native_closed".into()));
        });
        Ok(Self {
            owned,
            input: Some(input),
            incoming,
            events: VecDeque::new(),
            sequence: 0,
            diagnostic,
        })
    }
    pub(super) fn write(&mut self, value: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        if bytes.len() > 1024 * 1024 {
            return Err("team_native_request_too_large".into());
        }
        bytes.push(b'\n');
        self.input
            .as_mut()
            .ok_or("team_native_closed")?
            .write_all(&bytes)
            .map_err(|_| "team_native_write".into())
    }
    pub(super) fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.sequence = self.sequence.checked_add(1).ok_or("team_native_sequence")?;
        let id = self.sequence;
        self.write(&json!({"id":id,"method":method,"params":params}))?;
        Ok(id)
    }
    fn frame(&mut self, timeout: Duration) -> Result<Option<Value>> {
        let value = match self.incoming.recv_timeout(timeout) {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => {
                #[cfg(test)]
                if std::env::var_os("LINGER_NATIVE_TEST_DIAGNOSTICS").is_some() {
                    if let Ok(tail) = self.diagnostic.lock() {
                        eprintln!(
                            "native startup diagnostic: {}",
                            String::from_utf8_lossy(&tail)
                        );
                    }
                }
                let status = self
                    .owned
                    .try_wait()
                    .ok()
                    .flatten()
                    .and_then(|s| s.code());
                return Err(format!("{error}:exit={status:?}"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
            Err(_) => return Err("team_native_closed".into()),
        };
        if !value["method"].is_null() && !value["id"].is_null() {
            self.write(&json!({"id":value["id"],"error":{"code":-32601,"message":"This noninteractive team worker has no undeclared tools or permission grants"}}))?;
        }
        Ok(Some(value))
    }
    pub(super) fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.send(method, params)?;
        let deadline = Instant::now() + timeout;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err("team_native_rpc_timeout".into());
            };
            let Some(value) = self.frame(remaining)? else {
                return Err("team_native_rpc_timeout".into());
            };
            if value["id"].as_u64() == Some(id) && value["method"].is_null() {
                if !value["error"].is_null() {
                    let code = value["error"]["code"].as_i64().unwrap_or(-1);
                    return Err(format!(
                        "team_native_rpc_error:{code}:{}",
                        value["error"]["message"]
                            .as_str()
                            .unwrap_or("")
                            .chars()
                            .take(300)
                            .collect::<String>()
                    ));
                }
                return Ok(value["result"].clone());
            }
            if self.events.len() >= 2048 {
                return Err("team_native_event_overflow".into());
            }
            self.events.push_back(value);
        }
    }
    pub(super) fn poll(&mut self) -> Result<Option<Value>> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        self.frame(Duration::from_millis(1))
    }
    pub(super) fn stop(&mut self) -> Result<()> {
        self.input.take();
        self.owned.close_input();
        let deadline = Instant::now() + Duration::from_secs(2);
        while self
            .owned
            .try_wait()
            .map_err(|e| e.to_string())?
            .is_none()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.owned.stop()
    }
    #[cfg(test)]
    pub(super) fn force_stop(&mut self) -> Result<()> {
        self.owned.stop()
    }
}
impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
/// Encode a TOML inline value, rather than treating quoted path segments as dotted CLI keys.
pub(super) fn toml(value: &Value) -> Result<String> {
    match value {
        Value::String(_) | Value::Bool(_) | Value::Number(_) => {
            serde_json::to_string(value).map_err(|e| e.to_string())
        }
        Value::Array(values) => Ok(format!(
            "[{}]",
            values
                .iter()
                .map(toml)
                .collect::<Result<Vec<_>>>()?
                .join(",")
        )),
        Value::Object(values) => Ok(format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| Ok(format!(
                    "{}={}",
                    serde_json::to_string(key).map_err(|e| e.to_string())?,
                    toml(value)?
                )))
                .collect::<Result<Vec<_>>>()?
                .join(",")
        )),
        _ => Err("team_native_config_null".into()),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_profile_paths_are_values_and_cannot_inject_cli_configuration() {
        let s=toml(&json!({"filesystem":{"C:/owned/name.with.dots":"write",":root":"deny"},"network":{"enabled":false}})).unwrap();
        assert!(s.contains("\"C:/owned/name.with.dots\"=\"write\""));
        assert!(s.contains("\":root\"=\"deny\""));
        assert!(toml(&Value::Null).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn owned_rpc_child_cannot_outlive_its_termination() {
        let mut command = Command::new("python");
        command.args(["-u","-c","import sys,json\nfor line in sys.stdin:\n r=json.loads(line);print(json.dumps({'id':r['id'],'result':{'owned':True}}),flush=True)"]);
        let mut rpc = Rpc::from_command(&mut command).unwrap();
        let result = rpc
            .request("test", json!({}), Duration::from_secs(5))
            .unwrap();
        assert_eq!(result["owned"], true);
        rpc.stop().unwrap();
        assert!(rpc.owned.try_wait().unwrap().is_some());
    }
}
