use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Instant,
};

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    LIBRARY_VARIABLE, library,
    model::Engine,
    page::{self, Block, BlockKind},
    system::System,
};

const EXAMPLES_VARIABLE: &str = "ZEE_SYSML_EXAMPLES";

struct Session {
    system: System,
    folder: TempDir,
}

fn open_at(path: PathBuf, recovery: &Path) -> System {
    let library = library().unwrap_or_else(|error| panic!("{error} Set {LIBRARY_VARIABLE}."));
    System::open(path, recovery, &library).unwrap()
}

impl Session {
    fn new(text: &str) -> Self {
        let folder = TempDir::new().unwrap();
        let path = folder.path().join("bracket.sysml");
        fs::write(&path, text).unwrap();
        let system = open_at(path, &folder.path().join("recovery"));
        Self { system, folder }
    }

    fn open_again(self) -> Self {
        let system = open_at(self.path("bracket.sysml"), &self.path("recovery"));
        Self {
            system,
            folder: self.folder,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    fn try_ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.system.answer(method, params)
    }

    #[track_caller]
    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.try_ask(method, params).unwrap()
    }

    #[track_caller]
    fn refused(&mut self, method: &str, params: Value) -> String {
        self.try_ask(method, params).unwrap_err()
    }

    fn state(&mut self, name: &str) -> Value {
        self.ask("state", json!({}))[name].clone()
    }

    fn item(&mut self, key: &str) -> Value {
        let view = self.ask("view", json!({}));
        let items = view["items"].as_array().unwrap();
        items
            .iter()
            .find(|it| it["key"] == key)
            .cloned()
            .unwrap_or_default()
    }

    fn statement(&mut self, key: &str) -> String {
        self.item(key)["statement"]
            .as_str()
            .unwrap_or_default()
            .into()
    }

    fn blocks(&mut self, stage: &str) -> Vec<Value> {
        let document = self.ask("read_document", json!({ "stage": stage }));
        document["blocks"].as_array().unwrap().clone()
    }

    fn index_of(&mut self, stage: &str, key: &str) -> Option<usize> {
        self.blocks(stage).iter().position(|it| it["item"] == key)
    }

    fn assert_sound(&mut self) {
        assert_eq!(self.ask("problems", json!({})), json!([]));
    }
}

/// The steps that make the holder of a small board, from the need to the check.
fn bracket_steps() -> Vec<(&'static str, Value)> {
    vec![
        (
            "create_document",
            json!({ "stage": "concept_of_operations" }),
        ),
        (
            "add_item",
            json!({ "kind": "need", "statement": "The board stays in place without glue." }),
        ),
        ("create_document", json!({ "stage": "system_requirements" })),
        (
            "add_item",
            json!({
                "kind": "requirement",
                "statement": "Walls shall be at least 2 mm thick.",
                "parent": "N-1",
            }),
        ),
        (
            "add_item",
            json!({ "kind": "requirement", "statement": "The board shall come out by hand." }),
        ),
        (
            "link",
            json!({ "kind": "derive", "from": "N-1", "to": "R-2" }),
        ),
        ("add_item", json!({ "kind": "part", "title": "system" })),
        (
            "add_item",
            json!({ "kind": "part", "title": "bracket", "parent": "system" }),
        ),
        (
            "add_item",
            json!({ "kind": "part", "title": "board", "parent": "system" }),
        ),
        (
            "link",
            json!({ "kind": "connect", "from": "system.bracket", "to": "system.board" }),
        ),
        (
            "link",
            json!({ "kind": "satisfy", "from": "system.bracket", "to": "R-1" }),
        ),
        (
            "set_check",
            json!({ "key": "R-1", "method": "inspection", "criterion": "Measured with a caliper." }),
        ),
        ("set_check", json!({ "key": "R-1", "method": "test" })),
        (
            "set_statement",
            json!({ "key": "R-1", "statement": "Walls shall be at least 2.5 mm thick." }),
        ),
        (
            "set_title",
            json!({ "key": "R-1", "title": "Wall thickness" }),
        ),
        (
            "set_title",
            json!({ "key": "system.bracket", "title": "holder" }),
        ),
        (
            "unlink",
            json!({ "kind": "derive", "from": "N-1", "to": "R-2" }),
        ),
        ("delete_item", json!({ "key": "R-2" })),
    ]
}

#[test]
fn test_builds_a_system_and_undoes_every_step() {
    for start in [
        "",
        "// By hand.\npackage 'My bracket' {\n    // Stays.\n}\n",
    ] {
        let mut session = Session::new(start);
        let mut texts = Vec::new();
        for (method, params) in bracket_steps() {
            texts.push(session.ask("view", json!({})));
            session
                .try_ask(method, params.clone())
                .unwrap_or_else(|error| panic!("{method} {params}: {error}"));
            session.assert_sound();
        }
        let last = session.ask("view", json!({}));
        assert_eq!(
            session.statement("R-1"),
            "Walls shall be at least 2.5 mm thick."
        );
        assert_eq!(session.item("R-1")["title"], "Wall thickness");
        assert_eq!(session.item("V-1")["method"], "test");
        assert_eq!(session.item("R-2"), Value::Null);
        assert!(session.index_of("concept_of_operations", "N-1").is_some());
        assert!(session.index_of("system_requirements", "R-1").is_some());
        assert_eq!(session.index_of("system_requirements", "R-2"), None);
        let trace = session.ask("trace", json!({ "key": "N-1" }));
        let mut leads_to: Vec<_> = trace["leads_to"].as_array().unwrap().clone();
        leads_to.sort_by_key(|it| it.to_string());
        assert_eq!(leads_to, ["R-1", "V-1", "system.holder"]);
        let trace = session.ask("trace", json!({ "key": "V-1" }));
        assert_eq!(trace["comes_from"], json!(["R-1", "N-1"]));

        session.ask("save", json!({}));
        assert_eq!(session.state("is_modified"), false);
        let same = |mut it: Value| {
            it["revision"] = Value::Null;
            it
        };
        for text in texts.into_iter().rev() {
            session.ask("undo", json!({}));
            assert_eq!(same(session.ask("view", json!({}))), same(text));
        }
        assert_eq!(session.state("undo"), 0);
        session.ask("save", json!({}));
        assert_eq!(session.file("bracket.sysml"), start);
        assert_eq!(
            fs::read_dir(session.path("bracket.system"))
                .unwrap()
                .count(),
            0
        );

        while session.state("redo") != 0 {
            session.ask("redo", json!({}));
        }
        assert_eq!(same(session.ask("view", json!({}))), same(last.clone()));
        session.ask("save", json!({}));
        if !start.is_empty() {
            assert!(session.file("bracket.sysml").contains("// By hand."));
            assert!(session.file("bracket.sysml").contains("    // Stays."));
        }
        let mut session = session.open_again();
        assert_eq!(same(session.ask("view", json!({}))), same(last));
    }
}

#[test]
fn test_documents_and_the_model_change_each_other() {
    let mut session = Session::new("");
    let stage = "system_requirements";
    session.ask(
        "add_block",
        json!({ "stage": stage, "kind": "heading", "text": "Walls" }),
    );
    let sentence = "- The wall shall hold 5 N.";
    session.ask(
        "add_block",
        json!({ "stage": stage, "kind": "list", "text": sentence }),
    );
    let turned = json!({ "stage": stage, "index": 1, "kind": "requirement", "was": sentence });
    assert_eq!(
        session.ask("turn_into_item", turned),
        json!({ "key": "R-1" })
    );
    assert_eq!(session.statement("R-1"), "The wall shall hold 5 N.");
    assert_eq!(session.index_of(stage, "R-1"), Some(1));

    let edit = json!({ "stage": stage, "index": 1, "kind": "item", "text": "It shall hold 6 N." });
    session.ask("set_block", edit);
    assert_eq!(session.statement("R-1"), "It shall hold 6 N.");
    session.ask(
        "set_statement",
        json!({ "key": "R-1", "statement": "It shall hold 7 N." }),
    );
    assert_eq!(session.blocks(stage)[1]["text"], "It shall hold 7 N.");
    session.ask("undo", json!({}));
    assert_eq!(session.blocks(stage)[1]["text"], "It shall hold 6 N.");
    assert_eq!(session.statement("R-1"), "It shall hold 6 N.");

    // Added elsewhere, it is shown at the end.
    session.ask(
        "add_item",
        json!({ "kind": "requirement", "statement": "It shall be red." }),
    );
    assert_eq!(session.index_of(stage, "R-2"), Some(2));
    session.ask("undo", json!({}));
    session.ask(
        "add_block",
        json!({ "stage": stage, "kind": "paragraph", "text": "End." }),
    );
    session.ask(
        "add_item",
        json!({ "kind": "requirement", "statement": "It shall be red." }),
    );
    let blocks = session.blocks(stage);
    assert_eq!(blocks[3]["text"], page::NEW_ITEMS);
    assert_eq!(blocks[4]["item"], "R-2");
    session.ask("move_block", json!({ "stage": stage, "from": 4, "to": 0 }));
    assert_eq!(session.index_of(stage, "R-2"), Some(0));

    // Without its block, a requirement is still in the model.
    session.ask("remove_block", json!({ "stage": stage, "index": 0 }));
    assert_eq!(session.statement("R-2"), "It shall be red.");
    let late = json!({ "stage": stage, "index": 0, "was": "Doors", "kind": "heading", "text": "" });
    assert!(session.refused("set_block", late).contains("changed since"));
    session.assert_sound();
}

#[test]
fn test_an_empty_document_starts_with_what_is_known() {
    let mut session = Session::new("");
    let need = json!({ "kind": "need", "statement": "It holds.", "block": 0 });
    session.ask("add_item", need);
    let blocks = session.blocks("concept_of_operations");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["item"], "N-1");

    let stage = "system_requirements";
    for statement in ["It shall be red.", "It shall be light."] {
        let add = json!({ "kind": "requirement", "statement": statement });
        session.ask("add_item", add);
    }
    let text = json!({ "stage": stage, "index": 0, "kind": "paragraph", "text": "Start." });
    session.ask("add_block", text);
    let blocks = session.blocks(stage);
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0]["text"], "Start.");
    assert_eq!(blocks[2]["item"], "R-2");
    session.ask("undo", json!({}));

    let third = json!({ "kind": "requirement", "statement": "It shall be flat.", "block": 0 });
    session.ask("add_item", third);
    let blocks = session.blocks(stage);
    let items: Vec<_> = blocks.iter().map(|it| it["item"].clone()).collect();
    assert_eq!(items, ["R-3", "R-1", "R-2"]);
    session.assert_sound();
}

#[test]
fn test_diagrams_keep_what_a_person_moved() {
    let mut session = Session::new("");
    session.ask("add_item", json!({ "kind": "part", "title": "case" }));
    let lid = json!({ "kind": "part", "title": "lid", "parent": "case" });
    session.ask("add_item", lid);
    let block = json!({
        "stage": "system_architecture", "kind": "diagram", "text": "structure case",
    });
    session.ask("add_block", block);
    let to = json!({ "kind": "structure", "of": "case", "key": "case.lid", "to": [40.2, 60] });
    session.ask("move_box", to);
    let diagrams = |session: &mut Session| session.ask("view", json!({}))["diagrams"].clone();
    let moved = |of: &str, key: &str| {
        let boxes = json!({ key: [40.0, 60.0] });
        json!([{ "kind": "structure", "of": of, "boxes": boxes }])
    };
    assert_eq!(diagrams(&mut session), moved("case", "case.lid"));

    // Another name of the part is another name in its diagrams.
    session.ask("set_title", json!({ "key": "case", "title": "box" }));
    assert_eq!(diagrams(&mut session), moved("box", "box.lid"));
    let blocks = session.blocks("system_architecture");
    let is_renamed = |it: &Value| it["text"] == "structure box";
    assert!(blocks.iter().any(is_renamed), "{blocks:?}");
    session.ask("arrange", json!({ "kind": "structure", "of": "box" }));
    assert_eq!(diagrams(&mut session), json!([]));
    session.ask("undo", json!({}));
    assert_eq!(diagrams(&mut session), moved("box", "box.lid"));
    let nowhere = json!({ "kind": "trace", "key": "R-9", "to": [0, 0] });
    assert!(session.refused("move_box", nowhere).contains("R-9"));
    session.assert_sound();
}

#[test]
fn test_names_are_not_used_again() {
    let mut session = Session::new("");
    let add = json!({ "kind": "requirement", "statement": "It shall work." });
    session.ask("add_item", add.clone());
    session.ask("add_item", add.clone());
    session.ask("delete_item", json!({ "key": "R-2" }));
    session.ask("save", json!({}));
    let mut session = session.open_again();
    assert_eq!(session.ask("add_item", add), json!({ "key": "R-3" }));
}

#[test]
fn test_deleting_names_what_is_lost() {
    let mut session = Session::new("");
    for (method, params) in bracket_steps().into_iter().take(12) {
        session.ask(method, params);
    }
    let refusal = session.refused("delete_item", json!({ "key": "R-1" }));
    for lost in ["N-1", "system.bracket", "V-1"] {
        assert!(refusal.contains(lost), "{refusal}");
    }
    session.ask("delete_item", json!({ "key": "R-1", "with_links": true }));
    session.assert_sound();
    assert_eq!(session.item("R-1"), Value::Null);
    assert_eq!(session.item("system.bracket")["key"], "system.bracket");
}

#[test]
fn test_wrong_changes_are_refused_whole() {
    let mut session = Session::new("");
    for (method, params) in bracket_steps().into_iter().take(11) {
        session.ask(method, params);
    }
    let before = session.ask("view", json!({}));
    for (method, params) in [
        ("add_item", json!({ "kind": "need", "statement": " " })),
        (
            "add_item",
            json!({ "kind": "need", "statement": "Ends */ early." }),
        ),
        (
            "add_item",
            json!({ "kind": "need", "statement": "A", "stage": "system_requirements" }),
        ),
        (
            "add_item",
            json!({ "kind": "requirement", "statement": "A", "parent": "N-9" }),
        ),
        (
            "add_item",
            json!({ "kind": "part", "title": "board", "parent": "system" }),
        ),
        ("set_statement", json!({ "key": "R-9", "statement": "A" })),
        (
            "link",
            json!({ "kind": "derive", "from": "R-1", "to": "N-1" }),
        ),
        (
            "link",
            json!({ "kind": "derive", "from": "N-1", "to": "R-1" }),
        ),
        (
            "link",
            json!({ "kind": "satisfy", "from": "N-1", "to": "R-1" }),
        ),
        (
            "set_title",
            json!({ "key": "system.bracket", "title": "board" }),
        ),
        (
            "unlink",
            json!({ "kind": "satisfy", "from": "system.board", "to": "R-1" }),
        ),
    ] {
        session.refused(method, params);
        assert_eq!(session.ask("view", json!({})), before);
    }
}

#[test]
fn test_shows_copies_that_were_changed_elsewhere() {
    let mut session = Session::new("");
    for (method, params) in bracket_steps().into_iter().take(5) {
        session.ask(method, params);
    }
    session.ask("save", json!({}));
    let page = "bracket.system/system-requirements.md";
    let text = session.file(page);
    assert!(text.contains("**R-1** Walls shall be at least 2 mm thick. <!-- zee:item R-1 -->"));
    fs::write(session.path(page), text.replace("2 mm", "3 mm")).unwrap();
    assert_eq!(session.state("is_changed_on_disk"), true);
    session.ask("undo", json!({}));
    assert!(
        session
            .refused("save", json!({}))
            .contains("changed by something else")
    );
    session.ask("reopen", json!({ "is_on": true }));

    let conflicts = session.ask("view", json!({}))["conflicts"].clone();
    let index = conflicts[0]["index"].clone();
    assert_eq!(conflicts[0]["key"], "R-1");
    assert_eq!(
        conflicts[0]["document"],
        "Walls shall be at least 3 mm thick."
    );
    assert_eq!(conflicts[0]["model"], "Walls shall be at least 2 mm thick.");
    for (take_document, wall) in [(false, "2 mm"), (true, "3 mm")] {
        let stage = "system_requirements";
        let resolve = json!({ "stage": stage, "index": index, "take_document": take_document });
        session.ask("resolve_copy", resolve);
        assert!(session.statement("R-1").contains(wall));
        session.assert_sound();
        session.ask("undo", json!({}));
    }
}

const NOTES: &str = "# Bracket

## Requirements

- R-1: The board is held without glue.
- R-2: Walls are at least 2 mm thick.

It is printed. The holder shall survive a drop of 1 m.
";

#[test]
fn test_proposes_the_requirements_of_a_text() {
    let mut session = Session::new("");
    let import = json!({ "stage": "system_requirements", "text": NOTES });
    let count = session.ask("import_document", import)["proposed"].clone();
    assert_eq!(count, 3);
    let view = session.ask("view", json!({}));
    assert_eq!(view["items"], json!([]));
    let proposals = view["proposals"].as_array().unwrap().clone();
    let names: Vec<_> = proposals
        .iter()
        .map(|it| it["arguments"]["key"].clone())
        .collect();
    assert_eq!(names, ["R-1", "R-2", "R-3"]);
    session.ask("save", json!({}));
    let mut session = session.open_again();
    assert_eq!(
        session.ask("view", json!({}))["proposals"],
        json!(proposals)
    );

    session.ask("accept", json!({ "ids": [1, 2, 3] }));
    session.assert_sound();
    assert_eq!(session.statement("R-2"), "Walls are at least 2 mm thick.");
    assert_eq!(
        session.statement("R-3"),
        "The holder shall survive a drop of 1 m."
    );
    assert_eq!(session.ask("view", json!({}))["proposals"], json!([]));
    assert_eq!(session.state("undo"), 1);
    session.ask("undo", json!({}));
    session.ask("reject", json!({ "ids": [2] }));
    let left = session.ask("view", json!({}))["proposals"].clone();
    assert_eq!(left.as_array().unwrap().len(), 2);
}

#[test]
fn test_agents_only_propose() {
    let mut session = Session::new("");
    let offered = session.ask("commands", json!({}));
    let offered = offered.as_array().unwrap().iter();
    let offered: Vec<_> = offered.map(|it| it["name"].as_str().unwrap()).collect();
    for command in [
        "add_item",
        "set_statement",
        "accept",
        "import_document",
        "set_block",
    ] {
        assert!(!offered.contains(&command), "{command}");
    }
    let changes = json!([
        { "command": "add_item", "arguments": { "kind": "need", "statement": "It is quiet." } },
        {
            "command": "add_item",
            "arguments": {
                "kind": "requirement", "statement": "It shall be below 30 dB.", "parent": "N-1",
            },
        },
        { "command": "set_check", "arguments": { "key": "R-1", "method": "test" } },
    ]);
    let answer = session.ask("propose", json!({ "by": "Codex", "changes": changes }));
    assert_eq!(answer["names"], json!(["N-1", "R-1", null]));
    assert_eq!(session.item("N-1"), Value::Null);
    session.ask("accept", json!({ "ids": [1, 2, 3] }));
    assert_eq!(session.item("V-1")["method"], "test");
    session.assert_sound();

    let change = json!([{
        "command": "set_statement", "arguments": { "key": "R-1", "statement": "Below 20 dB." },
    }]);
    session.ask("propose", json!({ "changes": change }));
    session.ask(
        "set_statement",
        json!({ "key": "R-1", "statement": "Below 25 dB." }),
    );
    assert!(
        session
            .refused("accept", json!({ "ids": [1] }))
            .contains("has changed")
    );
    let stage = "system_requirements";
    session.ask("create_document", json!({ "stage": stage }));
    let index = session.index_of(stage, "R-1").unwrap();
    let write = json!({
        "stage": stage, "index": index, "replaces": "Below 25 dB.", "text": "Loud.",
    });
    assert!(session.refused("write_block", write).contains("proposed"));
}

#[test]
fn test_unsaved_work_outlives_a_crash() {
    let mut session = Session::new("");
    session.ask(
        "add_item",
        json!({ "kind": "need", "statement": "It is light." }),
    );
    session.system.keep_copy(true).unwrap();
    let mut session = session.open_again();
    assert_eq!(session.state("has_recovery"), true);
    session.refused(
        "create_document",
        json!({ "stage": "concept_of_operations" }),
    );
    session.ask("recover", json!({ "is_on": true }));
    assert_eq!(session.statement("N-1"), "It is light.");
    assert_eq!(session.state("is_modified"), true);
    session.ask("save", json!({}));
    let mut session = session.open_again();
    assert_eq!(session.state("has_recovery"), false);
    assert_eq!(session.statement("N-1"), "It is light.");
}

#[test]
fn test_blocks_keep_the_rest_of_a_document() {
    let text = "Title\n\n# One\ntext\nmore\n\n* a\n* b\n\n```\n# no heading\n\nx\n```\n\n\n| a | b |\n|---|---|\n";
    let kinds: Vec<_> = page::blocks(text).into_iter().map(|it| it.kind).collect();
    let paragraph = BlockKind::Paragraph;
    let (heading, list, code) = (BlockKind::Heading, BlockKind::List, BlockKind::Code);
    assert_eq!(
        kinds,
        [paragraph, heading, paragraph, list, code, paragraph]
    );
    let block = Block::new(paragraph, None, "New.");
    for index in 0..=kinds.len() {
        let with = page::inserted(text, Some(index), &block);
        let blocks = page::blocks(&with);
        assert_eq!(blocks.len(), kinds.len() + 1, "{with}");
        assert_eq!(blocks[index].text, "New.");
        assert!(with.contains("```\n# no heading\n\nx\n```"));
    }
}

#[test]
fn test_packages_follow_the_order_of_the_v() {
    let add = |kind: &str, stage: &str, title: &str| {
        let statement = "It is good.";
        json!({ "kind": kind, "statement": statement, "stage": stage, "title": title })
    };
    let need = add("need", "concept_of_operations", "A");
    let requirement = add("requirement", "system_requirements", "B");
    let detail = add("requirement", "detailed_design", "C");
    let part = add("part", "system_architecture", "D");
    for start in ["", "package P;", "package P { }", "package P {\n}"] {
        for order in [
            [&detail, &part, &requirement, &need],
            [&need, &part, &detail, &requirement],
        ] {
            for is_whole in [true, false] {
                let mut session = Session::new(start);
                if is_whole {
                    let changes = order.map(|it| json!({ "command": "add_item", "arguments": it }));
                    session.ask("propose", json!({ "changes": changes }));
                    session.ask("accept", json!({ "ids": [1, 2, 3, 4] }));
                } else {
                    for add in order {
                        session.ask("add_item", add.clone());
                    }
                }
                session.assert_sound();
                session.ask("save", json!({}));
                let text = session.file("bracket.sysml");
                let names = ["Concept", "SystemReq", "SystemArch", "Detailed"];
                let places = names.map(|it| text.find(&format!("    package {it}")));
                assert!(places[0].is_some() && places.is_sorted(), "{text}");
            }
        }
    }
}

/// An edit has to feel immediate. The library is read while the person thinks.
#[test]
#[ignore = "measures time"]
fn test_speed() {
    let mut session = Session::new("");
    for (method, params) in bracket_steps() {
        session.ask(method, params);
    }
    for count in [0, 1000] {
        let changes: Vec<_> = (0..count)
            .map(|index| {
                let statement = format!("It shall do thing {index}.");
                let arguments = json!({
                    "kind": "requirement", "statement": statement, "parent": "N-1",
                });
                json!({ "command": "add_item", "arguments": arguments })
            })
            .collect();
        if count > 0 {
            session.ask("propose", json!({ "changes": changes }));
            let start = Instant::now();
            session.ask("accept", json!({ "ids": (1..=count).collect::<Vec<_>>() }));
            println!("accepting {count}: {:?}", start.elapsed());
        }
        for pause in [600, 0] {
            std::thread::sleep(std::time::Duration::from_millis(pause));
            let start = Instant::now();
            let statement = format!("Pause {pause}.");
            session.ask(
                "set_statement",
                json!({ "key": "R-1", "statement": statement }),
            );
            println!("{count} more, after {pause} ms: {:?}", start.elapsed());
        }
        let start = Instant::now();
        session.ask("view", json!({}));
        println!("{count} more, view: {:?}", start.elapsed());
    }
}

fn sysml_files(folder: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sysml_files(&path, files);
        } else if path.extension().is_some_and(|it| it == "sysml") {
            files.push(path);
        }
    }
}

/// Uses the official examples, which are too large to keep here.
#[test]
fn test_edits_of_the_official_examples_change_nothing_else() {
    let Some(folder) = env::var_os(EXAMPLES_VARIABLE) else {
        eprintln!("skipped: {EXAMPLES_VARIABLE} is not set");
        return;
    };
    let mut files = Vec::new();
    sysml_files(Path::new(&folder), &mut files);
    files.sort();
    // Each thread has an engine that reads on another one.
    let share = files.len().div_ceil(4);
    let results: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = files
            .chunks(share)
            .map(|files| scope.spawn(|| edit_examples(files)))
            .collect();
        threads.into_iter().map(|it| it.join().unwrap()).collect()
    });
    let edits: usize = results.iter().map(|(edits, _)| edits).sum();
    let refused: Vec<_> = results
        .into_iter()
        .flat_map(|(_, refused)| refused)
        .collect();
    println!(
        "{} files, {edits} edits, {} refused",
        files.len(),
        refused.len()
    );
    for refusal in &refused {
        println!("{refusal}");
    }
    assert!(edits > 20 && refused.is_empty());
}

/// The number of edits that worked, and why others did not.
fn edit_examples(files: &[PathBuf]) -> (usize, Vec<String>) {
    let engine = Engine::start(&library().unwrap()).unwrap();
    let (mut edits, mut refused) = (0, Vec::new());
    for path in files {
        let text = fs::read_to_string(path).unwrap();
        let tree = sysml_syntax::parse(&text);
        assert_eq!(tree.syntax().to_string(), text, "{}", path.display());
        // Files that use others on their own have names that lead nowhere.
        let model = engine.read(&text).unwrap();
        if !model.errors.is_empty() || model.items.is_empty() {
            continue;
        }
        let mut session = Session::new(&text);
        let add = json!({ "kind": "requirement", "statement": "It shall be added." });
        let added = session.try_ask("add_item", add);
        let added = added.map(|it| it["key"].clone());
        let first = model.items.iter().find(|it| it.kind.is_requirement());
        let changed = first.map(|it| {
            let set = json!({ "key": it.key, "statement": "It shall be changed." });
            session.try_ask("set_statement", set)
        });
        for result in [
            added.map(|_| ()),
            changed.map_or(Ok(()), |it| it.map(|_| ())),
        ] {
            match result {
                Ok(()) => edits += 1,
                Err(error) => refused.push(format!("{}: {error}", path.display())),
            }
        }
        while session.state("undo") != 0 {
            session.ask("undo", json!({}));
        }
        session.ask("save", json!({}));
        assert_eq!(session.file("bracket.sysml"), text);
    }
    (edits, refused)
}

#[test]
fn test_a_result_counts_until_something_changes() {
    let mut session = Session::new("");
    for (method, params) in bracket_steps() {
        session.ask(method, params);
    }
    fs::write(session.path("bracket.sc"), "thick").unwrap();
    let evidence = |session: &mut Session| session.ask("view", json!({}))["evidence"].clone();
    let link = json!({
        "item": "R-1",
        "file": session.path("bracket.sc"),
        "name": "Edge 3",
        "reference": "{}",
        "measure": {
            "label": "Length",
            "command": "inspect.measure",
            "arguments": { "edge": 3, "body": null },
            "value": "/length",
        },
    });
    session.ask("link_design", link.clone());
    let limits = json!({ "item": "R-1", "file": "bracket.sc", "name": "Edge 3", "at_least": 2 });
    session.ask("set_limits", limits.clone());
    let mut wrong = limits.clone();
    wrong["at_least"] = "thick".into();
    let refused = session.refused("set_limits", wrong);
    assert!(refused.contains("A limit has to be a number."), "{refused}");
    let linked = evidence(&mut session)["designs"][0].clone();
    assert_eq!(linked["file"], "bracket.sc");
    assert_eq!(linked["measure"]["at_least"], 2.0);
    assert_eq!(linked["measure"]["arguments"], json!({ "edge": 3 }));

    let by = json!({ "item": "R-1", "passed": true, "by": "Ada", "at": "2026-12-31 10:00" });
    session.ask("record_result", by.clone());
    let changes = |session: &mut Session| evidence(session)["results"][0]["changes"].clone();
    assert_eq!(changes(&mut session), json!([]));
    fs::write(session.path("bracket.sc"), "thinner").unwrap();
    assert_eq!(changes(&mut session), json!(["bracket.sc"]));
    session.ask("record_result", by.clone());
    let statement = json!({ "key": "R-1", "statement": "Walls shall be thick." });
    session.ask("set_statement", statement);
    assert_eq!(changes(&mut session), json!(["the requirement"]));
    session.ask("undo", json!({}));
    assert_eq!(changes(&mut session), json!([]));
    session.ask("undo", json!({}));
    assert_eq!(changes(&mut session), json!(["bracket.sc"]));
    session.ask("redo", json!({}));

    session.ask("save", json!({}));
    let mut session = session.open_again();
    assert_eq!(changes(&mut session), json!([]));
    let refused = session.refused("delete_item", json!({ "key": "R-1" }));
    assert!(refused.contains("Edge 3 in bracket.sc"), "{refused}");
    session.ask("delete_item", json!({ "key": "R-1", "with_links": true }));
    assert_eq!(evidence(&mut session)["designs"], json!([]));
    assert_eq!(evidence(&mut session)["results"], json!([]));

    session.ask("undo", json!({}));
    let name = json!({ "item": "R-1", "file": "bracket.sc", "name": "Edge 3" });
    session.ask("unlink_design", name);
    assert_eq!(changes(&mut session), json!(["how it is checked"]));
    let mut gone = link;
    gone["file"] = "gone.sc".into();
    assert_eq!(
        session.refused("link_design", gone),
        "There is no file gone.sc."
    );
}

#[test]
fn test_a_validated_stage_needs_another_look_after_a_change() {
    let mut session = Session::new("");
    let by = |stage: &str| json!({ "stage": stage, "by": "Ada", "at": "2026-12-31 10:00" });
    let refused = session.refused("validate", by("concept_of_operations"));
    assert!(refused.contains("nothing to validate"), "{refused}");
    for (method, params) in bracket_steps() {
        session.ask(method, params);
    }
    let changes = |session: &mut Session, index: usize| {
        let view = session.ask("view", json!({}));
        view["evidence"]["validations"][index]["changes"].clone()
    };
    session.ask("validate", by("concept_of_operations"));
    session.ask("validate", by("system_requirements"));
    assert_eq!(changes(&mut session, 0), json!([]));
    assert_eq!(changes(&mut session, 1), json!([]));

    let statement = json!({ "key": "R-1", "statement": "Walls shall be 3 mm thick." });
    session.ask("set_statement", statement);
    assert_eq!(changes(&mut session, 0), json!([]));
    assert_eq!(changes(&mut session, 1), json!(["R-1"]));
    session.ask("undo", json!({}));

    // A need is what the requirements come from.
    let statement = json!({ "key": "N-1", "statement": "The board can be glued." });
    session.ask("set_statement", statement);
    assert_eq!(changes(&mut session, 0), json!(["N-1"]));
    assert_eq!(changes(&mut session, 1), json!(["N-1"]));
    session.ask("undo", json!({}));

    let text = json!({ "stage": "concept_of_operations", "kind": "paragraph", "text": "Indoors." });
    session.ask("add_block", text);
    session.ask(
        "add_item",
        json!({ "kind": "need", "statement": "It is quiet." }),
    );
    assert_eq!(changes(&mut session, 0), json!(["the text", "N-2 is new"]));
    session.ask("validate", by("concept_of_operations"));
    let validations = |session: &mut Session| {
        let view = session.ask("view", json!({}));
        view["evidence"]["validations"].as_array().unwrap().len()
    };
    assert_eq!(validations(&mut session), 2);
    session.ask(
        "withdraw_validation",
        json!({ "stage": "concept_of_operations" }),
    );
    assert_eq!(validations(&mut session), 1);
}

#[test]
fn test_agents_cannot_decide() {
    let mut session = Session::new("");
    let commands = session.ask("commands", json!({}));
    let names = commands
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["name"].as_str().unwrap());
    let names: Vec<_> = names.collect();
    for name in [
        "accept",
        "reject",
        "validate",
        "record_result",
        "link_design",
        "set_limits",
    ] {
        assert!(!names.contains(&name), "{name}");
    }
    for (method, params) in bracket_steps() {
        session.ask(method, params);
    }
    fs::write(session.path("bracket.sc"), "").unwrap();
    let link = json!({ "item": "R-1", "file": "bracket.sc", "name": "The wall" });
    let change = |command: &str| json!({ "changes": [{ "command": command, "arguments": link }] });
    session.refused("propose", change("validate"));
    session.ask("propose", change("link_design"));
    let view = session.ask("view", json!({}));
    assert_eq!(view["evidence"]["designs"], json!([]));
    session.ask("accept", json!({ "ids": [view["proposals"][0]["id"]] }));
    let view = session.ask("view", json!({}));
    assert_eq!(view["evidence"]["designs"][0]["name"], "The wall");
}

/// A controller with a board and a bracket in it, and what each has to do.
fn controller() -> Session {
    let mut session = Session::new("");
    let steps = [
        (
            "create_document",
            json!({ "stage": "concept_of_operations" }),
        ),
        ("create_document", json!({ "stage": "system_requirements" })),
        (
            "add_item",
            json!({ "kind": "need", "statement": "The board stays in place." }),
        ),
        (
            "add_item",
            json!({ "kind": "requirement", "statement": "It runs from 24 V.", "parent": "N-1" }),
        ),
        ("add_item", json!({ "kind": "part", "title": "Case" })),
        (
            "add_item",
            json!({ "kind": "part", "title": "Front rail", "parent": "Case" }),
        ),
        ("add_item", json!({ "kind": "part", "title": "Main board" })),
        (
            "add_item",
            json!({ "kind": "port", "title": "edge", "parent": "Main board" }),
        ),
        (
            "add_item",
            json!({ "kind": "port", "title": "slot", "parent": "Case.Front rail" }),
        ),
        (
            "add_interface",
            json!({ "from": "Main board.edge", "to": "Case.Front rail.slot" }),
        ),
        (
            "add_item",
            json!({
                "kind": "requirement", "statement": "Walls shall be 2 mm thick.",
                "parent": "R-1", "about": "Case.Front rail",
            }),
        ),
        (
            "add_item",
            json!({
                "kind": "requirement", "statement": "The case shall hold the board.",
                "parent": "R-1", "about": "Case",
            }),
        ),
        (
            "add_item",
            json!({
                "kind": "requirement", "statement": "The board shall slide in by hand.",
                "parent": "R-1", "about": "Main board to Front rail",
            }),
        ),
    ];
    for (method, params) in steps {
        let done = session.try_ask(method, params.clone());
        done.unwrap_or_else(|error| panic!("{method} {params}: {error}"));
        session.assert_sound();
    }
    session
}

#[test]
fn test_checks_are_beside_the_level_that_they_check() {
    let mut session = controller();
    for key in ["N-1", "R-1", "R-2", "R-3", "R-4"] {
        session.ask("set_check", json!({ "key": key, "method": "test" }));
    }
    let places = [
        ("V-1", "validation"),
        ("V-2", "system_verification"),
        ("V-3", "component_tests"),
        ("V-4", "integration"),
        ("V-5", "integration"),
    ];
    for (key, stage) in places {
        assert_eq!(session.item(key)["stage"], stage, "{key}");
    }
    let trace = session.ask("trace", json!({ "key": "V-3" }));
    assert_eq!(trace["comes_from"], json!(["R-2", "R-1", "N-1"]));
    let view = session.ask("view", json!({}));
    let links = view["links"].as_array().unwrap().iter();
    let interfaces: Vec<_> = links.filter(|it| it["kind"] == "connect").collect();
    assert_eq!(
        interfaces,
        [&json!({
            "kind": "connect", "from": "Main board.edge", "to": "Case.Front rail.slot",
            "interface": "Main board to Front rail",
        })]
    );

    session.ask(
        "add_item",
        json!({ "kind": "part", "title": "lip", "parent": "Case.Front rail" }),
    );
    assert_eq!(session.item("V-3")["stage"], "integration");
    session.ask("undo", json!({}));
    session.ask("set_about", json!({ "key": "R-2", "about": null }));
    assert_eq!(session.item("V-3")["stage"], "system_verification");
    session.ask("undo", json!({}));

    session.ask("create_document", json!({ "stage": "component_tests" }));
    let last = session.blocks("component_tests").pop().unwrap();
    assert_eq!(last["kind"], "table");
    let refused = session.refused(
        "add_item",
        json!({ "kind": "requirement", "statement": "It shall fit.", "stage": "integration" }),
    );
    assert!(refused.contains("Nothing else belongs there"), "{refused}");

    session.ask("save", json!({}));
    if let Some(folder) = env::var_os("ZEE_SYSTEMS_KEEP") {
        fs::copy(
            session.path("bracket.sysml"),
            Path::new(&folder).join("controller.sysml"),
        )
        .unwrap();
    }
    let before = session.ask("view", json!({}));
    let mut session = session.open_again();
    assert_eq!(session.ask("view", json!({}))["items"], before["items"]);
}

#[test]
fn test_parts_keep_their_requirements_and_ports_when_renamed_or_deleted() {
    let mut session = controller();
    session.ask(
        "link",
        json!({ "kind": "satisfy", "from": "Main board to Front rail", "to": "R-4" }),
    );
    session.ask("set_title", json!({ "key": "Case", "title": "Housing" }));
    assert_eq!(session.item("R-2")["about"], "Housing.Front rail");
    assert_eq!(session.item("R-3")["about"], "Housing");
    assert_eq!(
        session.item("Housing.Front rail.slot")["parent"],
        "Housing.Front rail"
    );
    let heads = |session: &mut Session| -> Vec<_> {
        let blocks = session.blocks("system_requirements").into_iter();
        let blocks = blocks.filter(|it| it["part"] != Value::Null);
        blocks
            .map(|it| (it["part"].clone(), it["text"].clone()))
            .collect()
    };
    assert!(heads(&mut session).contains(&(json!("Housing"), json!("Housing"))));
    session.ask(
        "set_title",
        json!({ "key": "Main board to Front rail", "title": "Rail fit" }),
    );
    assert_eq!(session.item("R-4")["about"], "Rail fit");
    session.assert_sound();

    let refused = session.refused("delete_item", json!({ "key": "Main board" }));
    assert!(refused.contains("Rail fit"), "{refused}");
    let refused = session.refused("delete_item", json!({ "key": "Housing" }));
    assert!(refused.contains("R-3 and Housing"), "{refused}");
    session.ask(
        "delete_item",
        json!({ "key": "Housing", "with_links": true }),
    );
    session.assert_sound();
    for key in ["R-2", "R-3", "R-4"] {
        assert_eq!(session.item(key)["about"], Value::Null, "{key}");
        assert!(session.index_of("system_requirements", key).is_some());
    }
    assert_eq!(session.item("Rail fit"), Value::Null);
    assert_eq!(heads(&mut session), []);
    session.ask("undo", json!({}));
    assert_eq!(session.item("R-3")["about"], "Housing");
}

#[test]
fn test_a_heading_says_what_requirements_are_about() {
    let mut session = controller();
    let stage = "system_requirements";
    let over = |session: &mut Session, key: &str| {
        let index = session.index_of(stage, key).unwrap();
        let blocks = session.blocks(stage);
        let mut above = blocks[..index].iter().rev();
        above.find(|it| it["kind"] == "heading").unwrap()["part"].clone()
    };
    assert_eq!(over(&mut session, "R-1"), Value::Null);
    assert_eq!(over(&mut session, "R-3"), "Case");
    session.ask(
        "add_item",
        json!({ "kind": "requirement", "statement": "It is for everything." }),
    );
    assert_eq!(over(&mut session, "R-5"), Value::Null);

    let index = session.index_of(stage, "R-3").unwrap();
    session.ask(
        "add_item",
        json!({ "kind": "requirement", "statement": "It is blue.", "block": index }),
    );
    assert_eq!(session.item("R-6")["about"], "Case");

    let (from, to) = (session.index_of(stage, "R-5").unwrap(), index);
    let before = session.ask("view", json!({}));
    let asked = session.ask(
        "move_block",
        json!({ "stage": stage, "from": from, "to": to }),
    );
    assert_eq!(asked["asks"], "R-5 would then be about Case.");
    assert_eq!(session.ask("view", json!({})), before);
    session.ask(
        "move_block",
        json!({ "stage": stage, "from": from, "to": to, "with_about": true }),
    );
    assert_eq!(session.item("R-5")["about"], "Case");
    assert_eq!(over(&mut session, "R-5"), "Case");

    session.ask("set_about", json!({ "key": "R-5", "about": "Main board" }));
    assert_eq!(over(&mut session, "R-5"), "Main board");
    session.ask("set_about", json!({ "key": "R-5" }));
    assert_eq!(over(&mut session, "R-5"), Value::Null);

    let blocks = session.blocks(stage);
    let heading = blocks.iter().position(|it| it["part"] == "Case").unwrap();
    session.ask(
        "move_block",
        json!({ "stage": stage, "from": heading, "to": 0 }),
    );
    assert_eq!(over(&mut session, "R-3"), "Case");
    assert_eq!(over(&mut session, "R-6"), "Case");
    let refused = session.refused(
        "add_block",
        json!({ "stage": stage, "kind": "heading", "part": "Case" }),
    );
    assert!(refused.contains("already"), "{refused}");
    session.assert_sound();
}

#[test]
fn test_hints_at_what_is_missing() {
    let mut session = controller();
    let gaps = |session: &mut Session| {
        let gaps = session.ask("read_model", json!({}))["gaps"].clone();
        let gaps = gaps.as_array().unwrap().clone().into_iter();
        let gaps = gaps.map(|it| format!("{} {}", it["key"], it["kind"]).replace('"', ""));
        gaps.collect::<Vec<_>>()
    };
    // A requirement about how the board fits in the case asks for both of them.
    let unfulfilled = ["R-2 unfulfilled", "R-3 unfulfilled", "R-4 unfulfilled"];
    assert_eq!(gaps(&mut session), unfulfilled);
    session.ask("add_item", json!({ "kind": "part", "title": "Display" }));
    assert_eq!(
        gaps(&mut session),
        [&unfulfilled[..], &["Display unasked"]].concat()
    );
    session.ask("delete_item", json!({ "key": "Display" }));
    session.ask(
        "link",
        json!({ "kind": "satisfy", "from": "Main board", "to": "R-4" }),
    );
    session.ask(
        "add_item",
        json!({ "kind": "requirement", "statement": "It is blue." }),
    );
    assert_eq!(
        gaps(&mut session),
        [
            "R-2 unfulfilled",
            "R-3 unfulfilled",
            "R-5 no_source",
            "R-5 unfulfilled"
        ]
    );
}

#[test]
fn test_agents_can_propose_levels_and_interfaces() {
    let mut session = Session::new("");
    let changes = json!([
        { "command": "add_item", "arguments": { "kind": "part", "title": "Case" } },
        { "command": "add_item", "arguments": { "kind": "part", "title": "Board" } },
        { "command": "add_item", "arguments": { "kind": "port", "title": "rail", "parent": "Case" } },
        { "command": "add_item", "arguments": { "kind": "port", "title": "edge", "parent": "Board" } },
        { "command": "add_interface", "arguments": { "from": "Board.edge", "to": "Case.rail" } },
        { "command": "add_item", "arguments": {
            "kind": "requirement", "statement": "The board shall slide in.", "about": "Board to Case",
        } },
        { "command": "set_about", "arguments": { "key": "R-1", "about": "Case" } },
    ]);
    let proposed = session.ask("propose", json!({ "by": "Codex", "changes": changes }));
    assert_eq!(proposed["names"][4], "Board to Case");
    session.ask("accept", json!({ "ids": [1, 2, 3, 4, 5, 6, 7] }));
    assert_eq!(session.item("R-1")["about"], "Case");
    session.assert_sound();
}

#[test]
fn test_validations_from_before_levels_stay_valid() {
    let mut session = Session::new("");
    let need = json!({ "kind": "need", "statement": "test need 1" });
    session.ask("add_item", need);
    let now = json!({ "stage": "concept_of_operations", "by": "Me", "at": "Now" });
    session.ask("validate", now);
    session.ask("save", json!({}));
    let results = session.file("bracket.system/results.toml");
    // As the version without levels wrote it.
    assert!(results.contains("N-1 = \"463e760d8ed40fe1\""), "{results}");
}

#[test]
fn test_the_work_follows_the_parts() {
    let mut session = Session::new("");
    let part = |title: &str, parent: Option<&str>| json!({ "kind": "part", "title": title, "parent": parent });
    session.ask("add_item", part("controller", None));
    session.ask("add_item", part("case", Some("controller")));
    session.ask("add_item", part("lid", Some("controller.case")));
    let shown = |session: &mut Session| {
        let breakdown = session.ask("breakdown", json!({}));
        let elements = breakdown["elements"].as_array().unwrap();
        let elements = elements.iter().map(|it| {
            let gone = if it["is_gone"] == true { " (gone)" } else { "" };
            format!(
                "{} {}{gone}",
                it["number"].as_str().unwrap(),
                it["title"].as_str().unwrap()
            )
        });
        elements.collect::<Vec<_>>()
    };
    let id = |session: &mut Session, title: &str| {
        let breakdown = session.ask("breakdown", json!({}));
        let elements = breakdown["elements"].as_array().unwrap();
        let found = elements.iter().find(|it| it["title"] == title).unwrap();
        found["id"].as_str().unwrap().to_owned()
    };
    assert!(shown(&mut session).is_empty());
    session.ask("generate_breakdown", json!({}));
    let whole = [
        "1 Project Management",
        "2 Systems Engineering",
        "3 controller",
        "3.1 case",
        "3.1.1 lid",
        "4 Integration",
        "5 Testing",
    ];
    assert_eq!(shown(&mut session), whole);
    session.ask("undo", json!({}));
    assert!(shown(&mut session).is_empty());
    session.ask("redo", json!({}));

    // A new part is missing until the person adds it.
    session.ask("add_item", part("board", Some("controller")));
    assert_eq!(
        session.ask("breakdown", json!({}))["missing"],
        json!(["controller.board"])
    );
    session.ask("generate_breakdown", json!({}));
    assert!(shown(&mut session).contains(&"3.2 board".to_owned()));

    // Names last, and follow a part that gets another name.
    let case = id(&mut session, "case");
    session.ask(
        "set_title",
        json!({ "key": "controller", "title": "regulator" }),
    );
    session.ask(
        "set_title",
        json!({ "key": "regulator.case", "title": "box" }),
    );
    assert_eq!(id(&mut session, "box"), case);
    assert!(shown(&mut session).contains(&"3.1.1 lid".to_owned()));

    // Own work can be split and moved, but not into itself.
    let print = session.ask(
        "add_element",
        json!({ "title": "Print it", "parent": case }),
    );
    let print = print["id"].as_str().unwrap().to_owned();
    session.ask(
        "move_element",
        json!({ "id": print, "parent": case, "index": 0 }),
    );
    assert!(shown(&mut session).contains(&"3.1.1 Print it".to_owned()));
    let refused = session.refused("move_element", json!({ "id": case, "parent": print }));
    assert!(refused.contains("below itself"), "{refused}");

    // The element of a part that is deleted stays until the person decides.
    session.ask(
        "delete_item",
        json!({ "key": "regulator.box.lid", "with_links": true }),
    );
    assert!(shown(&mut session).contains(&"3.1.2 lid (gone)".to_owned()));
    let lid = id(&mut session, "lid");
    session.ask("keep_element", json!({ "id": lid }));
    assert!(shown(&mut session).contains(&"3.1.2 lid".to_owned()));
    session.ask("remove_element", json!({ "id": case }));
    let now = shown(&mut session);
    assert_eq!(
        now[2..6],
        ["3 regulator", "3.1 Print it", "3.2 lid", "3.3 board"]
    );

    session.ask("save", json!({}));
    assert!(
        session
            .file("bracket.system/wbs.toml")
            .contains("regulator.board")
    );
    let mut session = session.open_again();
    assert_eq!(shown(&mut session), now);
    session.assert_sound();
}
