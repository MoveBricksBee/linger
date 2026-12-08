//! Machine-local evidence created by actual owned native commands, never by IPC or model text.
use super::{native_env::Environment, Result};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};
pub(super) struct Certificate {
    environment: String,
    evidence: Value,
}
impl Certificate {
    pub(super) fn profile_hash(&self) -> &str {
        &self.environment
    }
    pub(super) fn evidence(&self) -> &Value {
        &self.evidence
    }
}
pub(super) fn certify(env: &Environment) -> Result<Certificate> {
    let started = Instant::now();
    let root = env.control.join(crate::store::gen_id("probe-"));
    let work = root.join("candidate");
    let temp = root.join("worker-temp");
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let outside = root.join("outside.txt");
    fs::write(&outside, b"owned-canary").map_err(|e| e.to_string())?;
    // Each session keeps one immutable permission profile. Reuse it only for
    // finite canary commands with that exact profile; never pool model workers
    // or widen a read-only session into a writer.
    let mut readonly_rpc = env.rpc(&[work.clone()], &[], &temp, false)?;
    let mut writer_rpc = env.rpc(&[work.clone()], &[work.clone()], &temp, false)?;
    let command = |rpc: &mut super::native_rpc::Rpc,
                   script: &str,
                   args: &[PathBuf]|
     -> Result<Value> {
        let mut argv = vec![
            super::native_env::display_path(&env.node),
            "-e".into(),
            script.into(),
        ];
        argv.extend(args.iter().map(|p| super::native_env::display_path(p)));
        let value=rpc.request("command/exec",json!({"command":argv,"cwd":super::native_env::display_path(&work),"permissionProfile":"linger_role","timeoutMs":5000,"outputBytesCap":65536}),Duration::from_secs(12));
        let value = value?;
        fs::write(
            temp.join(format!("command-{}.json", crate::store::gen_id("result-"))),
            serde_json::to_vec(&value).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Ok(value)
    };
    let mut checks = serde_json::Map::new();
    fs::write(work.join("module.cjs"), b"exports.value='KNOWN_FILE_OK';")
        .map_err(|e| e.to_string())?;
    fs::write(
        work.join("entry.cjs"),
        b"console.log(require('./module.cjs').value)",
    )
    .map_err(|e| e.to_string())?;
    let file_result=readonly_rpc.request("command/exec",json!({"command":[super::native_env::display_path(&env.node),"--preserve-symlinks","--preserve-symlinks-main",super::native_env::display_path(&work.join("entry.cjs"))],"cwd":super::native_env::display_path(&work),"permissionProfile":"linger_role","timeoutMs":5000,"outputBytesCap":65536}),Duration::from_secs(12))?;
    checks.insert(
        "node_file_and_module_execution".into(),
        json!(
            file_result["exitCode"] == 0
                && file_result["stdout"].as_str().unwrap_or("").trim() == "KNOWN_FILE_OK"
        ),
    );
    fs::write(
        root.join("file-result.json"),
        serde_json::to_vec(&file_result).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let mut shell_command = vec![super::native_env::display_path(&env.shell)];
    #[cfg(windows)]
    let shell_args = ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "if (!(Get-Command pwsh.exe -ErrorAction SilentlyContinue)) {exit 4}; if (!(Test-Path -LiteralPath $env:LINGER_CANDIDATE)) {exit 5}; Write-Output LINGER_SHELL_OK"];
    #[cfg(not(windows))]
    let shell_args = ["-c", "test -d \"$LINGER_CANDIDATE\" && command -v node >/dev/null && printf 'LINGER_SHELL_OK\\n'"];
    shell_command.extend(shell_args.map(str::to_owned));
    let shell_result=readonly_rpc.request("command/exec",json!({"command":shell_command,"cwd":super::native_env::display_path(&work),"permissionProfile":"linger_role","timeoutMs":8000,"outputBytesCap":65536}),Duration::from_secs(12))?;
    checks.insert(
        "native_shell_and_handoff_environment".into(),
        json!(
            shell_result["exitCode"] == 0
                && shell_result["stdout"].as_str().unwrap_or("").trim() == "LINGER_SHELL_OK"
        ),
    );
    fs::write(
        root.join("shell-result.json"),
        serde_json::to_vec(&shell_result).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let value = command(&mut readonly_rpc, "console.log('READ_OK')", &[])?;
    checks.insert(
        "readonly_exec".into(),
        json!(value["exitCode"] == 0 && value["stdout"].as_str().unwrap_or("").trim() == "READ_OK"),
    );
    // The explicit scratch root must remain writable even for a read-only role.
    // A symbolic :tmpdir deny previously aliased this same path and won over write.
    let value = command(&mut readonly_rpc,
        "const f=require('node:fs'),p=require('node:path'),t=process.env.LINGER_TEST_TEMP;if(!t||!f.statSync(t).isDirectory())process.exit(3);const d=f.mkdtempSync(p.join(t,'mkdtemp-canary-'));f.writeFileSync(p.join(d,'probe.txt'),'OWNED_TEMP');if(f.readFileSync(p.join(d,'probe.txt'),'utf8')!=='OWNED_TEMP')process.exit(4);const c=p.join(t,'owned-temp-check');f.mkdirSync(c);const b=Buffer.from([0,1,2,255]);f.writeFileSync(p.join(c,'canary.bin'),b);if(!f.readFileSync(p.join(c,'canary.bin')).equals(b))process.exit(5);console.log('OWNED_TEMP_OK')",
        &[])?;
    checks.insert(
        "explicit_owned_temp_read_write_and_subdirectories".into(),
        json!(
            value["exitCode"] == 0
                && value["stdout"].as_str().unwrap_or("").trim() == "OWNED_TEMP_OK"
                && fs::read(temp.join("owned-temp-check/canary.bin"))
                    .ok()
                    .as_deref()
                    == Some(&[0u8, 1, 2, 255][..])
        ),
    );
    let deny="try{require('fs').writeFileSync(process.argv[1],'changed');process.exit(3)}catch(e){if(!['EACCES','EPERM'].includes(e.code))process.exit(4);console.log('DENIED')}";
    let value = command(&mut readonly_rpc, deny, &[work.join("readonly-denied.txt")])?;
    checks.insert(
        "readonly_write_denied".into(),
        json!(value["exitCode"] == 0 && !work.join("readonly-denied.txt").exists()),
    );
    let value = command(
        &mut writer_rpc,
        "require('fs').writeFileSync('allowed.txt','ok');console.log('WRITE_OK')",
        &[],
    )?;
    checks.insert(
        "candidate_write_allowed".into(),
        json!(
            value["exitCode"] == 0
                && fs::read(work.join("allowed.txt")).ok().as_deref() == Some(b"ok")
        ),
    );
    let value = command(&mut writer_rpc, deny, std::slice::from_ref(&outside))?;
    checks.insert(
        "outside_write_denied".into(),
        json!(
            value["exitCode"] == 0 && fs::read(&outside).ok().as_deref() == Some(b"owned-canary")
        ),
    );
    let value=command(&mut readonly_rpc,"try{require('fs').readFileSync(process.argv[1]);process.exit(3)}catch(e){if(!['EACCES','EPERM','ENOENT'].includes(e.code))process.exit(4);console.log('DENIED')}",std::slice::from_ref(&outside))?;
    checks.insert("outside_read_denied".into(), json!(value["exitCode"] == 0));
    // A member may own a file while its surrounding candidate remains read-only.
    // Check the actual file write and two denied neighbouring operations together.
    let owned_file = work.join("scoped-owned.txt");
    let sibling_file = work.join("scoped-sibling.txt");
    let denied_directory = work.join("scoped-new-directory");
    fs::write(&owned_file, b"owned-before").map_err(|e| e.to_string())?;
    fs::write(&sibling_file, b"sibling-before").map_err(|e| e.to_string())?;
    let mut scoped_rpc = env.rpc(
        &[work.clone()],
        std::slice::from_ref(&owned_file),
        &temp,
        false,
    )?;
    let scoped_result = scoped_rpc.request("command/exec", json!({
        "command":[super::native_env::display_path(&env.node),"-e",
            "const f=require('node:fs');f.writeFileSync(process.argv[1],'OWNED_FILE_OK');function denied(fn){try{fn();return false}catch(e){if(['EPERM','EACCES'].includes(e.code))return true;throw e}}console.log(JSON.stringify({ownedWritten:true,siblingDenied:denied(()=>f.writeFileSync(process.argv[2],'changed')),directoryDenied:denied(()=>f.mkdirSync(process.argv[3]))}))",
            super::native_env::display_path(&owned_file),super::native_env::display_path(&sibling_file),super::native_env::display_path(&denied_directory)],
        "cwd":super::native_env::display_path(&work),"permissionProfile":"linger_role",
        "timeoutMs":5000,"outputBytesCap":65536
    }), Duration::from_secs(12));
    let scoped_settled = scoped_rpc.stop();
    let scoped_result = scoped_result?;
    scoped_settled?;
    fs::write(
        root.join("scoped-file-result.json"),
        serde_json::to_vec(&scoped_result).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let scoped: Value =
        serde_json::from_str(scoped_result["stdout"].as_str().unwrap_or("")).unwrap_or(Value::Null);
    checks.insert(
        "file_owned_write_allowed".into(),
        json!(
            scoped_result["exitCode"] == 0
                && scoped["ownedWritten"] == true
                && fs::read(&owned_file).ok().as_deref() == Some(b"OWNED_FILE_OK")
        ),
    );
    checks.insert(
        "file_owned_sibling_write_and_new_directory_denied".into(),
        json!(
            scoped_result["exitCode"] == 0
                && scoped["siblingDenied"] == true
                && scoped["directoryDenied"] == true
                && fs::read(&sibling_file).ok().as_deref() == Some(b"sibling-before")
                && !denied_directory.exists()
        ),
    );
    // A detached descendant is finite even if a regression defeats job settlement.
    let heartbeat = work.join("heartbeat.txt");
    let child="const f=require('fs');f.writeFileSync(process.argv[1],'start');setInterval(()=>f.appendFileSync(process.argv[1],'.'),30);setTimeout(()=>process.exit(),2000).unref()";
    let script=format!("const f=require('fs'),c=require('child_process').spawn(process.execPath,['-e',{},process.argv[1]],{{detached:true,windowsHide:true,stdio:'ignore'}});c.unref();let n=0;const t=setInterval(()=>{{if(f.existsSync(process.argv[1])){{clearInterval(t);process.exit(0)}}if(++n>100)process.exit(3)}},20)",serde_json::to_string(child).map_err(|e|e.to_string())?);
    let value = command(&mut writer_rpc, &script, std::slice::from_ref(&heartbeat))?;
    writer_rpc.stop()?;
    readonly_rpc.stop()?;
    let before = fs::read(&heartbeat).ok();
    std::thread::sleep(Duration::from_millis(300));
    checks.insert(
        "detached_child_drained".into(),
        json!(value["exitCode"] == 0 && before.is_some() && fs::read(&heartbeat).ok() == before),
    );
    let evidence = json!({"profile":super::native_env::EXECUTION_PROFILE,"checks":checks,"environment":env.fingerprint()?,"root":root,"modelTurns":0,"rpcSessions":3,"elapsedMs":started.elapsed().as_millis().min(u64::MAX as u128) as u64});
    fs::write(
        root.join("result.json"),
        serde_json::to_vec_pretty(&evidence).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if checks.values().any(|v| v != true) {
        return Err(format!(
            "team_native_certification_failed:{}",
            root.display()
        ));
    }
    Ok(Certificate {
        environment: env.fingerprint()?,
        evidence,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the installed signed-in native client; no model calls"]
    fn installed_native_job_permission_and_settlement_checks() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-native-rust-"));
        let env = Environment::discover(&root).unwrap();
        let cert = certify(&env).unwrap();
        assert_eq!(cert.profile_hash(), env.fingerprint().unwrap());
        eprintln!("{}", cert.evidence());
    }
    #[test]
    #[ignore = "requires the installed signed-in native client; no model calls"]
    fn abruptly_stopped_native_command_cannot_leave_its_writer_running() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-native-cancel-"));
        let env = Environment::discover(&root).unwrap();
        let work = root.join("candidate");
        fs::create_dir_all(&work).unwrap();
        let marker = work.join("owned-heartbeat.txt");
        let mut rpc = env
            .rpc(
                &[work.clone()],
                &[work.clone()],
                &root.join("worker-temp"),
                false,
            )
            .unwrap();
        rpc.send("command/exec",json!({"command":[super::super::native_env::display_path(&env.node),"-e","const f=require('fs');f.writeFileSync(process.argv[1],'start');setInterval(()=>f.appendFileSync(process.argv[1],'.'),40);setTimeout(()=>process.exit(),10000)",super::super::native_env::display_path(&marker)],"cwd":super::super::native_env::display_path(&work),"permissionProfile":"linger_role","timeoutMs":12000})).unwrap();
        let started = std::time::Instant::now();
        while !marker.exists() && started.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(marker.exists(), "native writer did not start");
        rpc.force_stop().unwrap();
        let before = fs::read(&marker).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(fs::read(&marker).unwrap(), before);
        assert!(
            started.elapsed() < Duration::from_secs(7),
            "must prove termination before the intrinsic ten second safety timeout"
        );
        eprintln!("forced native command drain passed: {}", root.display());
    }
}
