//! The Systems Engineering workbench: one model of needs, requirements, parts, and
//! checks, which a person edits in documents, in a table, and in diagrams.

mod details;
mod diagram;
mod document;
mod evidence;
mod link;
mod system_view;
mod systems_canvas;
mod table;
mod vee;
mod words;

use std::sync::Arc;

use engineering_engine::simulator::{SYSTEMS, Simulator};
use engineering_workbench::Discipline;
use futures::FutureExt as _;
use gpui::{App, actions};
use workspace::WorkbenchKind;

pub use systems_canvas::SystemsCanvas;

actions!(
    systems_workbench,
    [
        /// Starts a new system.
        NewSystem,
        /// Adds a Markdown file to the document, and proposes its requirements.
        ImportMarkdown,
        /// Saves the requirements table as CSV.
        ExportTable,
        /// Deletes the selected need, requirement, or part.
        DeleteItem,
    ]
);

pub(crate) const DISCIPLINE: Discipline = Discipline {
    kind: WorkbenchKind::SystemsEngineering,
    engine_for: |design, _| {
        let file = design.to_path_buf();
        Ok((Arc::new(Simulator::locate(&SYSTEMS, file.clone())), file))
    },
    reads_extension: |extension| extension == "sysml",
};

pub fn init(cx: &mut App) {
    link::KEEPER.register(cx);
    engineering_workbench::register::<SystemsCanvas, NewSystem>(
        |chosen, _| {
            async move {
                let file = chosen.with_extension("sysml");
                SYSTEMS.create_design(&file)?;
                Ok(vec![file])
            }
            .boxed()
        },
        cx,
    );
}
