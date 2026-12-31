use fs::Fs;
use gpui::{ScrollHandle, prelude::*};
use settings::{
    EngineeringAgentsSettingsContent, SettingsStore, UndoLabelContent, update_settings_file,
};
use ui::prelude::*;

use crate::SettingsWindow;

/// Lists what the person allowed agents for good, and takes it back.
pub(crate) fn render_agent_rules_page(
    _settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    _window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let user_settings = cx.global::<SettingsStore>().raw_user_settings();
    let rules = user_settings.and_then(|settings| settings.content.engineering_agents.clone());
    let rules = rules.unwrap_or_default();
    let saves = rules.allowed_saves.unwrap_or_default();
    let saves = saves.into_iter().enumerate().map(|(index, saves)| {
        let files = match &saves.file_type {
            Some(file_type) => format!("Save and export .{file_type} files"),
            None => "Save and export all files".into(),
        };
        let project = saves.project.clone();
        render_rule(("saves", index), files, project, move |rules| {
            if let Some(allowed) = &mut rules.allowed_saves {
                allowed.retain(|allowed| *allowed != saves);
            }
        })
    });
    let labels = rules.undo_labels.unwrap_or_default();
    let labels = labels
        .into_iter()
        .enumerate()
        .map(|(index, (file, label))| {
            let title = match label {
                UndoLabelContent::AskBeforeUndoing => "Ask Before Undoing",
                UndoLabelContent::NeverUndo => "Never Undo",
            };
            render_rule(("label", index), title.into(), file.clone(), move |rules| {
                if let Some(labels) = &mut rules.undo_labels {
                    labels.remove(&file);
                }
            })
        });
    let tools = rules.allowed_tools.unwrap_or_default();
    let tools = tools.into_keys().enumerate().map(|(index, folder)| {
        let name = folder.rsplit('/').next().unwrap_or(&folder).to_owned();
        let title = format!("Run {name}");
        render_rule(("tool", index), title, folder.clone(), move |rules| {
            if let Some(tools) = &mut rules.allowed_tools {
                tools.remove(&folder);
            }
        })
    });
    let held = rules.held_decisions.unwrap_or_default();
    let held = held.into_iter().enumerate().map(|(index, decision)| {
        let title = format!("{}: {}", decision.name, decision.text);
        let project = decision.project.clone();
        render_rule(("held", index), title, project, move |rules| {
            if let Some(held) = &mut rules.held_decisions {
                held.retain(|held| *held != decision);
            }
        })
    });
    v_flex()
        .id("agent-rules-page")
        .min_w_0()
        .size_full()
        .pt_2p5()
        .px_8()
        .pb_16()
        .gap_4()
        .overflow_y_scroll()
        .track_scroll(scroll_handle)
        .child(render_section(
            "Allowed Without Asking",
            "Agents ask before they save or export. Answer Always there to add a line here.",
            saves.collect(),
        ))
        .child(render_section(
            "Held Decisions",
            "Agents have to keep to these. Click a decision in the Agent Timeline to hold it.",
            held.collect(),
        ))
        .child(render_section(
            "Undo Labels",
            "Right-click a design in the project panel and choose Undo by Agents to label it.",
            labels.collect(),
        ))
        .child(render_section(
            "Tools of Projects",
            "Programs that you allowed to run. Zee asks again when one of them changes.",
            tools.collect(),
        ))
        .into_any_element()
}

fn render_section(
    title: &'static str,
    description: &'static str,
    rules: Vec<AnyElement>,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(Label::new(title))
        .child(
            Label::new(description)
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .when(rules.is_empty(), |this| {
            this.child(Label::new("Nothing yet").color(Color::Muted))
        })
        .children(rules)
}

fn render_rule(
    id: (&'static str, usize),
    title: String,
    place: String,
    remove: impl Fn(&mut EngineeringAgentsSettingsContent) + Clone + Send + 'static,
) -> AnyElement {
    h_flex()
        .justify_between()
        .gap_4()
        .child(
            v_flex().min_w_0().child(Label::new(title)).child(
                Label::new(place)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate_start(),
            ),
        )
        .child(
            Button::new(id, "Remove")
                .label_size(LabelSize::Small)
                .on_click(move |_, _, cx| {
                    let remove = remove.clone();
                    update_settings_file(<dyn Fs>::global(cx), cx, move |content, _| {
                        remove(content.engineering_agents.get_or_insert_default());
                    });
                }),
        )
        .into_any_element()
}
