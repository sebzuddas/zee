//! Runs against the programs of Zee. Build them with `tooling/mechanism/build` and
//! `tooling/systems/build`; `script/zee test` passes the paths in `ZEE_MECHANISM`
//! and `ZEE_SYSTEMS`. Without them these tests are skipped.

use std::{path::PathBuf, sync::Arc, time::Duration};

use engineering_engine::{
    AgentRequest, Author, EngineSession, EngineStatus, SaveMode,
    simulator::{MECHANISMS, Program, SYSTEMS, Simulator},
};
use gpui::{AppContext as _, Entity, TestAppContext};
use serde_json::json;
use tempfile::TempDir;

/// Opens an empty design, unless the program is missing.
fn open(
    program: &'static Program,
    variable: &str,
    name: &str,
    cx: &mut TestAppContext,
) -> Option<(Entity<EngineSession>, TempDir)> {
    let Some(executable) = std::env::var_os(variable).map(PathBuf::from) else {
        eprintln!("skipped: {variable} is not set");
        return None;
    };
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join(name);
    program.create_design(&file).unwrap();
    let recovery = folder.path().join("recovery");
    let simulator = Simulator::new(program, executable, file.clone(), recovery);
    let session = cx.new(|cx| EngineSession::new(Arc::new(simulator), file.into(), cx));
    for _ in 0..500 {
        cx.run_until_parked();
        if session.read_with(cx, |session, _| *session.status() == EngineStatus::Ready) {
            break;
        }
        // The program is a real process, so the test clock cannot stand in.
        std::thread::sleep(Duration::from_millis(20));
    }
    Some((session, folder))
}

#[gpui::test]
async fn test_a_system_starts_from_an_empty_file(cx: &mut TestAppContext) {
    let Some((session, folder)) = open(&SYSTEMS, "ZEE_SYSTEMS", "a.sysml", cx) else {
        return;
    };
    let run = |command: &'static str, arguments, cx: &mut TestAppContext| {
        session.update(cx, |session, cx| {
            session.run_as(Author::Person, command, arguments, cx)
        })
    };
    let need = json!({ "kind": "need", "statement": "It is light." });
    run("add_item", need, cx).await.unwrap();
    let stage = json!({ "stage": "concept_of_operations" });
    run("create_document", stage, cx).await.unwrap();
    session
        .update(cx, |session, cx| session.save(SaveMode::Checked, cx))
        .await
        .unwrap();
    let model = std::fs::read_to_string(folder.path().join("a.sysml")).unwrap();
    assert!(model.contains("It is light."));
    let page = folder.path().join("a.system/concept-of-operations.md");
    assert!(std::fs::read_to_string(page).unwrap().contains("**N-1**"));
    session.read_with(cx, |session, _| {
        assert_eq!(session.state().undo_depth, 2);
        assert!(session.state().documents.iter().all(|it| !it.is_modified));
    });
}

#[gpui::test]
async fn test_undoes_the_request_of_an_agent(cx: &mut TestAppContext) {
    let Some((session, _folder)) = open(&MECHANISMS, "ZEE_MECHANISM", "a.mechanism", cx) else {
        return;
    };
    let request = AgentRequest {
        agent: "Codex".into(),
        conversation: "a".into(),
        number: 1,
    };
    let set_gravity = |author, is_on, cx: &mut TestAppContext| {
        session.update(cx, |session, cx| {
            session.run_as(author, "set_gravity", json!({ "is_on": is_on }), cx)
        })
    };
    let depth =
        |cx: &mut TestAppContext| session.read_with(cx, |session, _| session.state().undo_depth);
    set_gravity(Author::Person, false, cx).await.unwrap();
    for is_on in [true, false, true] {
        set_gravity(Author::Agent(request.clone()), is_on, cx)
            .await
            .unwrap();
    }
    assert_eq!(depth(cx), 4);
    let undo = |allowed, cx: &mut TestAppContext| {
        session.update(cx, |session, cx| {
            session.undo_request(request.clone(), allowed, cx)
        })
    };
    assert_eq!(undo(Vec::new(), cx).await.unwrap().steps, 3);
    assert_eq!(depth(cx), 1);
}
