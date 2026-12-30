//! An open study: its file, its changes, and what follows from its values.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use simulator_kit::{Command, Problem, described, find_row, name_matches, text_for};

use crate::{
    Result,
    chart::Chart,
    fields::{Field, ShownField, Slider, rounded, with_unit},
    read, write,
};

/// Unsaved work is copied at most this often.
const RECOVERY_INTERVAL: Duration = Duration::from_secs(5);

/// What one kind of study adds to a document.
pub trait Subject: Clone + PartialEq + Serialize + DeserializeOwned {
    const EXTENSION: &'static str;

    /// What is calculated from the values, once for each change.
    type Results;

    fn check(&self) -> Result<()>;
    fn fields(&mut self) -> Vec<Field<'_>>;
    fn section_names(&self) -> Vec<&'static str>;
    fn sliders(&mut self) -> &mut Vec<Slider>;
    /// Calculates everything. What moves in the last results can go on.
    fn solve(&self, last: Option<Self::Results>) -> Self::Results;
    fn charts(results: &Self::Results) -> Vec<Chart>;
    /// What a person reads below the values of each section.
    fn readings(results: &Self::Results, section: usize) -> Vec<String>;
    fn warnings(results: &Self::Results) -> Vec<String>;

    /// The parts of a frame that only this kind of study has. The time since
    /// the last frame is zero while the study stands still.
    fn picture(&self, _results: &mut Self::Results, _moment: &Moment) -> Value {
        Value::Null
    }

    /// Whether something moves as long as a person watches.
    fn can_run(&self) -> bool {
        false
    }

    /// Answers a question about the study that does not change it.
    fn ask(&self, _results: &Self::Results, method: &str, _params: Value) -> Result<Value> {
        Err(format!("There is no command named {method}."))
    }

    /// The plots that a person can choose from.
    fn plots() -> Plots;
    /// The chosen plots. Nothing stands for the first layout.
    fn shown_plots(&mut self) -> &mut Option<Vec<String>>;

    /// Brings values into order that follow from others, after a change.
    fn settle(&mut self) -> Result<()> {
        Ok(())
    }

    /// Changes the study in a way that is more than one value.
    fn act(&mut self, _results: &Self::Results, method: &str, _params: Value) -> Result<()> {
        Err(format!("There is no command named {method}."))
    }

    fn acts() -> &'static [&'static str] {
        &[]
    }

    /// What agents can ask of this kind of study only.
    fn commands() -> Vec<Command>;
}

/// What a picture that moves has to know.
pub struct Moment {
    pub is_running: bool,
    /// Since the last frame, in seconds.
    pub elapsed: f64,
    /// The shape that Zee has already, by its number.
    pub known_shape: Option<u64>,
}

/// All plots of a kind of study, and good choices of them, by their names.
pub struct Plots {
    pub all: &'static [(&'static str, &'static str)],
    pub layouts: &'static [(&'static str, &'static [&'static str])],
}

impl Plots {
    fn shown(&self, chosen: &Option<Vec<String>>) -> Vec<&'static str> {
        let ids = self.all.iter().map(|(id, _)| *id);
        match chosen {
            Some(chosen) => ids.filter(|id| chosen.iter().any(|it| it == id)).collect(),
            None => self
                .layouts
                .first()
                .map_or(Vec::new(), |(_, ids)| ids.to_vec()),
        }
    }
}

pub trait Study {
    fn answer(&mut self, method: &str, params: Value) -> Result<Value>;
    fn keep_copy(&mut self, is_last: bool) -> Result<()>;
}

#[derive(Clone, Copy, PartialEq)]
struct Stamp {
    modified: SystemTime,
    size: u64,
}

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        Some(Self {
            modified: metadata.modified().ok()?,
            size: metadata.len(),
        })
    }
}

pub struct Document<S: Subject> {
    design: S,
    /// Only missing while they are calculated.
    results: Option<S::Results>,
    path: PathBuf,
    recovery: PathBuf,
    stamp: Option<Stamp>,
    undo: Vec<S>,
    redo: Vec<S>,
    revision: u64,
    saved_revision: u64,
    copied_revision: u64,
    copied_at: Option<Instant>,
    has_recovery: bool,
    is_running: bool,
}

#[derive(Serialize)]
struct Section {
    index: usize,
    name: &'static str,
    readings: Vec<String>,
    values: Vec<ShownField>,
}

#[derive(Serialize)]
struct SliderFrame {
    title: &'static str,
    text: String,
    position: f64,
}

#[derive(Serialize)]
struct ShownPlot {
    id: &'static str,
    name: &'static str,
    is_shown: bool,
}

#[derive(Deserialize)]
struct ShowPlot {
    id: String,
    is_on: bool,
}

/// Whether a change goes on from the last one, as in a drag.
#[derive(Default, Deserialize)]
struct Ongoing {
    #[serde(default)]
    is_first: Option<bool>,
}

#[derive(Serialize)]
struct Frame {
    revision: u64,
    is_running: bool,
    can_run: bool,
    sections: Vec<Section>,
    charts: Vec<Chart>,
    plots: Vec<ShownPlot>,
    layouts: Vec<&'static str>,
    warnings: Vec<String>,
    sliders: Vec<SliderFrame>,
    picture: Value,
}

#[derive(Deserialize)]
struct FrameRequest {
    /// In milliseconds.
    #[serde(default)]
    elapsed: f64,
    #[serde(default)]
    known_shape: Option<u64>,
}

#[derive(Deserialize)]
struct Row {
    part: usize,
    row: usize,
    #[serde(default)]
    text: String,
}

/// A value by its names, for agents.
#[derive(Deserialize)]
struct NamedValue {
    section: String,
    name: String,
    value: Value,
}

#[derive(Deserialize)]
struct SetValues {
    values: Vec<NamedValue>,
}

#[derive(Deserialize)]
struct ReadStudy {
    section: Option<String>,
}

#[derive(Deserialize)]
struct ReadPlot {
    id: String,
    #[serde(default = "usual_rows")]
    rows: usize,
}

fn usual_rows() -> usize {
    40
}

#[derive(Deserialize)]
struct Slide {
    index: usize,
    position: f64,
    is_first: bool,
}

#[derive(Deserialize)]
struct Numbered {
    index: usize,
}

#[derive(Deserialize)]
struct Flag {
    is_on: bool,
}

fn parse_design<S: Subject>(text: &str) -> Result<S> {
    let design: S = serde_json::from_str(text)
        .map_err(|error| format!("The file is not a study that Zee can read: {error}"))?;
    design.check()?;
    Ok(design)
}

impl<S: Subject> Document<S> {
    pub fn open(path: PathBuf, recovery_folder: &Path) -> Result<Self> {
        let name = format!("{:016x}.{}", fingerprint(&path), S::EXTENSION);
        let recovery = recovery_folder.join(name);
        let stamp = Stamp::of(&path);
        let design: S = parse_design(&read_file(&path)?)?;
        Ok(Self {
            results: Some(design.solve(None)),
            is_running: design.can_run(),
            design,
            has_recovery: recovery.is_file(),
            path,
            recovery,
            stamp,
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 1,
            saved_revision: 1,
            copied_revision: 1,
            copied_at: None,
        })
    }

    fn load(&mut self, text: &str) -> Result<()> {
        self.design = parse_design(text)?;
        self.renew();
        self.undo.clear();
        self.redo.clear();
        self.revision += 1;
        Ok(())
    }

    fn renew(&mut self) {
        let last = self.results.take();
        self.results = Some(self.design.solve(last));
    }

    fn results(&self) -> Result<&S::Results> {
        self.results
            .as_ref()
            .ok_or_else(|| "The study is not calculated.".into())
    }

    fn state(&self) -> Value {
        json!({
            "revision": self.revision,
            "undo": self.undo.len(),
            "redo": self.redo.len(),
            "is_modified": self.is_modified(),
            "parts": 1,
            "is_changed_on_disk": self.stamp != Stamp::of(&self.path),
            "has_recovery": self.has_recovery,
        })
    }

    fn is_modified(&self) -> bool {
        self.revision != self.saved_revision
    }

    fn text(&self) -> Result<String> {
        let text = serde_json::to_string_pretty(&self.design).map_err(|error| error.to_string())?;
        Ok(text + "\n")
    }

    fn save(&mut self) -> Result<()> {
        if self.stamp != Stamp::of(&self.path) {
            let path = self.path.display();
            return Err(format!("{path} was changed by something else."));
        }
        write_whole(&self.path, &self.text()?)
            .map_err(|error| format!("could not write {}: {error}", self.path.display()))?;
        self.stamp = Stamp::of(&self.path);
        self.saved_revision = self.revision;
        self.drop_copy()
    }

    fn reopen(&mut self, discard_changes: bool) -> Result<()> {
        if self.is_modified() && !discard_changes {
            return Err("The study has unsaved changes.".into());
        }
        let stamp = Stamp::of(&self.path);
        self.load(&read_file(&self.path)?)?;
        self.stamp = stamp;
        self.saved_revision = self.revision;
        self.drop_copy()
    }

    fn recover(&mut self, restore: bool) -> Result<()> {
        if !self.has_recovery {
            return Err("There is no unsaved work to restore.".into());
        }
        if !restore {
            return self.drop_copy();
        }
        self.load(&read_file(&self.recovery)?)?;
        self.copied_revision = self.revision;
        self.has_recovery = false;
        Ok(())
    }

    fn drop_copy(&mut self) -> Result<()> {
        self.copied_revision = self.revision;
        self.has_recovery = false;
        match fs::remove_file(&self.recovery) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(format!("could not remove the unsaved work: {error}"))
            }
            _ => Ok(()),
        }
    }

    fn guard(&self) -> Result<()> {
        if self.has_recovery {
            return Err("Restore or discard the recovered work first.".into());
        }
        Ok(())
    }

    /// Changes the design as one step to undo. If the step goes on from the
    /// last one, as in a drag, they stay one step.
    fn change(
        &mut self,
        continues: bool,
        change: impl FnOnce(&mut S, &S::Results) -> Result<()>,
    ) -> Result<()> {
        self.guard()?;
        let mut design = self.design.clone();
        change(&mut design, self.results()?)?;
        design.settle()?;
        design.check()?;
        if design == self.design {
            return Ok(());
        }
        let before = std::mem::replace(&mut self.design, design);
        if !continues || self.undo.is_empty() {
            self.undo.push(before);
        }
        self.redo.clear();
        self.revision += 1;
        self.renew();
        Ok(())
    }

    fn step_back(&mut self, is_undo: bool) -> Result<()> {
        self.guard()?;
        let (from, to) = if is_undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let design = from.pop().ok_or("There is nothing to go back to.")?;
        to.push(std::mem::replace(&mut self.design, design));
        self.revision += 1;
        self.renew();
        Ok(())
    }

    fn slide(&mut self, slide: &Slide) -> Result<()> {
        let sliders = self.design.sliders();
        let slider = sliders.get(slide.index).cloned();
        let slider = slider.ok_or("There is no such slider.")?;
        let share = slide.position.clamp(0., 1.);
        let value = slider.lowest + (slider.highest - slider.lowest) * share;
        self.change(!slide.is_first, |design, _| {
            field(design, slider.section, slider.row)?.set(&rounded(value))
        })
    }

    fn add_slider(&mut self, section: usize, row: usize) -> Result<()> {
        self.change(false, |design, _| {
            let range = field(design, section, row)?.range();
            let [lowest, highest] = range.ok_or("The value has no slider.")?;
            let sliders = design.sliders();
            if sliders
                .iter()
                .any(|it| (it.section, it.row) == (section, row))
            {
                return Err("The value has a slider already.".into());
            }
            sliders.push(Slider {
                section,
                row,
                lowest,
                highest,
            });
            Ok(())
        })
    }

    fn frame(&mut self, request: &FrameRequest) -> Result<Frame> {
        let is_running = self.is_running && self.design.can_run();
        let results = self
            .results
            .as_mut()
            .ok_or("The study is not calculated.")?;
        let names = self.design.section_names();
        let mut design = self.design.clone();
        let mut sections: Vec<_> = names
            .into_iter()
            .enumerate()
            .map(|(index, name)| Section {
                index,
                name,
                readings: S::readings(results, index),
                values: Vec::new(),
            })
            .collect();
        for field in design.fields() {
            if let Some(section) = sections.get_mut(field.section) {
                section.values.push(field.show());
            }
        }
        sections.retain(|section| !section.values.is_empty() || !section.readings.is_empty());
        let sliders = design.sliders().clone();
        // The value of a slider can be hidden, for example by another choice.
        let sliders = sliders.iter().map(|slider| {
            let shown = field(&mut design, slider.section, slider.row).ok();
            let number = shown.and_then(|field| Some((field.name, field.number()?)));
            let (title, (value, unit)) = number.unwrap_or(("Not in use", (slider.lowest, "")));
            let position = (value - slider.lowest) / (slider.highest - slider.lowest);
            SliderFrame {
                title,
                text: with_unit(value, unit),
                position: position.clamp(0., 1.),
            }
        });
        let sliders = sliders.collect();
        let all = S::plots();
        let shown = all.shown(design.shown_plots());
        let mut charts = S::charts(results);
        charts.retain(|chart| shown.contains(&chart.id));
        let plots = all.all.iter().map(|(id, name)| ShownPlot {
            id,
            name,
            is_shown: shown.contains(id),
        });
        let plots = plots.collect();
        let moment = Moment {
            is_running,
            elapsed: if is_running {
                request.elapsed / 1e3
            } else {
                0.
            },
            known_shape: request.known_shape,
        };
        Ok(Frame {
            revision: self.revision,
            is_running,
            can_run: self.design.can_run(),
            sections,
            charts,
            plots,
            layouts: all.layouts.iter().map(|(name, _)| *name).collect(),
            warnings: S::warnings(results),
            sliders,
            picture: self.design.picture(results, &moment),
        })
    }
}

/// What agents can ask of every study.
fn shared_commands() -> Vec<Command> {
    vec![
        Command::new(
            "read_study",
            "Read the Study",
            "Gives all values by section, with the results below them, the warnings, and the plots. \
             With a section, gives only that one, with what can be chosen for each choice.",
            json!({ "section": { "type": "string" } }),
            &[],
        )
        .read_only(),
        Command::new(
            "set_values",
            "Set Values",
            "Changes values by their names, in order and as one step, and gives the changed \
             sections with their new results. Nothing changes if one of them is wrong. A choice \
             can bring other values with it, so make it first.",
            json!({
                "values": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "section": { "type": "string" },
                            "name": { "type": "string", "description": "As `read_study` gives it." },
                            "value": {
                                "type": ["number", "string", "boolean"],
                                "description": "A number is in the unit that `read_study` shows. \
                                                A choice is one of its names.",
                            },
                        },
                        "required": ["section", "name", "value"],
                    },
                },
            }),
            &["values"],
        ),
        Command::new(
            "read_plot",
            "Read a Plot",
            "Gives the numbers of a plot as CSV, thinned out to some rows.",
            json!({
                "id": { "type": "string", "description": "As `read_study` lists it." },
                "rows": { "type": "integer", "description": "40 without it." },
            }),
            &["id"],
        )
        .read_only(),
        Command::new(
            "show_plot",
            "Show a Plot",
            "Shows a plot to the person, or hides it. Some plots are only calculated while they \
             are shown.",
            json!({ "id": { "type": "string" }, "is_on": { "type": "boolean" } }),
            &["id", "is_on"],
        ),
    ]
}

/// The header of a table and rows spread evenly over it, with the last one.
fn thinned(table: &str, count: usize) -> String {
    let mut lines = table.lines();
    let header = lines.next().unwrap_or_default();
    let rows: Vec<_> = lines.collect();
    let count = count.clamp(2, 1000).min(rows.len());
    let last = rows.len().saturating_sub(1);
    let chosen = (0..count).filter_map(|index| rows.get(index * last / (count - 1).max(1)));
    let lines: Vec<_> = std::iter::once(header).chain(chosen.copied()).collect();
    lines.join("\n")
}

fn section_index<S: Subject>(design: &S, wanted: &str) -> Result<usize> {
    let names = design.section_names();
    let found = names.iter().position(|name| name_matches(name, wanted));
    found.ok_or_else(|| {
        format!(
            "There is no section “{wanted}”. There is: {}.",
            names.join(", ")
        )
    })
}

/// The values of a section as they are shown.
fn rows_of<S: Subject>(design: &mut S, section: usize) -> Result<Vec<Value>> {
    let fields = design.fields().into_iter();
    fields
        .filter(|field| field.section == section)
        .map(|field| write(field.show()))
        .collect()
}

impl<S: Subject> Document<S> {
    fn read_sections(&self, chosen: &[usize], with_choices: bool) -> Result<Vec<Value>> {
        let mut design = self.design.clone();
        let results = self.results()?;
        let names = design.section_names();
        let mut sections = Vec::new();
        for (index, name) in names.into_iter().enumerate() {
            let rows = rows_of(&mut design, index)?;
            let readings = S::readings(results, index);
            if !chosen.contains(&index) || (rows.is_empty() && readings.is_empty()) {
                continue;
            }
            let (values, choices) = described(&rows);
            let mut section = json!({ "section": name, "values": values, "results": readings });
            if with_choices {
                section["choices"] = choices;
            }
            sections.push(section);
        }
        Ok(sections)
    }

    fn read_study(&self, section: Option<&str>) -> Result<Value> {
        if let Some(section) = section {
            let index = section_index(&self.design, section)?;
            return Ok(json!({ "sections": self.read_sections(&[index], true)? }));
        }
        let results = self.results()?;
        let all: Vec<_> = (0..self.design.section_names().len()).collect();
        let calculated = S::charts(results);
        let plots = S::plots().all.iter().map(|(id, name)| {
            let is_calculated = calculated.iter().any(|chart| chart.id == *id);
            json!({ "id": id, "name": name, "is_calculated": is_calculated })
        });
        Ok(json!({
            "sections": self.read_sections(&all, false)?,
            "warnings": S::warnings(results),
            "plots": plots.collect::<Vec<_>>(),
        }))
    }

    fn set_values(&mut self, values: &[NamedValue]) -> Result<Value> {
        let mut changed = Vec::new();
        self.change(false, |design, _| {
            for NamedValue {
                section,
                name,
                value,
            } in values
            {
                let index = section_index(design, section)?;
                let rows = rows_of(design, index)?;
                let row = find_row(&rows, name)?;
                let text = text_for(row, value)?;
                let place = row["row"].as_u64().unwrap_or_default() as usize;
                field(design, index, place)?.set(&text)?;
                design.settle()?;
                changed.push(index);
            }
            Ok(())
        })?;
        Ok(json!({
            "sections": self.read_sections(&changed, false)?,
            "warnings": S::warnings(self.results()?),
        }))
    }

    fn read_plot(&self, ReadPlot { id, rows }: &ReadPlot) -> Result<Value> {
        let charts = S::charts(self.results()?);
        let chart = charts.into_iter().find(|chart| chart.id == id);
        let chart = chart.ok_or_else(|| match S::plots().all.iter().any(|(all, _)| all == id) {
            true => format!("{id} is not calculated now. Try `show_plot` first."),
            false => format!("There is no plot {id}. `read_study` lists them."),
        })?;
        Ok(json!({ "csv": thinned(&chart.table(), *rows) }))
    }
}

fn field<S: Subject>(design: &mut S, section: usize, row: usize) -> Result<Field<'_>> {
    design
        .fields()
        .into_iter()
        .find(|field| (field.section, field.row) == (section, row))
        .ok_or_else(|| "There is no such value.".into())
}

impl<S: Subject> Study for Document<S> {
    fn answer(&mut self, method: &str, params: Value) -> Result<Value> {
        match method {
            "state" => return Ok(self.state()),
            "commands" => {
                let mut commands = shared_commands();
                commands.extend(S::commands());
                return write(commands);
            }
            "problems" => {
                let warnings = S::warnings(self.results()?).into_iter();
                let problems = warnings.map(|text| Problem {
                    is_error: false,
                    text,
                });
                return write(problems.collect::<Vec<_>>());
            }
            "read_study" => {
                let ReadStudy { section } = read(params)?;
                return self.read_study(section.as_deref());
            }
            "set_values" => {
                let SetValues { values } = read(params)?;
                return self.set_values(&values);
            }
            "read_plot" => return self.read_plot(&read(params)?),
            "frame" => {
                let request = read(params)?;
                return write(self.frame(&request)?);
            }
            "save" => self.save()?,
            "reopen" => self.reopen(read::<Flag>(params)?.is_on)?,
            "recover" => self.recover(read::<Flag>(params)?.is_on)?,
            "undo" => self.step_back(true)?,
            "redo" => self.step_back(false)?,
            "run" => self.is_running = read::<Flag>(params)?.is_on,
            "set_value" => {
                let Row { part, row, text } = read(params)?;
                self.change(false, |design, _| field(design, part, row)?.set(&text))?;
            }
            "add_slider" => {
                let Row { part, row, .. } = read(params)?;
                self.add_slider(part, row)?;
            }
            "remove_slider" => {
                let Numbered { index } = read(params)?;
                self.change(false, |design, _| {
                    let sliders = design.sliders();
                    if index >= sliders.len() {
                        return Err("There is no such slider.".into());
                    }
                    sliders.remove(index);
                    Ok(())
                })?;
            }
            "slide" => self.slide(&read(params)?)?,
            "show_plot" => {
                let ShowPlot { id, is_on } = read(params)?;
                self.change(false, |design, _| {
                    let all = S::plots();
                    let mut shown = all.shown(design.shown_plots());
                    let known = all.all.iter().find(|(known, _)| *known == id);
                    let (id, _) = known.ok_or("There is no such plot.")?;
                    shown.retain(|shown| shown != id);
                    if is_on {
                        shown.push(id);
                    }
                    *design.shown_plots() = Some(shown.into_iter().map(Into::into).collect());
                    Ok(())
                })?;
            }
            "show_layout" => {
                let Numbered { index } = read(params)?;
                let layouts = S::plots().layouts;
                let (_, ids) = layouts.get(index).ok_or("There is no such layout.")?;
                self.change(false, |design, _| {
                    *design.shown_plots() = Some(ids.iter().map(|id| (*id).into()).collect());
                    Ok(())
                })?;
            }
            "table" => {
                #[derive(Deserialize)]
                struct Named {
                    id: String,
                }
                let Named { id } = read(params)?;
                let charts = S::charts(self.results()?);
                let chart = charts.into_iter().find(|chart| chart.id == id);
                let chart = chart.ok_or("There is no such plot.")?;
                return Ok(json!({ "text": chart.table() }));
            }
            _ if S::acts().contains(&method) => {
                let ongoing: Ongoing = read(params.clone())?;
                let continues = ongoing.is_first == Some(false);
                self.change(continues, |design, results| {
                    design.act(results, method, params)
                })?;
            }
            _ => return self.design.ask(self.results()?, method, params),
        }
        Ok(json!({}))
    }

    /// Copies unsaved work, so that it outlives a crash. A copy that an earlier
    /// session left stays until a person decides about it.
    fn keep_copy(&mut self, is_last: bool) -> Result<()> {
        let is_early = self
            .copied_at
            .is_some_and(|copied_at| copied_at.elapsed() < RECOVERY_INTERVAL);
        let is_needed = self.is_modified() && self.copied_revision != self.revision;
        if self.has_recovery || !is_needed || (is_early && !is_last) {
            return Ok(());
        }
        let text = self.text()?;
        let folder = self.recovery.parent();
        let copied = folder
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| write_whole(&self.recovery, &text));
        self.copied_at = Some(Instant::now());
        self.copied_revision = self.revision;
        copied.map_err(|error| format!("could not copy the unsaved work: {error}"))
    }
}

fn read_file(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|error| format!("could not read {}: {error}", path.display()))
}

fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    fs::write(&partial, text)?;
    fs::rename(&partial, path)
}

/// FNV-1a. The hashes of the standard library can differ between versions,
/// after which unsaved work would not be found.
fn fingerprint(path: &Path) -> u64 {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        })
}
