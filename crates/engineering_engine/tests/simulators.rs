//! Runs against the simulators of Zee. Build them with `tooling/mechanism/build`;
//! `script/zee test` passes the path in `ZEE_MECHANISM`. Without it these tests
//! are skipped.

use std::{path::PathBuf, sync::Arc, time::Duration};

use engineering_engine::{
    AgentRequest, Author, EngineSession, EngineStatus,
    simulator::{MECHANISMS, Simulator},
};
use gpui::{AppContext as _, TestAppContext};
use serde_json::json;

#[gpui::test]
async fn test_undoes_the_request_of_an_agent(cx: &mut TestAppContext) {
    let Some(executable) = std::env::var_os("ZEE_MECHANISM").map(PathBuf::from) else {
        eprintln!("skipped: ZEE_MECHANISM is not set");
        return;
    };
    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.mechanism");
    MECHANISMS.create_design(&file).unwrap();
    let recovery = folder.path().join("recovery");
    let simulator = Simulator::new(&MECHANISMS, executable, file.clone(), recovery);
    let session = cx.new(|cx| EngineSession::new(Arc::new(simulator), file.into(), cx));
    for _ in 0..500 {
        cx.run_until_parked();
        if session.read_with(cx, |session, _| *session.status() == EngineStatus::Ready) {
            break;
        }
        // The simulator is a real process, so the test clock cannot stand in.
        std::thread::sleep(Duration::from_millis(20));
    }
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
