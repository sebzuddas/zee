use std::{fs, path::PathBuf};

use serde_json::{Value, json};

use crate::{answer, document::Study};

struct Test {
    folder: tempfile::TempDir,
    name: &'static str,
    study: Option<Box<dyn Study>>,
}

impl Test {
    fn new(name: &'static str, text: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join(name), text).unwrap();
        let mut this = Self {
            folder,
            name,
            study: None,
        };
        this.open();
        this
    }

    fn open(&mut self) -> Value {
        let recovery = self.folder.path().join("copies");
        let open = json!({ "path": self.file(), "recovery": recovery });
        answer(&mut self.study, "open", open).unwrap()
    }

    fn file(&self) -> PathBuf {
        self.folder.path().join(self.name)
    }

    fn try_to(&mut self, method: &str, params: Value) -> Result<Value, String> {
        answer(&mut self.study, method, params)
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.try_to(method, params).unwrap()
    }

    fn value(&mut self, section: usize, name: &str) -> Value {
        let frame = self.ask("frame", json!({}));
        let values = frame["sections"][section]["values"].as_array().unwrap();
        let value = values.iter().find(|value| value["name"] == name);
        value
            .unwrap_or_else(|| panic!("there is no {name}"))
            .clone()
    }

    fn set(&mut self, section: usize, name: &str, text: &str) -> Result<Value, String> {
        let row = self.value(section, name)["row"].clone();
        self.try_to(
            "set_value",
            json!({ "part": section, "row": row, "text": text }),
        )
    }
}

#[test]
fn test_values_are_changed_undone_and_saved() {
    let mut test = Test::new("a.control", r#"{ "version": 1 }"#);
    assert_eq!(test.value(1, "Proportional")["text"], "20");
    test.set(1, "Proportional", "12.5").unwrap();
    assert!(test.set(1, "Derivative Filter", "0").is_err());
    assert!(test.set(1, "Proportional", "fast").is_err());
    assert_eq!(test.value(1, "Proportional")["text"], "12.5");
    let state = test.ask("state", json!({}));
    assert_eq!(
        (&state["undo"], &state["is_modified"]),
        (&json!(1), &json!(true))
    );

    let row = test.value(1, "Proportional")["row"].clone();
    test.ask("add_slider", json!({ "part": 1, "row": row }));
    for (step, position) in [0.2, 0.4, 0.6].into_iter().enumerate() {
        test.ask(
            "slide",
            json!({ "index": 0, "position": position, "is_first": step == 0 }),
        );
    }
    assert_eq!(test.ask("state", json!({}))["undo"], 3);
    assert_eq!(test.value(1, "Proportional")["text"], "15");
    test.ask("undo", json!({}));
    assert_eq!(test.value(1, "Proportional")["text"], "12.5");
    test.ask("redo", json!({}));

    // A slider whose value is hidden stays where it is.
    test.set(1, "Controller", "1").unwrap();
    assert_eq!(
        test.ask("frame", json!({}))["sliders"][0]["title"],
        "Not in use"
    );
    test.ask("tune", json!({ "style": "calm" }));
    test.ask("save", json!({}));
    assert_eq!(test.open()["is_modified"], false);
    assert_eq!(test.value(1, "Controller")["chosen"], 1);
}

#[test]
fn test_unsaved_work_outlives_the_process() {
    let mut test = Test::new("a.control", r#"{ "version": 1 }"#);
    test.set(3, "Wanted Value", "3").unwrap();
    test.study.as_mut().unwrap().keep_copy(true).unwrap();
    assert_eq!(test.open()["has_recovery"], true);
    assert!(test.set(3, "Wanted Value", "4").is_err());
    test.ask("recover", json!({ "is_on": true }));
    assert_eq!(test.value(3, "Wanted Value")["text"], "3");
    fs::write(
        test.file(),
        r#"{ "version": 1, "test": { "reference": 7.0 } }"#,
    )
    .unwrap();
    assert!(test.try_to("save", json!({})).is_err());
    test.ask("reopen", json!({ "is_on": true }));
    assert_eq!(test.value(3, "Wanted Value")["text"], "7");
    fs::write(test.file(), "{ \"version\": 2 }").unwrap();
    assert!(test.try_to("reopen", json!({ "is_on": true })).is_err());
}

fn has_no_problems(test: &mut Test) {
    let commands = test.ask("commands", json!({}));
    for command in commands.as_array().unwrap() {
        assert!(
            command["description"].as_str().unwrap().len() > 20,
            "{command}"
        );
    }
    assert!(test.ask("problems", json!({})).is_array());
}

#[test]
fn test_an_agent_designs_a_controller_by_names() {
    let mut test = Test::new("a.control", "{\"version\": 1}");
    has_no_problems(&mut test);
    let before = test.ask("read_study", json!({}));
    let limits = test.ask("read_study", json!({ "section": "controller" }));
    assert!(limits["sections"][0]["choices"].is_object(), "{limits}");
    let wrong = json!({ "values": [
        { "section": "Test", "name": "Disturbance", "value": 2 },
        { "section": "Test", "name": "Weather", "value": 2 },
    ] });
    assert!(test.try_to("set_values", wrong).is_err());
    assert_eq!(test.ask("read_study", json!({})), before);
    test.ask("tune", json!({ "style": "calm" }));
    let best = test.ask("find_best_controller", json!({}));
    assert!(best.get("chart").is_none());
    test.ask(
        "use_controller",
        json!({ "controller": best["controller"] }),
    );
    let code = test.ask("export", json!({ "id": "python", "name": "loop" }));
    assert!(code["files"][0]["text"].as_str().unwrap().len() > 100);
}

#[test]
fn test_an_agent_designs_a_wing_and_a_heat_sink_by_names() {
    let mut test = Test::new("a.wing", "{\"version\": 1}");
    has_no_problems(&mut test);
    let changed = test.ask(
        "set_values",
        json!({ "values": [{ "section": "Wind Tunnel", "name": "Angle", "value": 4 }] }),
    );
    assert!(changed.to_string().contains("\"Angle"), "{changed}");
    test.ask("compare", json!({ "name": "Before" }));
    let polar = test.ask("read_plot", json!({ "id": "lift", "rows": 5 }));
    assert_eq!(polar["csv"].as_str().unwrap().lines().count(), 6, "{polar}");
    assert!(
        test.try_to("read_plot", json!({ "id": "weather" }))
            .is_err()
    );
    test.ask("stop_comparing", json!({}));

    let mut test = Test::new("a.heat", "{\"version\": 1}");
    has_no_problems(&mut test);
    let read = test.ask("read_study", json!({}));
    assert!(read.to_string().contains("Junction"), "{read}");
    test.ask("tune", json!({ "style": "sink" }));

    let mut test = Test::new("a.propeller", "{\"version\": 1}");
    has_no_problems(&mut test);
    assert!(test.ask("read_study", json!({}))["plots"][0]["is_calculated"].is_boolean());
}
