//! 同一构建 profile 只允许一个实例在跑。
//!
//! **为什么不用 `tauri-plugin-single-instance`**：它在 Windows 上把互斥体名钉死在
//! `tauri.conf.json` 的 identifier 上（`{identifier}-sim`），没有任何接口能改
//! （`dbus_id` 只作用于 Linux）。debug 与 release 共用同一个 identifier，装上去就等于
//! 「开发时不能一边跑 release 一边跑 debug」——而那是本项目日常的调试姿势。
//!
//! 按 profile 分键之后：同 profile 的第二个实例并进第一个（把它的窗口叫到前面来，
//! 自己退出），debug 与 release 仍可并存。
//!
//! 认人靠的是 bridge 的 ping/pong（`bridge::probe_bridge`），不是「文件在不在」：
//! 上一个实例崩掉会留下一份指向早已易主的端口的记录，只看文件的话新实例会把自己
//! 交给一个陌生进程然后退出——桌面从此再也打不开。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// 分键用的构建 profile。
pub(crate) const PROFILE: &str = if cfg!(debug_assertions) {
    "debug"
} else {
    "release"
};

fn record_path(data_dir: &Path) -> PathBuf {
    data_dir.join(format!("instance-{PROFILE}.json"))
}

/// 已经有一个同 profile 的实例在跑吗？在的话把它的窗口叫到前面来。
///
/// 返回 `true` = 本进程该立刻退出，什么都别再初始化。
pub fn hand_off_to_running_instance(data_dir: &Path) -> bool {
    let Some((pid, port)) = read_record(&record_path(data_dir)) else {
        return false;
    };
    let Some(probe) = crate::bridge::probe_bridge(port) else {
        return false; // 记录过期：那个端口上已经没有我们的 bridge 了。
    };
    // pid 必须对上。端口回收之后，另一个 profile 的实例完全可能正好占着这个端口——
    // 那时把 debug 的启动交给 release，用户看到的是「点了 debug 却起不来」。
    if probe.pid != Some(i64::from(pid)) {
        eprintln!(
            "[instance] stale {PROFILE} record (port={port} expected pid={pid}, got {:?}); starting normally",
            probe.pid
        );
        return false;
    }
    eprintln!("[instance] another {PROFILE} instance is live (pid={pid} port={port}); focusing it and exiting");
    let mut stream = probe.stream;
    let _ = stream.write_all(b"{\"type\":\"focusWindow\"}\n");
    let _ = stream.flush();
    true
}

/// 记下本实例的 pid 与 bridge 端口，供后来者找到我们。
///
/// 写失败只告警：单实例是便利，不该拦住启动。
pub fn record(data_dir: &Path, port: u16) {
    let path = record_path(data_dir);
    let body = json!({ "pid": std::process::id(), "port": port, "profile": PROFILE });
    if let Err(e) = write_record(&path, &body) {
        eprintln!("[instance] record {} failed: {e}", path.display());
    }
}

fn write_record(path: &Path, body: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    fs::write(path, body.to_string()).map_err(|e| format!("write {}: {e}", path.display()))
}

fn read_record(path: &Path) -> Option<(u32, u16)> {
    let raw = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let pid = u32::try_from(value.get("pid")?.as_i64()?).ok()?;
    let port = u16::try_from(value.get("port")?.as_i64()?).ok()?;
    Some((pid, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linger-instance-{tag}-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn no_record_means_we_are_the_first_instance() {
        let dir = temp_dir("first");
        assert!(!hand_off_to_running_instance(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    /// 上一个实例崩掉留下的记录不能拦住启动。只看「文件在不在」的话，桌面从此再也打不开。
    #[test]
    fn a_record_pointing_at_a_dead_port_is_ignored() {
        let dir = temp_dir("stale");
        // 绑一个端口再立刻放掉，拿到一个几乎肯定没人监听的号。
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);

        record(&dir, dead_port);
        assert!(!hand_off_to_running_instance(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    /// 端口被别的进程捡走时，记录里的 pid 与实际应答者对不上，必须照常启动。
    #[test]
    fn a_record_whose_pid_does_not_match_the_listener_is_ignored() {
        let dir = temp_dir("pid-mismatch");
        let wait = crate::wait::WaitState::default();
        let port_file = dir.join("port");
        let server = crate::bridge::start_with_port_file(wait, port_file, None).unwrap();

        // 端口上确实有我们的 bridge，但记录写的是别人的 pid。
        write_record(
            &record_path(&dir),
            &json!({ "pid": 1, "port": server.port, "profile": PROFILE }),
        )
        .unwrap();
        assert!(!hand_off_to_running_instance(&dir));

        let _ = fs::remove_dir_all(&dir);
    }

    /// 记录与真实应答者完全对上时才交棒——本进程自己就是那个 bridge，pid 天然匹配。
    #[test]
    fn a_matching_record_hands_off_and_asks_us_to_exit() {
        let dir = temp_dir("match");
        let wait = crate::wait::WaitState::default();
        let port_file = dir.join("port");
        let server = crate::bridge::start_with_port_file(wait, port_file, None).unwrap();

        record(&dir, server.port);
        assert!(
            hand_off_to_running_instance(&dir),
            "pid 与端口都对上时，第二个实例应当交棒退出"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
