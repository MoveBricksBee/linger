use super::{repository::Repository, types::*, Runtime};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

static SEQ: AtomicUsize = AtomicUsize::new(1);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "linger-dev-teams-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn db(&self) -> PathBuf {
        self.0.join("teams.db")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.db());
        let _ = std::fs::remove_dir(&self.0);
    }
}
fn request(v: Value) -> Request {
    serde_json::from_value(v).unwrap()
}
fn save_role(repo: &mut Repository, role: Role, operation: &str) -> Role {
    serde_json::from_value(
        repo.execute(Request::SaveRole {
            operation_id: operation.into(),
            role,
        })
        .unwrap(),
    )
    .unwrap()
}
fn custom() -> Role {
    let mut r = builtin_roles().remove(0);
    r.role_id = "interaction-checker".into();
    r.revision = 0;
    r.builtin = false;
    r.name = "交互验收员".into();
    r.task_kinds = vec!["interaction-check".into()];
    r.capabilities = vec![Capability::Analyze, Capability::Verify];
    r
}
fn member(role: &Role, id: &str) -> Member {
    Member {
        member_id: id.into(),
        name: id.into(),
        role_ref: RoleRef {
            role_id: role.role_id.clone(),
            revision: role.revision,
        },
        client: "chatgpt".into(),
        model_preference: String::new(),
        capabilities: role.capabilities.clone(),
        owned_paths: role.owned_paths.clone(),
        accepting_tasks: true,
    }
}
fn team(role: &Role) -> Team {
    Team {
        team_id: "team-one".into(),
        revision: 0,
        name: "产品开发组".into(),
        brief: "实现优先级".into(),
        members: vec![member(role, "member-a"), member(role, "member-b")],
        archived: false,
    }
}
fn save_team(repo: &mut Repository, t: Team, operation: &str) -> Team {
    serde_json::from_value(
        repo.execute(Request::SaveTeam {
            operation_id: operation.into(),
            team: t,
        })
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn disabled_configuration_creates_no_host_directory_or_database() {
    let f = Fixture::new();
    let path = f.0.join("never-created").join("teams.db");
    let runtime = Runtime::new(path.clone());
    assert_eq!(runtime.status()["executionEnabled"], false);
    assert_eq!(
        runtime.request(Request::List {}).unwrap_err(),
        "team_configuration_disabled"
    );
    assert!(!path.parent().unwrap().exists());
    runtime.set_enabled(true).unwrap();
    runtime.set_enabled(false).unwrap();
    assert!(!path.exists());
}

#[test]
fn custom_roles_and_same_role_members_keep_distinct_identity_and_pinned_versions() {
    let f = Fixture::new();
    let mut repo = Repository::open(&f.db()).unwrap();
    let role = save_role(&mut repo, custom(), "role-create");
    let saved = save_team(&mut repo, team(&role), "team-create");
    assert_eq!(saved.members.len(), 2);
    assert_ne!(saved.members[0].member_id, saved.members[1].member_id);
    let mut edited = role.clone();
    edited.instructions = "新的工作要求".into();
    let revised = save_role(&mut repo, edited, "role-edit");
    assert_eq!(revised.revision, 2);
    let list = repo.execute(Request::List {}).unwrap();
    assert_eq!(list["teams"][0]["memberCount"], 2);
    let detail = repo
        .execute(Request::GetTeam {
            team_id: saved.team_id.clone(),
            revision: saved.revision,
        })
        .unwrap();
    assert_eq!(detail["members"][0]["roleRef"]["revision"], 1);
    let history = repo
        .execute(Request::RoleHistory {
            role_id: role.role_id.clone(),
            before_revision: None,
        })
        .unwrap();
    assert_eq!(history["roles"].as_array().unwrap().len(), 2);
    assert_eq!(
        repo.execute(Request::GetRole {
            role_id: role.role_id.clone(),
            revision: 1
        })
        .unwrap()["instructions"],
        role.instructions
    );
    drop(repo);
    let mut reopened = Repository::open(&f.db()).unwrap();
    assert_eq!(
        reopened.execute(Request::List {}).unwrap()["teams"][0]["revision"],
        1
    );
}

#[test]
fn compare_and_swap_and_operation_replay_are_transactional() {
    let f = Fixture::new();
    let mut first = Repository::open(&f.db()).unwrap();
    let mut second = Repository::open(&f.db()).unwrap();
    let role = custom();
    let req = Request::SaveRole {
        operation_id: "same-operation".into(),
        role: role.clone(),
    };
    let result = first.execute(req.clone()).unwrap();
    assert_eq!(second.execute(req).unwrap(), result);
    let mut changed = role.clone();
    changed.name = "另一份角色".into();
    assert_eq!(
        first
            .execute(Request::SaveRole {
                operation_id: "same-operation".into(),
                role: changed
            })
            .unwrap_err(),
        "team_operation_reused"
    );
    assert_eq!(
        second
            .execute(Request::SaveRole {
                operation_id: "stale-operation".into(),
                role
            })
            .unwrap_err(),
        "team_revision_conflict"
    );
    let role: Role = serde_json::from_value(result).unwrap();
    let mut a = role.clone();
    a.description = "窗口 A".into();
    let mut b = role;
    b.description = "窗口 B".into();
    save_role(&mut first, a, "window-a");
    assert_eq!(
        second
            .execute(Request::SaveRole {
                operation_id: "window-b".into(),
                role: b
            })
            .unwrap_err(),
        "team_revision_conflict"
    );
}

#[test]
fn role_archive_preserves_history_and_members_but_blocks_new_references() {
    let f = Fixture::new();
    let mut repo = Repository::open(&f.db()).unwrap();
    let role = save_role(&mut repo, custom(), "r1");
    let saved = save_team(&mut repo, team(&role), "t1");
    repo.execute(Request::ArchiveRole {
        operation_id: "archive".into(),
        role_id: role.role_id.clone(),
        expected_revision: 1,
    })
    .unwrap();
    let mut same = saved.clone();
    same.brief = "更新需求，不改变既有成员".into();
    same.members[0].accepting_tasks = false;
    same.members[0].name = "已暂停接单的既有成员".into();
    let saved = save_team(&mut repo, same, "t2");
    let mut new = saved.clone();
    new.members.push(member(&role, "new-member"));
    assert_eq!(
        repo.execute(Request::SaveTeam {
            operation_id: "t3".into(),
            team: new
        })
        .unwrap_err(),
        "team_role_inactive"
    );
    let mut removed = saved;
    removed.members.remove(0);
    let removed = save_team(&mut repo, removed, "remove-idle-config-member");
    assert_eq!(removed.members.len(), 1);
    let old: String = repo_test_query(
        &f.db(),
        "SELECT body FROM dev_team_templates WHERE revision=1",
    );
    let original: Team = serde_json::from_str(&old).unwrap();
    assert_eq!(original.members.len(), 2);
}
fn repo_test_query(path: &std::path::Path, query: &str) -> String {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row(query, [], |r| r.get(0))
        .unwrap()
}

#[test]
fn member_permissions_and_candidate_paths_cannot_exceed_role_ceiling() {
    let f = Fixture::new();
    let mut repo = Repository::open(&f.db()).unwrap();
    let mut r = custom();
    r.owned_paths = vec!["frontend".into()];
    let role = save_role(&mut repo, r, "r");
    let mut t = team(&role);
    t.members[0].capabilities.push(Capability::EditCandidate);
    assert_eq!(
        repo.execute(Request::SaveTeam {
            operation_id: "escalate".into(),
            team: t
        })
        .unwrap_err(),
        "team_member_exceeds_role"
    );
    let mut t = team(&role);
    t.members[0].owned_paths = vec!["frontend-other".into()];
    assert_eq!(
        repo.execute(Request::SaveTeam {
            operation_id: "scope".into(),
            team: t
        })
        .unwrap_err(),
        "team_member_exceeds_role"
    );
    for p in [
        "../host",
        "/absolute",
        "C:/host",
        "a/../host",
        "a\\b",
        "a//b",
    ] {
        let mut r = custom();
        r.owned_paths = vec![p.into()];
        assert_eq!(r.validate().unwrap_err(), "team_invalid_scope");
    }
    let mut t = team(&role);
    t.members[0].owned_paths = vec!["frontend/components".into()];
    save_team(&mut repo, t, "subset");
}

#[test]
fn identities_origins_and_execution_gate_cannot_be_forged_by_configuration() {
    let f = Fixture::new();
    let mut repo = Repository::open(&f.db()).unwrap();
    let mut r = custom();
    r.builtin = true;
    assert!(!save_role(&mut repo, r, "forge-origin").builtin);
    assert!(serde_json::from_value::<Request>(
        json!({"action":"start","executionProfile":"isolated"})
    )
    .is_err());
    assert!(
        serde_json::from_value::<Request>(json!({"action":"list","executionEnabled":true}))
            .is_err()
    );
    let role = custom();
    let mut t = team(&Role {
        revision: 1,
        ..role
    });
    t.members[1].member_id = t.members[0].member_id.clone();
    assert_eq!(t.validate().unwrap_err(), "team_invalid_member");
    let runtime = Runtime::new(f.db());
    runtime.set_enabled(true).unwrap();
    assert_eq!(runtime.status()["executionEnabled"], false);
}

#[test]
fn foreign_or_newer_databases_are_not_migrated() {
    let f = Fixture::new();
    assert!(Repository::open(&f.0.join("workflows.db")).is_err());
    assert!(!f.0.join("workflows.db").exists());
    let db = rusqlite::Connection::open(f.db()).unwrap();
    db.execute_batch(
        "CREATE TABLE existing_history(id TEXT); INSERT INTO existing_history VALUES('preserve');",
    )
    .unwrap();
    drop(db);
    assert!(Repository::open(&f.db()).is_err());
    assert_eq!(
        repo_test_query(&f.db(), "SELECT id FROM existing_history"),
        "preserve"
    );
    let newer = Fixture::new();
    let db = rusqlite::Connection::open(newer.db()).unwrap();
    db.execute_batch("PRAGMA application_id=1280593201; PRAGMA user_version=7;")
        .unwrap();
    drop(db);
    assert!(Repository::open(&newer.db()).is_err());
    let db = rusqlite::Connection::open(newer.db()).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        7
    );
}

#[test]
fn simultaneous_edits_have_exactly_one_winning_revision() {
    let f = Fixture::new();
    let mut repo = Repository::open(&f.db()).unwrap();
    let role = save_role(&mut repo, custom(), "initial");
    drop(repo);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let handles = (0..2)
        .map(|index| {
            let path = f.db();
            let barrier = barrier.clone();
            let mut role = role.clone();
            std::thread::spawn(move || {
                let mut repo = Repository::open(&path).unwrap();
                role.name = format!("writer-{index}");
                barrier.wait();
                repo.execute(Request::SaveRole {
                    operation_id: format!("concurrent-{index}"),
                    role,
                })
            })
        })
        .collect::<Vec<_>>();
    let outcomes = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(outcomes.iter().filter(|v| v.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|v| v.as_ref().is_err_and(|e| e == "team_revision_conflict"))
            .count(),
        1
    );
    let mut repo = Repository::open(&f.db()).unwrap();
    assert_eq!(
        repo.execute(Request::RoleHistory {
            role_id: role.role_id,
            before_revision: None,
        })
        .unwrap()["roles"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn team_archiving_is_versioned_and_builtin_archive_survives_host_reopen() {
    let f = Fixture::new();
    let mut repo = Repository::open(&f.db()).unwrap();
    let role = builtin_roles().remove(0);
    let t = save_team(&mut repo, team(&role), "team");
    repo.execute(request(json!({"action":"archiveTeam","operationId":"archive-team","teamId":t.team_id,"expectedRevision":t.revision}))).unwrap();
    repo.execute(request(json!({"action":"archiveRole","operationId":"archive-builtin","roleId":role.role_id,"expectedRevision":role.revision}))).unwrap();
    drop(repo);
    let mut repo = Repository::open(&f.db()).unwrap();
    let list = repo.execute(Request::List {}).unwrap();
    assert_eq!(list["teams"][0]["archived"], true);
    let lead = list["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["roleId"] == "builtin-lead")
        .unwrap();
    assert_eq!(lead["lifecycle"], "archived");
}

#[test]
fn large_saved_templates_do_not_overflow_directory_responses() {
    let f = Fixture::new();
    let mut repo = Repository::open(&f.db()).unwrap();
    let role = builtin_roles()
        .into_iter()
        .find(|r| r.role_id == "builtin-backend")
        .unwrap();
    let paths = (0..64)
        .map(|i| format!("module/{i}-{}", "a".repeat(195)))
        .collect::<Vec<_>>();
    let members = (0..32)
        .map(|i| {
            let mut m = member(&role, &format!("member-{i}"));
            m.owned_paths = paths.clone();
            m
        })
        .collect::<Vec<_>>();
    let mut total_bytes = 0;
    for i in 0..20 {
        let mut t = team(&role);
        t.team_id = format!("large-team-{i}");
        t.brief = "x".repeat(20_000);
        t.members = members.clone();
        total_bytes += serde_json::to_vec(&t).unwrap().len();
        save_team(&mut repo, t, &format!("large-save-{i}"));
    }
    assert!(
        total_bytes > 8 * 1024 * 1024,
        "Fixture must reproduce the former response overflow"
    );
    let list = repo.execute(Request::List {}).unwrap();
    assert_eq!(list["teams"].as_array().unwrap().len(), 20);
    assert!(serde_json::to_vec(&list).unwrap().len() < 100_000);
    assert!(list["teams"][0].get("members").is_none());
    assert!(list["roles"][0].get("instructions").is_none());
    let detail = repo
        .execute(Request::GetTeam {
            team_id: "large-team-0".into(),
            revision: 1,
        })
        .unwrap();
    assert_eq!(detail["members"].as_array().unwrap().len(), 32);
}

#[test]
fn role_history_is_paged_and_exact_old_revisions_stay_available() {
    let f = Fixture::new();
    let mut repo = Repository::open(&f.db()).unwrap();
    let mut role = custom();
    role.instructions = "x".repeat(19_900);
    for i in 0..125 {
        role = save_role(&mut repo, role, &format!("history-{i}"));
    }
    let mut cursor = None;
    let mut seen = Vec::new();
    loop {
        let page = repo
            .execute(Request::RoleHistory {
                role_id: role.role_id.clone(),
                before_revision: cursor,
            })
            .unwrap();
        let rows = page["roles"].as_array().unwrap();
        assert!(rows.len() <= 50);
        assert!(rows.iter().all(|r| r.get("instructions").is_none()));
        seen.extend(rows.iter().map(|r| r["revision"].as_u64().unwrap()));
        if seen.len() == 50 {
            role = save_role(&mut repo, role, "history-insert-between-pages");
        }
        cursor = page["nextBeforeRevision"].as_u64();
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, (1..=125).rev().collect::<Vec<_>>());
    let old = repo
        .execute(Request::GetRole {
            role_id: role.role_id.clone(),
            revision: 1,
        })
        .unwrap();
    assert_eq!(old["instructions"].as_str().unwrap().len(), 19_900);
    assert_eq!(
        repo.execute(Request::GetRole {
            role_id: role.role_id,
            revision: 9999
        })
        .unwrap_err(),
        "team_role_missing"
    );
}
