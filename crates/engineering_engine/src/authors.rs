use gpui::SharedString;

/// What an agent does in a design for one message of a person.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AgentRequest {
    pub agent: SharedString,
    pub conversation: SharedString,
    pub number: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Author {
    Person,
    Agent(AgentRequest),
}

/// What it takes to undo everything that an agent did for a request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestUndo {
    /// How many steps to undo, with those of others.
    pub steps: usize,
    /// Who made the steps that would be undone as well, the newest first.
    pub others: Vec<Author>,
}

/// Knows who made each step that an engine can undo. Engines only count them.
#[derive(Default)]
pub(crate) struct Authors {
    /// The authors of the steps to undo, and after them of those to redo. A
    /// step has more than one if a later change became a part of it.
    steps: Vec<Vec<Author>>,
    undo_depth: usize,
}

impl Authors {
    /// Forgets everything, as an engine does when it reads its files again.
    pub fn reset(&mut self, undo_depth: usize) {
        self.steps = vec![vec![Author::Person]; undo_depth];
        self.undo_depth = undo_depth;
    }

    /// Follows the engine after `author` ran something.
    pub fn record(&mut self, author: &Author, change: Change, undo_depth: usize) {
        match change {
            Change::None => {}
            Change::Redone => self.steps.resize(
                self.steps.len().max(undo_depth),
                // The engine can redo more than it was seen to undo.
                vec![Author::Person],
            ),
            Change::Made if undo_depth > self.undo_depth => {
                self.steps.truncate(self.undo_depth);
                self.steps.resize(undo_depth, vec![author.clone()]);
            }
            // The change became a part of the last step, as in a drag.
            Change::Made if undo_depth == self.undo_depth => {
                self.steps.truncate(undo_depth);
                if let Some(last) = self.steps.last_mut()
                    && !last.contains(author)
                {
                    last.push(author.clone());
                }
            }
            Change::Made => {}
        }
        self.undo_depth = undo_depth;
    }

    /// The last request of a conversation that has something left to undo.
    pub fn last_request_of(&self, conversation: &str) -> Option<&AgentRequest> {
        let undoable = self.steps.get(..self.undo_depth).unwrap_or(&self.steps);
        undoable
            .iter()
            .rev()
            .flatten()
            .find_map(|author| match author {
                Author::Agent(request) if request.conversation == *conversation => Some(request),
                Author::Agent(_) | Author::Person => None,
            })
    }

    pub fn undo_of(&self, request: &AgentRequest) -> RequestUndo {
        let is_own = |author: &Author| matches!(author, Author::Agent(own) if own == request);
        let undoable = self.steps.get(..self.undo_depth).unwrap_or(&self.steps);
        let Some(first) = undoable.iter().position(|step| step.iter().any(is_own)) else {
            return RequestUndo::default();
        };
        let authors = undoable.iter().skip(first).rev().flatten();
        RequestUndo {
            steps: undoable.len() - first,
            others: authors.filter(|author| !is_own(author)).cloned().collect(),
        }
    }
}

impl Authors {
    /// How many steps to undo to get back to a depth, if nobody but the request
    /// made them.
    pub fn steps_since(&self, request: &AgentRequest, undo_depth: usize) -> Option<usize> {
        let undoable = self.steps.get(..self.undo_depth).unwrap_or(&self.steps);
        let steps = undoable.get(undo_depth..)?;
        let is_own = |author: &Author| matches!(author, Author::Agent(own) if own == request);
        (!steps.is_empty() && steps.iter().flatten().all(is_own)).then_some(steps.len())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Change {
    None,
    Made,
    Redone,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(number: u64) -> AgentRequest {
        AgentRequest {
            agent: "Codex".into(),
            conversation: "a".into(),
            number,
        }
    }

    fn agent(number: u64) -> Author {
        Author::Agent(request(number))
    }

    #[test]
    fn test_finds_the_steps_of_a_request() {
        let mut authors = Authors::default();
        authors.reset(1);
        authors.record(&agent(1), Change::Made, 2);
        authors.record(&agent(1), Change::Made, 4);
        assert_eq!(authors.undo_of(&request(1)).steps, 3);
        assert_eq!(authors.undo_of(&request(2)), RequestUndo::default());

        authors.record(&Author::Person, Change::Made, 5);
        authors.record(&agent(2), Change::Made, 6);
        assert_eq!(
            authors.undo_of(&request(1)),
            RequestUndo {
                steps: 5,
                others: vec![agent(2), Author::Person],
            }
        );
        assert_eq!(authors.undo_of(&request(2)).others, []);
    }

    #[test]
    fn test_finds_the_last_steps_of_a_request() {
        let mut authors = Authors::default();
        authors.record(&agent(1), Change::Made, 2);
        authors.record(&agent(1), Change::Made, 3);
        assert_eq!(authors.steps_since(&request(1), 2), Some(1));
        assert_eq!(authors.steps_since(&request(1), 3), None);
        authors.record(&Author::Person, Change::Made, 4);
        assert_eq!(authors.steps_since(&request(1), 2), None);
    }

    #[test]
    fn test_follows_undo_and_redo() {
        let mut authors = Authors::default();
        authors.record(&agent(1), Change::Made, 2);
        authors.record(&Author::Person, Change::Made, 1);
        assert_eq!(authors.undo_of(&request(1)).steps, 1);
        authors.record(&Author::Person, Change::Redone, 2);
        assert_eq!(authors.undo_of(&request(1)).steps, 2);

        authors.record(&Author::Person, Change::Made, 0);
        authors.record(&Author::Person, Change::Made, 1);
        assert_eq!(authors.undo_of(&request(1)).steps, 0);
    }

    #[test]
    fn test_a_step_can_have_two_authors() {
        let mut authors = Authors::default();
        authors.record(&agent(1), Change::Made, 1);
        authors.record(&agent(1), Change::Made, 1);
        assert_eq!(authors.undo_of(&request(1)).steps, 1);
        assert_eq!(authors.undo_of(&request(1)).others, []);
        authors.record(&Author::Person, Change::Made, 1);
        assert_eq!(authors.undo_of(&request(1)).others, [Author::Person]);
    }
}
