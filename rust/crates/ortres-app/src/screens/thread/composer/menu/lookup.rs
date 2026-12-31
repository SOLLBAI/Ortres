//! A question to the server that follows what the user types.

/// Waits for typing to pause, asks, and keeps the last answer until the next arrives.
pub struct Lookup<T, A> {
    target: Option<T>,
    /// When the target changed, until the question goes out.
    changed_at: Option<i64>,
    latest: Option<(T, A)>,
    failure: Option<String>,
}

impl<T, A> Default for Lookup<T, A> {
    fn default() -> Self {
        Self {
            target: None,
            changed_at: None,
            latest: None,
            failure: None,
        }
    }
}

impl<T: Clone + PartialEq, A> Lookup<T, A> {
    /// Asks for `target` from now on. With `now`, only once it stayed the same for a while.
    pub fn aim(&mut self, target: Option<T>, now: Option<i64>) {
        if self.target == target {
            return;
        }
        self.failure = None;
        self.changed_at = target.is_some().then(|| now.unwrap_or(i64::MIN / 2));
        self.target = target;
    }

    pub fn target(&self) -> Option<&T> {
        self.target.as_ref()
    }

    /// The question to send now, or how long until it is due.
    pub fn due(&mut self, delay: i64, now: i64) -> Result<Option<T>, i64> {
        let Some(changed_at) = self.changed_at else {
            return Ok(None);
        };
        let wait = changed_at + delay - now;
        if wait > 0 {
            return Err(wait);
        }
        self.changed_at = None;
        Ok(self.target.clone())
    }

    /// Returns whether it answers the current question.
    pub fn answer(&mut self, target: T, result: Result<A, String>) -> bool {
        if self.target.as_ref() != Some(&target) {
            return false;
        }
        match result {
            Ok(answer) => self.latest = Some((target, answer)),
            Err(failure) => self.failure = Some(failure),
        }
        true
    }

    pub fn latest(&self) -> Option<&(T, A)> {
        self.latest.as_ref()
    }

    /// The answer to the current question.
    pub fn current(&self) -> Option<&A> {
        let (target, answer) = self.latest.as_ref()?;
        (Some(target) == self.target.as_ref()).then_some(answer)
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    pub fn is_waiting(&self) -> bool {
        self.target.is_some() && self.failure.is_none() && self.current().is_none()
    }
}
