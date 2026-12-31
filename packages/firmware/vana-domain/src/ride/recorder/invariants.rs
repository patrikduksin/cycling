#[cfg(any(test, feature = "testing"))]
use super::OpenRide;
#[cfg(test)]
use super::{Action, Inbox};
use super::{Lifecycle, Recorder};
#[cfg(any(test, feature = "testing"))]
use crate::ride::log::Summary;

invariants! {
    pub enum Rule of recorder: Recorder {
        RecoveringDisagreesWithCatalog: "recovering disagrees with the catalog's recovery"
            if match recorder.lifecycle {
                Lifecycle::Recovering => recorder.catalog.recovery.is_none(),
                Lifecycle::Recovered(_) => recorder.catalog.recovery.is_some(),
                _ => false,
            },
        CheckpointDueWhileFullAndOpen: "a checkpoint is due while full with the ride open"
            if recorder.checkpoint_due
                && matches!(recorder.lifecycle, Lifecycle::Full { open: true, .. }),
    }
}

impl Recorder {
    pub fn outstanding_token(&self) -> Option<u32> {
        match self.lifecycle {
            Lifecycle::Preparing { token, .. } => Some(token),
            _ => self
                .lifecycle
                .done()
                .map(|result| result.token)
                .or_else(|| self.waiting().map(|(_, token)| token)),
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl Recorder {
    pub fn running() -> Self {
        Self {
            lifecycle: Lifecycle::Running {
                ride: OpenRide {
                    id: 1,
                    sequence: 1,
                    committed_ms: 0,
                    summary: Summary::started(1),
                },
                since: 0,
                next_sample: 0,
                done: None,
            },
            ..Self::default()
        }
    }

    pub fn failed() -> Self {
        Self {
            lifecycle: Lifecycle::Failed {
                open: false,
                done: None,
            },
            ..Self::default()
        }
    }

    pub fn violating(rule: Rule) -> Self {
        let mut recorder = Self::running();
        match rule {
            Rule::RecoveringDisagreesWithCatalog => recorder.lifecycle = Lifecycle::Recovering,
            Rule::CheckpointDueWhileFullAndOpen => {
                recorder.lifecycle = Lifecycle::Full {
                    open: true,
                    done: None,
                };
                recorder.checkpoint_due = true;
            }
        }
        recorder
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_rule_is_broken_by_its_own_state() {
        for rule in Rule::ALL {
            assert_eq!(Rule::of(&Recorder::violating(*rule)), Some(*rule), "{rule}");
        }
    }

    #[test]
    fn consistent_recorders_hold() {
        let in_lifecycle = |lifecycle| Recorder {
            lifecycle,
            ..Recorder::default()
        };
        let mut full_and_due = in_lifecycle(Lifecycle::Full {
            open: false,
            done: None,
        });
        full_and_due.checkpoint_due = true;
        let mut finishing = Recorder::running();
        assert!(finishing.request(Action::Finish, 1, 2));
        let consistent = [
            Recorder::default(),
            Recorder::running(),
            finishing,
            full_and_due,
            in_lifecycle(Lifecycle::Recovered(Inbox::Idle)),
            in_lifecycle(Lifecycle::Full {
                open: true,
                done: None,
            }),
        ];
        for recorder in &consistent {
            assert_eq!(Rule::of(recorder), None, "{:?}", recorder.lifecycle);
        }
    }
}
