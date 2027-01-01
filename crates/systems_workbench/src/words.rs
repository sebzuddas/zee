//! The words and symbols that a person is used to. They change what is on the
//! screen, and never the model, which stays SysML v2.

use gpui::App;
use settings::{RegisterSetting, Settings, SystemWords};
use ui::SharedString;

use crate::{
    diagram::DiagramKind,
    system_view::{GapKind, ItemKind, LinkKind, Status},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, RegisterSetting)]
pub(crate) struct Words(pub SystemWords);

impl Settings for Words {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let content = content.systems_engineering.clone().unwrap_or_default();
        Self(content.language.unwrap_or_default())
    }
}

/// How the line of a link looks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LineStyle {
    pub is_dashed: bool,
    /// SysML v1 points from what follows to where it comes from. The link in the
    /// model is the same.
    pub points_back: bool,
}

struct Vocabulary {
    name: &'static str,
    need: &'static str,
    part: &'static str,
    parts: &'static str,
    interface: &'static str,
    check: &'static str,
    /// What the button that checks says.
    to_check: &'static str,
    checked: &'static str,
    checking: &'static str,
    trace: &'static str,
    structure: &'static str,
    leads_to: &'static str,
    comes_from: &'static str,
    fulfils: &'static str,
    fulfilled: &'static str,
}

const PLAIN: Vocabulary = Vocabulary {
    name: "Plain",
    need: "Need",
    part: "Part",
    parts: "Parts",
    interface: "Interface",
    check: "Check",
    to_check: "Check",
    checked: "Checked",
    checking: "Checking…",
    trace: "Traceability",
    structure: "Structure",
    leads_to: "Leads to",
    comes_from: "Comes From",
    fulfils: "Fulfils",
    fulfilled: "Fulfilled",
};

const SYSML_V2: Vocabulary = Vocabulary {
    name: "SysML v2",
    need: "Requirement (Need)",
    part: "Part",
    parts: "Parts",
    interface: "Interface",
    check: "Verification",
    to_check: "Verify",
    checked: "Verified",
    checking: "Verifying…",
    trace: "General View",
    structure: "Interconnection View",
    leads_to: "Derives",
    comes_from: "Derived From",
    fulfils: "Satisfies",
    fulfilled: "Satisfied",
};

const SYSML_V1: Vocabulary = Vocabulary {
    name: "SysML v1",
    need: "Requirement (Need)",
    part: "Block",
    parts: "Blocks",
    interface: "Connector",
    check: "Test Case",
    to_check: "Verify",
    checked: "Verified",
    checking: "Verifying…",
    trace: "Requirement Diagram",
    structure: "Internal Block Diagram",
    leads_to: "Derives",
    comes_from: "Derived From",
    fulfils: "Satisfies",
    fulfilled: "Satisfied",
};

impl Words {
    pub const ALL: [Self; 3] = [
        Self(SystemWords::Plain),
        Self(SystemWords::SysmlV2),
        Self(SystemWords::SysmlV1),
    ];

    pub fn now(cx: &App) -> Self {
        *Self::get_global(cx)
    }

    fn vocabulary(self) -> &'static Vocabulary {
        match self.0 {
            SystemWords::Plain => &PLAIN,
            SystemWords::SysmlV2 => &SYSML_V2,
            SystemWords::SysmlV1 => &SYSML_V1,
        }
    }

    pub fn name(self) -> &'static str {
        self.vocabulary().name
    }

    pub fn kind(self, kind: ItemKind) -> &'static str {
        match kind {
            ItemKind::Need => self.vocabulary().need,
            ItemKind::Requirement => "Requirement",
            ItemKind::Part => self.vocabulary().part,
            ItemKind::Port => "Port",
            ItemKind::Interface => self.vocabulary().interface,
            ItemKind::Check => self.vocabulary().check,
        }
    }

    /// A kind inside a sentence, where a need is called that by everybody.
    fn noun(self, kind: ItemKind) -> String {
        match kind {
            ItemKind::Need => "need".into(),
            _ => self.kind(kind).to_lowercase(),
        }
    }

    fn parts(self) -> String {
        self.vocabulary().parts.to_lowercase()
    }

    /// The word in guillemets that SysML writes before a name.
    pub fn keyword(self, kind: ItemKind) -> Option<&'static str> {
        match (self.0, kind) {
            (SystemWords::Plain, _) => None,
            (_, ItemKind::Need | ItemKind::Requirement) => Some("«requirement»"),
            (SystemWords::SysmlV2, ItemKind::Part) => Some("«part»"),
            (SystemWords::SysmlV1, ItemKind::Part) => Some("«block»"),
            (_, ItemKind::Port) => Some("«port»"),
            (SystemWords::SysmlV2, ItemKind::Interface) => Some("«interface»"),
            (SystemWords::SysmlV1, ItemKind::Interface) => Some("«connector»"),
            (SystemWords::SysmlV2, ItemKind::Check) => Some("«verification»"),
            (SystemWords::SysmlV1, ItemKind::Check) => Some("«testCase»"),
        }
    }

    /// How round the corners of a box are. Round ones mean one particular thing in
    /// SysML v2, and blocks of SysML v1 have square ones.
    pub fn corner(self) -> f32 {
        match self.0 {
            SystemWords::Plain => 5.,
            SystemWords::SysmlV2 => 12.,
            SystemWords::SysmlV1 => 0.,
        }
    }

    pub fn line(self, kind: LinkKind) -> LineStyle {
        let is_sysml = self.0 != SystemWords::Plain;
        let is_v1 = self.0 == SystemWords::SysmlV1;
        LineStyle {
            is_dashed: match kind {
                LinkKind::Derive => is_v1,
                LinkKind::Satisfy | LinkKind::Verify => is_sysml,
                LinkKind::Connect => false,
            },
            points_back: is_v1 && kind == LinkKind::Derive,
        }
    }

    pub fn legend(self, kind: LinkKind) -> &'static str {
        match (self.0, kind) {
            (SystemWords::Plain, LinkKind::Derive) => PLAIN.leads_to,
            (SystemWords::Plain, LinkKind::Satisfy) => PLAIN.fulfils,
            (SystemWords::Plain, LinkKind::Verify) => "Checks",
            (SystemWords::SysmlV2, LinkKind::Derive) => "«derivation»",
            (SystemWords::SysmlV1, LinkKind::Derive) => "«deriveReqt»",
            (_, LinkKind::Satisfy) => "«satisfy»",
            (_, LinkKind::Verify) => "«verify»",
            (SystemWords::SysmlV1, LinkKind::Connect) => "Connector",
            (_, LinkKind::Connect) => "Connected",
        }
    }

    pub fn diagram(self, kind: DiagramKind) -> &'static str {
        match kind {
            DiagramKind::Trace => self.vocabulary().trace,
            DiagramKind::Structure => self.vocabulary().structure,
        }
    }

    pub fn diagram_of(self, kind: DiagramKind, of: Option<&SharedString>) -> String {
        match of {
            Some(of) => format!("{} of {of}", self.diagram(kind)),
            None => self.diagram(kind).into(),
        }
    }

    /// What a diagram is called where others are inserted beside it.
    pub fn diagram_entry(self, kind: DiagramKind) -> String {
        match self.0 {
            SystemWords::Plain => format!("{} Diagram", self.diagram(kind)),
            _ => self.diagram(kind).into(),
        }
    }

    /// The name of a kind in SysML v2, and where a word is only close to it.
    pub fn about_kind(self, kind: ItemKind) -> &'static str {
        match (self.0, kind) {
            (_, ItemKind::Need) => {
                "SysML v2: requirement, in the package ConceptOfOperations. SysML has no word \
                 of its own for a need."
            }
            (_, ItemKind::Requirement) => "SysML v2: requirement",
            (SystemWords::SysmlV1, ItemKind::Part) => {
                "SysML v2: part. Only close to a block: a block is a type that can be used \
                 several times, and this is one particular part."
            }
            (_, ItemKind::Part) => "SysML v2: part",
            (_, ItemKind::Port) => "SysML v2: port",
            (SystemWords::SysmlV1, ItemKind::Interface) => {
                "SysML v2: interface. Only close to a connector: it has a name, and \
                 requirements can be about it."
            }
            (_, ItemKind::Interface) => "SysML v2: interface",
            (_, ItemKind::Check) => "SysML v2: verification",
        }
    }

    pub fn about_link(self, kind: LinkKind) -> &'static str {
        match (self.0, kind) {
            (SystemWords::SysmlV1, LinkKind::Derive) => {
                "SysML v2: derivation connection. The arrow points to where a requirement \
                 comes from, as in SysML v1."
            }
            (_, LinkKind::Derive) => "SysML v2: derivation connection",
            (_, LinkKind::Satisfy) => "SysML v2: satisfy",
            (_, LinkKind::Verify) => "SysML v2: verify",
            (_, LinkKind::Connect) => "SysML v2: connect",
        }
    }

    pub fn about_diagram(self, kind: DiagramKind) -> &'static str {
        match (self.0, kind) {
            (SystemWords::SysmlV1, DiagramKind::Trace) => {
                "SysML v2: general view. Only close to a requirement diagram: it has all \
                 blocks too."
            }
            (_, DiagramKind::Trace) => "SysML v2: general view",
            (SystemWords::SysmlV1, DiagramKind::Structure) => {
                "SysML v2: interconnection view. Only close to an internal block diagram: its \
                 boxes are particular parts and not the types of blocks."
            }
            (_, DiagramKind::Structure) => "SysML v2: interconnection view",
        }
    }

    /// What `/` finds besides the words that are shown, so that the words of every
    /// vocabulary work in each.
    pub fn aliases(kind: ItemKind) -> String {
        Self::ALL.map(|it| it.kind(kind)).join(" ").to_lowercase()
    }

    pub fn diagram_aliases(kind: DiagramKind) -> String {
        let names = Self::ALL.map(|it| it.diagram(kind));
        names.join(" ").to_lowercase() + " diagram"
    }

    pub fn leads_to(self) -> &'static str {
        self.vocabulary().leads_to
    }

    pub fn comes_from(self) -> &'static str {
        self.vocabulary().comes_from
    }

    pub fn fulfils(self) -> &'static str {
        self.vocabulary().fulfils
    }

    pub fn fulfilled_by(self) -> String {
        format!("{} By", self.vocabulary().fulfilled)
    }

    pub fn checked_by(self) -> String {
        format!("{} By", self.vocabulary().checked)
    }

    pub fn to_check(self) -> &'static str {
        self.vocabulary().to_check
    }

    pub fn checking(self) -> &'static str {
        self.vocabulary().checking
    }

    pub fn status(self, status: Status) -> String {
        match status {
            Status::NoCheck => format!("No {}", self.vocabulary().check),
            Status::NotChecked => format!("Not {}", self.vocabulary().checked),
            _ => status.title().into(),
        }
    }

    pub fn about_status(self, status: Status) -> String {
        let (part, checked) = (
            self.noun(ItemKind::Part),
            self.vocabulary().checked.to_lowercase(),
        );
        let (fulfils, again) = (
            self.fulfils().to_lowercase(),
            self.vocabulary().to_check.to_owned(),
        );
        match status {
            Status::NoRequirement => "No requirement follows from this need yet.".into(),
            Status::NoDesign => {
                format!("No {part} or design {fulfils} this requirement yet.")
            }
            Status::NoCheck => format!("Nothing says how this requirement is {checked} yet."),
            Status::NotChecked => {
                format!("It is linked, but not everything was {checked} yet.")
            }
            Status::OutOfDate => {
                format!("Something changed since it was {checked}. {again} it again.")
            }
            Status::Failed => "It failed the last time.".into(),
            Status::Passed => "It passed the last time, and nothing changed since.".into(),
            Status::Linked => "Everything that it needs is linked.".into(),
        }
    }

    pub fn nothing_selected(self) -> String {
        let part = self.noun(ItemKind::Part);
        format!("Click a need, requirement, or {part} to see what it is linked to.")
    }

    pub fn empty_diagram(self, kind: DiagramKind) -> String {
        match kind {
            DiagramKind::Trace => {
                let part = self.noun(ItemKind::Part);
                format!("Add a need, a requirement, or a {part} to begin.")
            }
            DiagramKind::Structure => {
                format!("There are no {} here yet. Add one to begin.", self.parts())
            }
        }
    }

    pub fn missing_part(self) -> String {
        let part = self.noun(ItemKind::Part);
        format!("Add a {part} in the System Architecture first.")
    }

    pub fn inside(self, count: usize) -> String {
        match count {
            1 => format!("1 {} inside", self.noun(ItemKind::Part)),
            _ => format!("{count} {} inside", self.parts()),
        }
    }

    pub fn part_name(self) -> String {
        format!("The name of the {}", self.noun(ItemKind::Part))
    }

    pub fn about_architecture(self) -> String {
        let parts = self.parts();
        format!("Which {parts} the system has, and what passes between them.")
    }

    pub fn about_design(self) -> String {
        let parts = self.parts();
        format!("Which designs the {parts} become, and why they are as they are.")
    }

    pub fn needs_requirement(self) -> String {
        let (part, fulfils) = (self.kind(ItemKind::Part), self.fulfils().to_lowercase());
        format!(
            "A {} {fulfils} requirements. Add a requirement for the need, and link that.",
            part.to_lowercase()
        )
    }

    pub fn connect_elsewhere(self) -> String {
        let (parts, structure) = (self.parts(), self.diagram(DiagramKind::Structure));
        format!("Connect {parts} in the {structure}. This one shows where they come from.")
    }

    /// A number of things of one kind.
    pub fn count(self, kind: ItemKind, count: usize) -> String {
        match (kind, count) {
            (_, 1) => format!("1 {}", self.noun(kind)),
            _ => format!("{count} {}s", self.noun(kind)),
        }
    }

    pub fn gap(self, kind: GapKind) -> String {
        let fulfils = self.fulfils().to_lowercase();
        match kind {
            GapKind::NoSource => "Requirements without a source".into(),
            GapKind::Unfulfilled => format!("Nothing {fulfils} these"),
            GapKind::Unasked => format!("No requirement asks for these {}", self.parts()),
        }
    }

    pub fn about_below(self, part: &str) -> String {
        format!("Requirements below are about {part}")
    }

    pub fn about_component_tests(self) -> String {
        let part = self.noun(ItemKind::Part);
        format!("How each {part} is tested by itself, before it is put together with others.")
    }

    pub fn about_integration(self) -> String {
        let parts = self.parts();
        format!("In which order the {parts} are put together, and how they are tested together.")
    }

    /// How a proposal calls what it adds, by the name of the kind in the file.
    pub fn proposed(self, kind: &str) -> String {
        match kind {
            "need" => self.noun(ItemKind::Need),
            "part" => self.noun(ItemKind::Part),
            "port" => self.noun(ItemKind::Port),
            "interface" => self.noun(ItemKind::Interface),
            _ => self.noun(ItemKind::Requirement),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The other files ask this one for each word that a vocabulary changes, so a
    /// text with such a word there would stay when the person chooses other words.
    #[test]
    fn test_no_other_file_has_words_of_a_vocabulary() {
        let files = [
            ("details", include_str!("details.rs")),
            ("diagram", include_str!("diagram.rs")),
            ("document", include_str!("document.rs")),
            ("evidence", include_str!("evidence.rs")),
            ("link", include_str!("link.rs")),
            ("systems_canvas", include_str!("systems_canvas.rs")),
            ("table", include_str!("table.rs")),
            ("vee", include_str!("vee.rs")),
        ];
        let vocabularies = [&PLAIN, &SYSML_V2, &SYSML_V1];
        let words = vocabularies.iter().flat_map(|it| {
            [
                it.part,
                it.parts,
                it.interface,
                it.check,
                it.to_check,
                it.checked,
                it.trace,
                it.structure,
                it.leads_to,
                it.comes_from,
                it.fulfils,
                it.fulfilled,
            ]
        });
        let words: Vec<_> = words.map(str::to_lowercase).collect();
        let mut found = Vec::new();
        for (name, text) in files {
            let code = text.split("#[cfg(test)]").next().unwrap();
            for line in code.lines().filter(|it| !it.trim_start().starts_with("//")) {
                for literal in line.split('"').skip(1).step_by(2) {
                    // Names for commands and elements have no spaces and no capitals.
                    let is_name = !literal.contains(' ')
                        && !literal.starts_with(|it: char| it.is_uppercase());
                    // These go into errors and logs, or mean something else.
                    let is_known = literal.contains("was not checked")
                        || literal.contains("with a limit to check")
                        || literal.contains("it cannot be measured")
                        || literal.starts_with("structure ")
                        // The blocks of a document are not those of SysML v1.
                        || literal.starts_with("Add a Block Below");
                    if is_name || is_known {
                        continue;
                    }
                    let pieces = literal.split(['{', '}']).step_by(2);
                    let lower = pieces.collect::<Vec<_>>().join("_").to_lowercase();
                    let has = |word: &String| {
                        lower.match_indices(word.as_str()).any(|(at, _)| {
                            let is_letter = |it: Option<char>| it.is_some_and(char::is_alphabetic);
                            !is_letter(lower[..at].chars().next_back())
                                && !is_letter(lower[at + word.len()..].chars().next())
                        })
                    };
                    if words.iter().any(has) {
                        found.push(format!("{name}: {literal}"));
                    }
                }
            }
        }
        assert!(found.is_empty(), "{found:#?}");
    }

    #[test]
    fn test_only_the_arrow_of_a_derivation_turns_around_in_sysml_v1() {
        let [plain, v2, v1] = Words::ALL;
        assert!(v1.line(LinkKind::Derive).points_back);
        assert!(!v1.line(LinkKind::Satisfy).points_back);
        assert!(!v2.line(LinkKind::Derive).points_back);
        assert!(!plain.line(LinkKind::Derive).points_back);
    }
}
