use serde::{Deserialize, Serialize};

/// The state of content in the PostGhost workflow.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowState {
    /// Just created, being drafted
    #[default]
    Draft,
    /// Ready for review
    InReview,
    /// Approved for publishing
    Approved,
    /// Scheduled for future publishing
    Scheduled,
    /// Published to one or more platforms
    Published,
    /// Archived — no longer active
    Archived,
}

impl WorkflowState {
    /// Apply a transition, returning the new state if valid.
    pub fn transition(&self, t: WorkflowTransition) -> Option<WorkflowState> {
        t.apply(*self)
    }
}

/// Valid transitions between workflow states.
/// Enforced to prevent skipping steps (e.g. Draft → Published).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTransition {
    SubmitForReview,
    RequestChanges,
    Approve,
    Schedule,
    Publish,
    Archive,
}

impl WorkflowTransition {
    /// Apply this transition to a state, returning the new state if valid.
    pub fn apply(&self, current: WorkflowState) -> Option<WorkflowState> {
        match (self, current) {
            (WorkflowTransition::SubmitForReview, WorkflowState::Draft) => {
                Some(WorkflowState::InReview)
            }
            (WorkflowTransition::RequestChanges, WorkflowState::InReview) => {
                Some(WorkflowState::Draft)
            }
            (WorkflowTransition::Approve, WorkflowState::InReview) => Some(WorkflowState::Approved),
            (WorkflowTransition::Schedule, WorkflowState::Approved) => {
                Some(WorkflowState::Scheduled)
            }
            (WorkflowTransition::Publish, WorkflowState::Approved)
            | (WorkflowTransition::Publish, WorkflowState::Scheduled) => {
                Some(WorkflowState::Published)
            }
            (WorkflowTransition::Archive, WorkflowState::Published) => {
                Some(WorkflowState::Archived)
            }
            (WorkflowTransition::Archive, _) => Some(WorkflowState::Archived),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_transitions() {
        assert_eq!(
            WorkflowState::Draft.transition(WorkflowTransition::SubmitForReview),
            Some(WorkflowState::InReview)
        );
        assert_eq!(
            WorkflowState::InReview.transition(WorkflowTransition::Approve),
            Some(WorkflowState::Approved)
        );
        assert_eq!(
            WorkflowState::Approved.transition(WorkflowTransition::Schedule),
            Some(WorkflowState::Scheduled)
        );
        assert_eq!(
            WorkflowState::Scheduled.transition(WorkflowTransition::Publish),
            Some(WorkflowState::Published)
        );
    }

    #[test]
    fn test_invalid_transitions() {
        assert_eq!(
            WorkflowState::Draft.transition(WorkflowTransition::Publish),
            None
        );
        assert_eq!(
            WorkflowState::Published.transition(WorkflowTransition::SubmitForReview),
            None
        );
    }

    #[test]
    fn test_default_state() {
        assert_eq!(WorkflowState::default(), WorkflowState::Draft);
    }
}
