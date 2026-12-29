use serde::{Deserialize, Serialize};

/// Starts a new version gets when nothing saw how the last one ended, as after a power cut. One
/// that is seen to fail gets no other.
const MAX_STARTS: u32 = 2;

/// Which version runs next.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub current: String,
    /// Set until `current` has started once.
    #[serde(default)]
    pub trial: Option<Trial>,
    /// The last version that did not start, which is not offered again.
    #[serde(default)]
    pub failed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trial {
    /// The last version that did start.
    pub previous: String,
    pub starts: u32,
}

impl State {
    pub fn new(version: &str) -> Self {
        Self {
            current: version.to_owned(),
            trial: None,
            failed: None,
        }
    }

    /// Makes `version` the next one to start.
    pub fn install(&mut self, version: &str) {
        let running = std::mem::replace(&mut self.current, version.to_owned());
        let previous = self.trial.take().map_or(running, |trial| trial.previous);
        if previous != version {
            self.trial = Some(Trial {
                previous,
                starts: 0,
            });
        }
        if self.failed.as_deref() == Some(version) {
            self.failed = None;
        }
    }

    /// Counts a start of `current`; whether it is one to watch.
    pub fn begin_start(&mut self) -> bool {
        if self
            .trial
            .as_ref()
            .is_some_and(|trial| trial.starts >= MAX_STARTS)
        {
            self.roll_back();
        }
        let Some(trial) = &mut self.trial else {
            return false;
        };
        trial.starts += 1;
        true
    }

    /// Takes back [`Self::begin_start`] for a start that did not show whether `current` works.
    pub fn forget_start(&mut self) {
        if let Some(trial) = &mut self.trial {
            trial.starts = trial.starts.saturating_sub(1);
        }
    }

    pub fn confirm(&mut self) {
        self.trial = None;
    }

    pub fn roll_back(&mut self) {
        if let Some(trial) = self.trial.take() {
            self.failed = Some(std::mem::replace(&mut self.current, trial.previous));
        }
    }

    pub fn uses(&self, version: &str) -> bool {
        self.current == version
            || self
                .trial
                .as_ref()
                .is_some_and(|trial| trial.previous == version)
    }

    pub fn versions(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.current.as_str())
            .chain(self.trial.as_ref().map(|trial| trial.previous.as_str()))
    }
}
