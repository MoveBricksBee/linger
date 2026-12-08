// Disposable Windows client used by linger-rebuild-restart-smoke.py.
#![windows_subsystem = "windows"]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{self, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

fn wait_for_file(path: &Path, seconds: u64) {
    let until = Instant::now() + Duration::from_secs(seconds);
    while !path.exists() && Instant::now() < until {
        sleep(Duration::from_millis(50));
    }
}

fn main() {
    let image = std::env::current_exe().unwrap();
    let dir = image.parent().unwrap();
    if std::env::args().nth(1).as_deref() == Some("hold-logs") {
        fs::write(dir.join("holder.pid"), process::id().to_string()).unwrap();
        wait_for_file(&dir.join("release-holder"), 60);
        fs::write(dir.join("holder.done"), b"").unwrap();
        return;
    }

    let version = include_str!("version.txt");
    fs::write(dir.join(format!("{}.started", process::id())), version).unwrap();
    match version {
        "crash" => process::exit(29),
        "late-crash" => {
            sleep(Duration::from_millis(3200));
            process::exit(29);
        }
        "inherited-logs" => {
            Command::new(dir.join("log-holder.exe"))
                .arg("hold-logs")
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .creation_flags(0x0800_0000)
                .spawn()
                .unwrap();
            process::exit(29);
        }
        _ => {}
    }

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port_file = std::env::var_os("LINGER_BRIDGE_PORT_FILE").unwrap();
    fs::write(port_file, listener.local_addr().unwrap().port().to_string()).unwrap();
    let until = Instant::now() + Duration::from_secs(240);
    while !dir.join("finish").exists() && Instant::now() < until {
        if let Ok((mut stream, _)) = listener.accept() {
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut request = String::new();
            if BufReader::new(&stream).read_line(&mut request).is_ok()
                && request.trim() == r#"{"type":"ping"}"#
            {
                // Restored large sessions can delay frame handling after the
                // bridge starts listening. A healthy late pong still counts.
                if version == "new" {
                    sleep(Duration::from_millis(900));
                }
                let pid = if version == "wrong-pid" {
                    fs::write(dir.join("wrong-pong-sent"), b"").unwrap();
                    1
                } else {
                    process::id()
                };
                if dir.join("legacy-pong").exists() {
                    let _ = writeln!(stream, r#"{{"type":"pong","pid":{pid}}}"#);
                } else {
                    let _ = writeln!(
                        stream,
                        r#"{{"type":"pong","payload":{{"pid":{pid},"profile":"release"}}}}"#
                    );
                }
            }
        } else {
            sleep(Duration::from_millis(20));
        }
    }
}
