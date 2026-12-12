use super::*;

#[test]
fn p0_p2_user_source_can_be_restored_from_another_project_without_overriding_newer_state(){
    let f=Fixture::new();let a=f.0.join("project-a");let b=f.0.join("project-b");fs::create_dir_all(&a).unwrap();fs::create_dir_all(&b).unwrap();
    f.write("home/.claude/skills/shared/SKILL.md","# Shared user skill\nKeep original bytes.\n");let home=f.0.join("home");
    let store=f.store("claude");store.op_upsert_empty_session("fixture-two").unwrap();store.mutate_sessions(|data|for row in &mut data.sessions{if row.id=="fixture-session"||row.id=="fixture-two"{row.workspace=Some(if row.id=="fixture-session"{a.to_string_lossy().into()}else{b.to_string_lossy().into()});row.workspace_source=Some("authoritative".into());row.extra.insert("platform".into(),json!("claude"));}}).unwrap();
    let first=context(&store,"fixture-session").unwrap();let mut out=inventory(&first,Some(&home));controls::augment(&store,&first,&mut out).unwrap();let row=out.resources.iter().find(|row|row.kind=="skill"&&row.source_kind=="user"&&row.path.contains("shared")).unwrap().clone();assert!(row.controllable);scans::remember(&store,&first,"scope-a",&out.resources);
    controls::apply(&store,&first,&json!({"operationId":"scope-disable","resourceId":row.resource_id,"inventoryRevision":"scope-a","contentRevision":row.content_revision,"enabled":false})).unwrap();assert!(!home.join(".claude/skills/shared/SKILL.md").exists());
    let second=context(&store,"fixture-two").unwrap();let mut out=inventory(&second,Some(&home));controls::augment(&store,&second,&mut out).unwrap();let disabled=out.resources.iter().find(|r|r.resource_id==row.resource_id).unwrap().clone();assert_eq!(disabled.configured_mode,"disabled");scans::remember(&store,&second,"scope-b",&out.resources);
    controls::apply(&store,&second,&json!({"operationId":"scope-restore","resourceId":disabled.resource_id,"inventoryRevision":"scope-b","contentRevision":disabled.content_revision,"enabled":true})).unwrap();assert_eq!(fs::read_to_string(home.join(".claude/skills/shared/SKILL.md")).unwrap(),"# Shared user skill\nKeep original bytes.\n");
    let mut refreshed=inventory(&first,Some(&home));controls::augment(&store,&first,&mut refreshed).unwrap();assert!(refreshed.resources.iter().any(|r|r.kind=="skill"&&r.source_kind=="user"&&r.configured_mode!="disabled"));assert!(!refreshed.resources.iter().any(|r|r.configured_mode=="disabled"&&r.path.contains("shared")));
}

#[test]
fn p0_p2_project_source_toggles_restore_exact_bytes_without_claiming_native_adoption(){
    let f=Fixture::new();f.write(".claude/rules/local.md","# Original\nPreserve every byte.\n");let store=f.store("claude");
    let list=super::request(&store,&json!({"action":"list","sessionId":"fixture-session","requestId":"toggle-list"})).unwrap();
    let row=list["resources"].as_array().unwrap().iter().find(|r|r["path"].as_str().unwrap_or("").ends_with("local.md")).unwrap();assert_eq!(row["controllable"],true);
    let off=json!({"action":"toggle","sessionId":"fixture-session","contextId":list["context"]["contextId"],"resourceId":row["resourceId"],"contentRevision":row["contentRevision"],"inventoryRevision":list["revision"],"enabled":false,"operationId":"disable-project-rule"});
    let result=super::request(&store,&off).unwrap();assert_eq!(result["adoption"],"unverified");assert!(!f.0.join(".claude/rules/local.md").exists());
    // Crash after create-new hard link but before unlinking the source and
    // recording/releasing the operation. Listing reconciles only real files.
    let ledger=store.dir().join("instruction-controls").join(format!("{}.json",list["context"]["configurationTargetId"].as_str().unwrap()));
    let saved:Value=serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();let backup=PathBuf::from(saved[0]["backup"].as_str().unwrap());let source=PathBuf::from(saved[0]["path"].as_str().unwrap());fs::hard_link(&backup,&source).unwrap();
    let owner=format!("instruction:{}",digest(b"disable-project-rule"));let key=format!("instruction-operation/{}",digest(b"disable-project-rule"));
    let mut journal=crate::session_autonomy::Repository::open(&store.dir().join("session_autonomy.db")).unwrap();let prior=journal.global(&key).unwrap().unwrap();journal.set_global(&key,&json!({"signature":prior["signature"],"state":"prepared"})).unwrap();journal.acquire(&owner,&owner,1,&[crate::session_autonomy::Resource::directory(source.parent().unwrap()).unwrap()]).unwrap();drop(journal);
    let disabled=super::request(&store,&json!({"action":"list","sessionId":"fixture-session","requestId":"disabled-list"})).unwrap();
    let row=disabled["resources"].as_array().unwrap().iter().find(|r|r["resourceId"]==off["resourceId"]).unwrap();assert_eq!(row["configuredMode"],"disabled");
    assert!(!source.exists());let journal=crate::session_autonomy::Repository::open(&store.dir().join("session_autonomy.db")).unwrap();assert!(journal.claim_token(&owner).unwrap().is_none());drop(journal);
    let preview = json!({"action":"content","sessionId":"fixture-session","contextId":disabled["context"]["contextId"],"resourceId":row["resourceId"],"contentRevision":row["contentRevision"],"inventoryRevision":disabled["revision"]});
    assert_eq!(super::request(&store, &preview).unwrap()["text"], "# Original\nPreserve every byte.\n");
    let on=json!({"action":"toggle","sessionId":"fixture-session","contextId":disabled["context"]["contextId"],"resourceId":row["resourceId"],"contentRevision":row["contentRevision"],"inventoryRevision":disabled["revision"],"enabled":true,"operationId":"restore-project-rule"});
    f.write(".claude/rules/local.md","new user file");assert!(super::request(&store,&on).is_err());assert_eq!(fs::read_to_string(f.0.join(".claude/rules/local.md")).unwrap(),"new user file");fs::remove_file(f.0.join(".claude/rules/local.md")).unwrap();
    super::request(&store,&on).unwrap();assert_eq!(fs::read_to_string(f.0.join(".claude/rules/local.md")).unwrap(),"# Original\nPreserve every byte.\n");
    assert!(super::request(&store, &preview).is_err(), "the disabled snapshot is stale after restoration");
    super::request(&store,&off).unwrap();assert!(f.0.join(".claude/rules/local.md").exists(),"a delayed old disable receipt must not undo a newer restore");
}

#[test]
fn recovery_leaves_independent_identical_files_and_reports_conflict() {
    let f = Fixture::new();
    f.write(".claude/rules/local.md", "same bytes\n");
    let store = f.store("claude");
    let list_request = json!({"action":"list","sessionId":"fixture-session"});
    let list = request(&store, &list_request).unwrap();
    let row = list["resources"].as_array().unwrap().iter().find(|row| {
        row["name"] == "local.md" && row["sourceKind"] == "project"
    }).unwrap();
    let disable = json!({"action":"toggle","sessionId":"fixture-session","contextId":list["context"]["contextId"],
        "resourceId":row["resourceId"],"contentRevision":row["contentRevision"],"inventoryRevision":list["revision"],
        "enabled":false,"operationId":"disable-conflict"});
    assert_eq!(request(&store, &disable).unwrap()["ok"], true);
    let directory = f.0.join(".claude/rules");
    let backup = fs::read_dir(&directory).unwrap().next().unwrap().unwrap().path();
    let source = directory.join("local.md");
    fs::copy(&backup, &source).unwrap();

    let key = format!("instruction-operation/{}", digest(b"disable-conflict"));
    let mut journal = crate::session_autonomy::Repository::open(&store.dir().join("session_autonomy.db")).unwrap();
    let prior = journal.global(&key).unwrap().unwrap();
    journal.set_global(&key, &json!({"signature":prior["signature"],"state":"prepared"})).unwrap();
    drop(journal);

    let refreshed = request(&store, &list_request).unwrap();
    assert!(refreshed["coverage"]["byKind"]["rule"]["gaps"].as_array().unwrap().iter()
        .any(|gap| gap.as_str().unwrap_or_default().contains("保留两者")));
    let receipt = request(&store, &disable).unwrap();
    assert_eq!(receipt["ok"], false);
    assert_eq!(receipt["conflict"], true);
    assert_eq!(fs::read_to_string(source).unwrap(), "same bytes\n");
    assert_eq!(fs::read_to_string(backup).unwrap(), "same bytes\n");
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(crate::store::gen_id("linger-inventory-test-"));
        fs::create_dir_all(&path).unwrap();
        #[cfg(target_os = "macos")]
        let path = fs::canonicalize(&path).unwrap_or(path);
        Self(path)
    }
    fn write(&self, name: &str, body: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    fn context(&self, engine: &str) -> Context {
        Context {
            context_id: "ctx".into(),
            host_id: "host".into(),
            session_id: "test".into(),
            engine: engine.into(),
            transport: "native".into(),
            workspace: fs::canonicalize(&self.0)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            binding_status: "authoritative".into(),
            configuration_target_id: "target".into(),
        }
    }
    fn store(&self, engine: &str) -> Store {
        let store = Store::load(self.0.join("data"));
        store.op_upsert_empty_session("fixture-session").unwrap();
        store
            .mutate_sessions(|data| {
                let s = data
                    .sessions
                    .iter_mut()
                    .find(|s| s.id == "fixture-session")
                    .unwrap();
                s.workspace = Some(self.0.to_string_lossy().into_owned());
                s.workspace_source = Some("authoritative".into());
                s.extra.insert("platform".into(), json!(engine));
            })
            .unwrap();
        store
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(&base).unwrap_or(base);
        assert!(self.0.is_absolute() && self.0.starts_with(base));
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn recursive_project_scan_cannot_starve_user_and_parent_sources() {
    let f = Fixture::new();
    f.write("AGENTS.md", "parent rule");
    f.write("home/.agents/skills/user-skill/SKILL.md", "user skill");
    f.write("work/.agents/skills/project-skill/SKILL.md", "project skill");
    let busy = f.0.join("work/busy");
    fs::create_dir_all(&busy).unwrap();
    for i in 0..MAX_ENTRIES {
        fs::write(busy.join(format!("file-{i}")), []).unwrap();
    }
    let mut ctx = f.context("chatgpt");
    ctx.workspace = fs::canonicalize(f.0.join("work")).unwrap().to_string_lossy().into_owned();
    let out = inventory(&ctx, Some(&f.0.join("home")));
    assert!(out.resources.iter().any(|row| row.source_kind == "project" && row.name == "project-skill"));
    assert!(out.resources.iter().any(|row| row.source_kind == "user" && row.name == "user-skill"));
    assert!(out.resources.iter().any(|row| row.source_kind == "ancestor" && row.name == "AGENTS.md"));
    assert!(out.gaps.iter().any(|gap| gap.contains("扫描预算") || gap.contains("时间预算")));
}

#[test]
fn native_catalog_uses_the_bound_path_and_preserves_partial_evidence() {
    let f = Fixture::new();
    for name in ["listed", "unknown", "missing"] {
        f.write(&format!(".agents/skills/{name}/SKILL.md"), "fixture");
    }
    let ctx = f.context("chatgpt");
    let out = inventory(&ctx, None);
    let mut response = json!({"data":[{"cwd": f.0, "skills":[
        {"path": f.0.join(".agents/skills/listed/SKILL.md"), "enabled": true},
        {"path": f.0.join(".agents/skills/unknown/SKILL.md")},
    ], "errors":[{"message":"a source could not be enumerated"}]}]});
    let partial = host_skill_evidence(&ctx, &out.resources, &response).unwrap();
    let state = |report: &Value, name: &str| {
        let resource = out.resources.iter().find(|row| row.name == name).unwrap();
        report["rows"].as_array().unwrap().iter().find(|row| row["resourceId"] == resource.resource_id)
            .unwrap()["state"].as_str().unwrap().to_owned()
    };
    assert_eq!(partial["complete"], false);
    assert_eq!(state(&partial, "listed"), "native_catalog_enabled");
    assert_eq!(state(&partial, "unknown"), "native_catalog_listed");
    assert_eq!(state(&partial, "missing"), "native_catalog_unverified");
    response["data"][0]["errors"] = json!([]);
    let complete = host_skill_evidence(&ctx, &out.resources, &response).unwrap();
    assert_eq!(state(&complete, "missing"), "native_catalog_absent");
    response["data"][0]["cwd"] = json!(f.0.parent());
    assert!(host_skill_evidence(&ctx, &out.resources, &response).is_err());
}

#[test]
fn skill_and_rule_with_same_name_have_distinct_identity() {
    let f = Fixture::new();
    f.write(
        ".cursor/skills/same/SKILL.md",
        "---\nname: same\ndescription: >-\n  first line\n  second line\n---\nbody",
    );
    f.write(
        ".cursor/rules/same.mdc",
        "---\nname: same\nalwaysApply: false\n---\nrule",
    );
    let out = inventory(&f.context("cursor"), None);
    let rows = out
        .resources
        .iter()
        .filter(|r| r.name == "same")
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].resource_id, rows[1].resource_id);
    assert!(rows
        .iter()
        .all(|r| r.observed_loaded == "unknown" && !r.controllable));
    assert!(rows
        .iter()
        .any(|r| r.description == "first line second line"));
    assert!(rows
        .iter()
        .filter(|r| r.kind == "rule")
        .all(|r| r.configured_mode != "disabled"));
}

#[test]
fn import_cycles_stop_and_keep_source_relationships() {
    let f = Fixture::new();
    f.write("CLAUDE.md", "@more.md\n");
    f.write("more.md", "@CLAUDE.md\n");
    let out = inventory(&f.context("claude"), None);
    assert!(out
        .resources
        .iter()
        .any(|r| r.path.ends_with("more.md") && !r.import_chain.is_empty()));
    assert!(out.resources.len() < 5);
}

#[test]
fn unavailable_binding_does_not_scan_candidate_workspace() {
    let f = Fixture::new();
    f.write("AGENTS.md", "private");
    let mut ctx = f.context("cursor");
    ctx.binding_status = "unavailable".into();
    let out = inventory(&ctx, None);
    assert!(out.resources.is_empty());
    assert!(!out.gaps.is_empty());
}

#[test]
fn bot_and_unknown_hosts_do_not_inherit_cursor_sources() {
    let f = Fixture::new();
    f.write(".cursor/skills/secret/SKILL.md", "secret");
    for host in ["grok-bot", "unknown", "kiro"] {
        assert!(inventory(&f.context(host), None).resources.is_empty());
    }
}

#[test]
fn bad_utf8_and_oversized_files_keep_visible_errors() {
    let f = Fixture::new();
    f.write(".cursor/rules/bad.mdc", "placeholder");
    fs::write(f.0.join(".cursor/rules/bad.mdc"), [0xff, 0xfe]).unwrap();
    f.write("AGENTS.md", &"a".repeat(MAX_BYTES as usize + 1));
    let out = inventory(&f.context("cursor"), None);
    assert_eq!(
        out.resources
            .iter()
            .filter(|r| r.reason.starts_with("原文读取失败"))
            .count(),
        2
    );
    assert!(out.gaps.iter().any(|g| g.contains("256 KiB")));
}

#[test]
fn bindings_reject_changed_project_and_arbitrary_resources() {
    let f = Fixture::new();
    f.write("AGENTS.md", "original");
    let store = f.store("cursor");
    let original = context(&store, "fixture-session").unwrap();
    let bad = json!({"action":"content","sessionId":"fixture-session","contextId":original.context_id,
        "resourceId":"C:/arbitrary.md","contentRevision":""});
    assert!(request(&store, &bad).is_err());
    let second = Fixture::new();
    store
        .mutate_sessions(|data| {
            data.sessions[0].workspace = Some(second.0.to_string_lossy().into_owned())
        })
        .unwrap();
    assert_ne!(
        context(&store, "fixture-session").unwrap().context_id,
        original.context_id
    );
    assert!(request(&store, &bad).unwrap_err().contains("绑定已变化"));
}

#[test]
fn content_version_changes_are_rejected_and_text_is_returned_verbatim() {
    let f = Fixture::new();
    f.write("AGENTS.md", "<script>alert('fixture')</script>");
    let store = f.store("cursor");
    let ctx = context(&store, "fixture-session").unwrap();
    let out = inventory(&ctx, None);
    let row = out
        .resources
        .iter()
        .find(|r| r.path.ends_with("AGENTS.md"))
        .unwrap();
    let req = json!({"action":"content","sessionId":"fixture-session","contextId":ctx.context_id,
        "resourceId":row.resource_id,"contentRevision":row.content_revision});
    assert_eq!(
        request(&store, &req).unwrap()["text"],
        "<script>alert('fixture')</script>"
    );
    f.write("AGENTS.md", "changed");
    assert!(request(&store, &req).unwrap_err().contains("内容已变化"));
}

#[test]
fn host_identity_survives_restart_and_unknown_schema_does_not_enable_writes() {
    let f = Fixture::new();
    let store = f.store("claude");
    let ctx = context(&store, "fixture-session").unwrap();
    let loaded = Store::load(store.dir().into());
    assert_eq!(
        context(&loaded, "fixture-session").unwrap().host_id,
        ctx.host_id
    );
    f.write("data/instruction-policy-v1.json", "{\"schemaVersion\":999}");
    assert!(request(
        &store,
        &json!({"action":"apply","sessionId":"fixture-session","contextId":ctx.context_id})
    )
    .is_err());
}

#[test]
fn same_project_transport_and_agent_changes_invalidate_context() {
    let f = Fixture::new();
    let store = f.store("chatgpt");
    let desktop = context(&store, "fixture-session").unwrap();
    assert_eq!(desktop.transport, "desktop");
    store
        .mutate_sessions(|data| {
            data.sessions[0]
                .extra
                .insert("chatgptTransport".into(), json!("silent"));
        })
        .unwrap();
    assert_ne!(
        context(&store, "fixture-session").unwrap().context_id,
        desktop.context_id
    );
}

#[test]
fn cursor_compatibility_roots_and_native_instructions_are_visible() {
    let f = Fixture::new();
    f.write(
        ".claude/skills/compat/SKILL.md",
        "---\nname: compat\n---\nbody",
    );
    let home = Fixture::new();
    home.write(
        ".agents/skills/user-skill/SKILL.md",
        "---\nname: user-skill\n---\nbody",
    );
    let out = inventory(&f.context("cursor"), Some(&home.0));
    assert!(out.resources.iter().any(|row| row.name == "compat"));
    assert!(out
        .resources
        .iter()
        .any(|row| row.name == "user-skill" && row.source_kind == "user"));
    let mut silent = f.context("chatgpt");
    silent.transport = "silent".into();
    let out = inventory(&silent, None);
    let injected = out
        .resources
        .iter()
        .find(|row| row.inline_text.is_some())
        .unwrap();
    assert!(injected
        .inline_text
        .as_ref()
        .unwrap()
        .contains(&silent.session_id));
    assert_eq!(injected.observed_loaded, "unknown");
}

#[test]
fn cancellation_is_session_scoped_and_can_overtake_registration() {
    let f = Fixture::new();
    let store = f.store("cursor");
    let ctx = context(&store, "fixture-session").unwrap();
    request(
        &store,
        &json!({"action":"cancel","sessionId":ctx.session_id,"requestId":"before-start"}),
    )
    .unwrap();
    assert!(request(
        &store,
        &json!({"action":"list","sessionId":ctx.session_id,"requestId":"before-start"})
    )
    .unwrap_err()
    .contains("已取消"));
    let lease = scans::begin(&store, &ctx, "in-progress").unwrap();
    let mut other = ctx.clone();
    other.session_id = "another-session".into();
    scans::cancel(&store, &other, "in-progress").unwrap();
    assert!(!lease.flag.load(Ordering::Relaxed));
    scans::cancel(&store, &ctx, "in-progress").unwrap();
    assert!(lease.flag.load(Ordering::Relaxed));
    let mut scan = Inventory::new();
    scan.cancelled = lease.flag.clone();
    f.write("AGENTS.md", "fixture");
    scan.add(&ctx, &f.0.join("AGENTS.md"), "rule", "project", vec![]);
    assert!(scan.resources.is_empty());
}

#[test]
fn directory_deadlines_are_partial_and_kind_coverage_is_not_inferred_from_counts() {
    let f = Fixture::new();
    let mut scan = Inventory::new();
    scan.deadline = Instant::now() - Duration::from_secs(1);
    scan.directory(&f.context("cursor"), &f.0, "skill", "project");
    assert!(scan.timed_out && scan.resources.is_empty());
    assert!(scan.gaps.iter().any(|gap| gap.contains("时间预算")));
    let out = inventory(&f.context("cursor"), None);
    assert!(out.sources.iter().any(|source| source["kind"] == "skill"
        && source["present"] == false
        && source["status"] == "complete"));
}

#[test]
fn immutable_snapshot_authorizes_preview_and_rechecks_current_content() {
    let f = Fixture::new();
    f.write("AGENTS.md", "first");
    let store = f.store("cursor");
    let listed = request(
        &store,
        &json!({"action":"list","sessionId":"fixture-session"}),
    )
    .unwrap();
    let row = listed["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"].as_str().unwrap().ends_with("AGENTS.md"))
        .unwrap();
    let req = json!({"action":"content","sessionId":"fixture-session","contextId":listed["context"]["contextId"],
        "inventoryRevision":listed["revision"],"resourceId":row["resourceId"],"contentRevision":row["contentRevision"]});
    assert_eq!(request(&store, &req).unwrap()["text"], "first");
    f.write("AGENTS.md", "second");
    assert!(request(&store, &req).unwrap_err().contains("来源已变化"));
    let mut forged = req;
    forged["inventoryRevision"] = json!("unknown");
    assert!(request(&store, &forged).unwrap_err().contains("快照已过期"));
}

#[test]
fn configuration_domain_is_shared_while_chat_and_owner_bindings_are_distinct() {
    let f = Fixture::new();
    let store = f.store("chatgpt");
    let a = context(&store, "fixture-session").unwrap();
    store.op_upsert_empty_session("second-session").unwrap();
    store
        .mutate_sessions(|data| {
            let row = data
                .sessions
                .iter_mut()
                .find(|s| s.id == "second-session")
                .unwrap();
            row.workspace = Some(f.0.to_string_lossy().into_owned());
            row.workspace_source = Some("authoritative".into());
            row.extra.insert("platform".into(), json!("chatgpt"));
            row.extra
                .insert("threadId".into(), json!("different-thread"));
        })
        .unwrap();
    let b = context(&store, "second-session").unwrap();
    assert_eq!(a.configuration_target_id, b.configuration_target_id);
    assert_ne!(a.context_id, b.context_id);
    store
        .mutate_sessions(|data| {
            data.sessions[0]
                .extra
                .insert("chatgptNativeOwnedJobName".into(), json!("new-owner"));
        })
        .unwrap();
    let restarted = context(&store, "fixture-session").unwrap();
    assert_ne!(restarted.context_id, a.context_id);
    assert_eq!(restarted.configuration_target_id, a.configuration_target_id);
}

#[test]
fn saved_claude_declarations_do_not_claim_host_adoption_or_expose_unrelated_settings() {
    let f = Fixture::new();
    f.write(
        ".claude/skills/check/SKILL.md",
        "---\nname: check\n---\nfixture",
    );
    f.write("CLAUDE.md", "rule");
    f.write(
        ".claude/settings.local.json",
        &json!({"env":{"TOKEN":"do-not-expose"},"skillOverrides":{"check":"off"},
        "claudeMdExcludes":[f.0.join("CLAUDE.md").to_string_lossy()]})
        .to_string(),
    );
    let out = inventory(&f.context("claude"), None);
    let skill = out
        .resources
        .iter()
        .find(|row| row.kind == "skill")
        .unwrap();
    assert_eq!(skill.configuration_observations[0]["value"], "off");
    assert!(!skill.controllable && skill.observed_loaded == "unknown");
    let rule = out
        .resources
        .iter()
        .find(|row| row.path.ends_with("CLAUDE.md"))
        .unwrap();
    assert_eq!(rule.configuration_observations[0]["value"], "excluded");
    assert!(!serde_json::to_string(&out.resources)
        .unwrap()
        .contains("do-not-expose"));
}

#[test]
fn local_kiro_agent_resources_take_precedence_and_preserve_unknown_loading() {
    let f = Fixture::new();
    let home = Fixture::new();
    f.write(
        ".kiro/skills/test/SKILL.md",
        "---\nname: test\n---\nfixture",
    );
    f.write(".kiro/steering/test.md", "rule");
    f.write("secret.json", "{\"secret\":\"never-preview-as-rule\"}");
    f.write(
        ".kiro/agents/linger-acp.json",
        &json!({"prompt":"local-agent", "resources":[
        "skill://.kiro/skills/test/SKILL.md","file://.kiro/steering/test.md","file://secret.json","skill://secret.json"]})
        .to_string(),
    );
    home.write(
        ".kiro/agents/linger-acp.json",
        "{\"prompt\":\"unused-global-agent\"}",
    );
    let out = inventory(&f.context("kiro"), Some(&home.0));
    assert!(out.resources.iter().any(|row| row.name == "test"
        && row.kind == "skill"
        && row.source_kind == "agent_resource"));
    assert!(out
        .resources
        .iter()
        .any(|row| row.path.ends_with("test.md")));
    assert!(out
        .resources
        .iter()
        .all(|row| row.observed_loaded == "unknown"));
    let serialized = serde_json::to_string(&out.resources).unwrap();
    assert!(!serialized.contains("secret.json"));
    assert!(out
        .resources
        .iter()
        .any(|row| row.inline_text.as_deref() == Some("local-agent")));
    assert!(!out
        .resources
        .iter()
        .any(|row| row.inline_text.as_deref() == Some("unused-global-agent")));
    let prompt = out
        .resources
        .iter()
        .find(|row| row.inline_text.is_some())
        .unwrap();
    let req = json!({"resourceId":prompt.resource_id,"contentRevision":prompt.content_revision});
    assert_eq!(
        content_response(&f.context("kiro"), &out.resources, &req).unwrap()["text"],
        "local-agent"
    );
    f.write(
        ".kiro/agents/linger-acp.json",
        "{\"prompt\":\"changed-agent\"}",
    );
    assert!(content_response(&f.context("kiro"), &out.resources, &req)
        .unwrap_err()
        .contains("来源已变化"));
}

#[test]
fn multiline_path_conditions_are_preserved_as_declarations() {
    let f = Fixture::new();
    f.write(
        ".claude/rules/conditional.md",
        "---\npaths:\n  - src/**/*.ts\n---\nfixture",
    );
    let out = inventory(&f.context("claude"), None);
    let row = out
        .resources
        .iter()
        .find(|row| row.path.ends_with("conditional.md"))
        .unwrap();
    assert_eq!(row.configured_mode, "conditional");
    assert!(row.conditions["paths"]
        .as_str()
        .unwrap()
        .contains("src/**/*.ts"));
    assert_eq!(row.applicability, "unknown");
}

#[test]
fn source_errors_remain_specific_to_resource_kind_and_each_scan() {
    let f = Fixture::new();
    f.write(".claude/skills/bad/SKILL.md", "temporary");
    fs::write(f.0.join(".claude/skills/bad/SKILL.md"), [0xff]).unwrap();
    let mut out = inventory(&f.context("claude"), None);
    assert!(out
        .kind_gaps("skill")
        .iter()
        .any(|error| error.contains("UTF-8")));
    assert!(!out
        .kind_gaps("rule")
        .iter()
        .any(|error| error.contains("UTF-8")));
    let file = f.0.join("not-a-directory");
    fs::write(&file, "fixture").unwrap();
    out.directory(&f.context("claude"), &file, "skill", "project");
    out.directory(&f.context("claude"), &file, "rule", "project");
    assert!(out
        .sources
        .iter()
        .rev()
        .take(2)
        .all(|source| source["status"] == "unavailable"));
}

#[test]
fn antigravity_inventory_includes_the_actual_linger_writer_paths() {
    let f = Fixture::new();
    let home = Fixture::new();
    f.write(
        ".agents/rules/linger.md",
        "# Linger MCP Usage Directive\nproject",
    );
    home.write(
        ".gemini/rules/linger.md",
        "# Linger MCP Usage Directive\nuser",
    );
    home.write(
        ".gemini/config/plugins/linger/rules/AGENTS.md",
        "# Linger MCP Usage Directive\nplugin",
    );
    home.write(
        ".gemini/config/plugins/linger/rules/GEMINI.md",
        "# Linger MCP Usage Directive\nplugin",
    );
    let out = inventory(&f.context("antigravity"), Some(&home.0));
    assert!(out.resources.iter().any(|row| row.source_kind == "project"
        && row
            .path
            .replace('\\', "/")
            .contains(".agents/rules/linger.md")));
    assert!(out.resources.iter().any(|row| row.source_kind == "linger"
        && row
            .path
            .replace('\\', "/")
            .contains(".gemini/rules/linger.md")));
    assert_eq!(
        out.resources
            .iter()
            .filter(|row| row.source_kind == "plugin" && row.integration_role)
            .count(),
        2
    );
}

#[test]
fn cached_import_removed_from_its_parent_no_longer_authorizes_external_preview() {
    let f = Fixture::new();
    let outside = Fixture::new();
    outside.write("external.md", "external fixture");
    f.write(
        "CLAUDE.md",
        &format!("@{}\n", outside.0.join("external.md").display()),
    );
    let store = f.store("claude");
    let listed = request(
        &store,
        &json!({"action":"list","sessionId":"fixture-session"}),
    )
    .unwrap();
    let row = listed["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"].as_str().unwrap().ends_with("external.md"))
        .unwrap();
    let req = json!({"action":"content","sessionId":"fixture-session","contextId":listed["context"]["contextId"],
        "inventoryRevision":listed["revision"],"resourceId":row["resourceId"],"contentRevision":row["contentRevision"]});
    assert_eq!(request(&store, &req).unwrap()["text"], "external fixture");
    f.write("CLAUDE.md", "Import removed\n");
    assert!(request(&store, &req).unwrap_err().contains("来源已变化"));
}

#[test]
fn cached_agent_resource_removed_from_current_config_is_not_previewed() {
    let f = Fixture::new();
    f.write(".kiro/steering/private.md", "agent fixture");
    f.write(
        ".kiro/agents/linger-acp.json",
        "{\"prompt\":\"fixture\",\"resources\":[\"file://.kiro/steering/private.md\"]}",
    );
    let store = f.store("kiro");
    let listed = request(
        &store,
        &json!({"action":"list","sessionId":"fixture-session"}),
    )
    .unwrap();
    let row = listed["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["path"].as_str().unwrap().ends_with("private.md"))
        .unwrap();
    let req = json!({"action":"content","sessionId":"fixture-session","contextId":listed["context"]["contextId"],
        "inventoryRevision":listed["revision"],"resourceId":row["resourceId"],"contentRevision":row["contentRevision"]});
    assert_eq!(request(&store, &req).unwrap()["text"], "agent fixture");
    f.write(
        ".kiro/agents/linger-acp.json",
        "{\"prompt\":\"fixture\",\"resources\":[]}",
    );
    assert!(request(&store, &req).unwrap_err().contains("来源已变化"));
}

#[test]
fn unavailable_content_version_does_not_match_a_recovered_empty_file() {
    let f = Fixture::new();
    f.write("AGENTS.md", "temporary");
    fs::write(f.0.join("AGENTS.md"), [0xff]).unwrap();
    let store = f.store("cursor");
    let listed = request(
        &store,
        &json!({"action":"list","sessionId":"fixture-session"}),
    )
    .unwrap();
    let target = fs::canonicalize(f.0.join("AGENTS.md")).unwrap();
    let row = listed["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            fs::canonicalize(row["path"].as_str().unwrap())
                .ok()
                .as_ref()
                == Some(&target)
        })
        .unwrap();
    assert!(row["contentRevision"]
        .as_str()
        .unwrap()
        .starts_with("unavailable-"));
    let req = json!({"action":"content","sessionId":"fixture-session","contextId":listed["context"]["contextId"],
        "inventoryRevision":listed["revision"],"resourceId":row["resourceId"],"contentRevision":row["contentRevision"]});
    f.write("AGENTS.md", "");
    assert!(request(&store, &req).unwrap_err().contains("请刷新"));
    let current = request(
        &store,
        &json!({"action":"list","sessionId":"fixture-session"}),
    )
    .unwrap();
    let row = current["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["resourceId"] == req["resourceId"])
        .unwrap();
    let mut fresh = req;
    fresh["inventoryRevision"] = current["revision"].clone();
    fresh["contentRevision"] = row["contentRevision"].clone();
    assert_eq!(request(&store, &fresh).unwrap()["text"], "");
}
