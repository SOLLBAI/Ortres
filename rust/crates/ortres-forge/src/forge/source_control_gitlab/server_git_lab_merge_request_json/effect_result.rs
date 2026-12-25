#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabMergeRequestJson.ts` lines 3–5.
//!
//! The slice imports the Effect `Cause`, `Exit`, and `Result` modules. Rust has
//! no lazy Effect runtime, so these become the small synchronous primitives the
//! file's decode paths use: `Result` (success/failure value), `Exit` (completed
//! outcome of a computation), and `Cause` (typed failure vs defect vs interrupt
//! inspection). Part 1 (`mod.rs`, #2139) holds the shared raw schemas; later
//! parts reuse these primitives.

/// `Cause<A>`: a typed failure, a defect (die), or an interrupt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause<E> {
    Fail(E),
    Die(String),
    Interrupt,
}

impl<E> Cause<E> {
    pub fn fail(error: E) -> Self {
        Self::Fail(error)
    }

    pub fn die(message: &str) -> Self {
        Self::Die(message.to_string())
    }

    pub fn interrupt() -> Self {
        Self::Interrupt
    }

    /// `Cause.failureOption`: the typed failure, if any.
    pub fn failure_option(&self) -> Option<&E> {
        match self {
            Self::Fail(error) => Some(error),
            _ => None,
        }
    }

    /// `Cause.dieOption`: the defect message, if any.
    pub fn die_option(&self) -> Option<&str> {
        match self {
            Self::Die(message) => Some(message.as_str()),
            _ => None,
        }
    }

    /// `Cause.hasInterrupts`: whether this cause interrupted.
    pub fn has_interrupts(&self) -> bool {
        matches!(self, Self::Interrupt)
    }

    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Fail(_))
    }

    pub fn is_die(&self) -> bool {
        matches!(self, Self::Die(_))
    }

    pub fn is_interrupt(&self) -> bool {
        matches!(self, Self::Interrupt)
    }
}

impl<E: std::fmt::Display> std::fmt::Display for Cause<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fail(error) => formatter.write_str(&error.to_string()),
            Self::Die(message) => formatter.write_str(message),
            Self::Interrupt => formatter.write_str("interrupted"),
        }
    }
}

/// `Exit<A, E>`: a computation that succeeded or failed with a `Cause`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit<A, E> {
    Success(A),
    Failure(Cause<E>),
}

impl<A, E> Exit<A, E> {
    pub fn succeed(value: A) -> Self {
        Self::Success(value)
    }

    pub fn fail(error: E) -> Self {
        Self::Failure(Cause::Fail(error))
    }

    pub fn die(message: &str) -> Self {
        Self::Failure(Cause::Die(message.to_string()))
    }

    pub fn interrupt() -> Self {
        Self::Failure(Cause::Interrupt)
    }

    /// `Exit.isSuccess`.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success(_))
    }

    /// `Exit.isFailure`.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failure(_))
    }

    pub fn value(self) -> Option<A> {
        match self {
            Self::Success(value) => Some(value),
            Self::Failure(_) => None,
        }
    }

    pub fn cause(self) -> Option<Cause<E>> {
        match self {
            Self::Success(_) => None,
            Self::Failure(cause) => Some(cause),
        }
    }
}

/// `Result<A, E>`: a synchronous success or typed failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Result<A, E> {
    Success(A),
    Failure(E),
}

impl<A, E> Result<A, E> {
    pub fn succeed(value: A) -> Self {
        Self::Success(value)
    }

    pub fn fail(error: E) -> Self {
        Self::Failure(error)
    }

    /// `Result.fromExit`: converts an `Exit` into a `Result`, keeping the cause's typed failure.
    /// Non-typed causes (die/interrupt) have no typed failure to keep; they are reported by the
    /// caller via `Exit::cause` instead (the TS decode paths only call this after `isSuccess`/`isFailure` guards).
    pub fn from_exit(exit: Exit<A, E>) -> Option<Self> {
        match exit {
            Exit::Success(value) => Some(Self::Success(value)),
            Exit::Failure(Cause::Fail(error)) => Some(Self::Failure(error)),
            Exit::Failure(_) => None,
        }
    }

    /// `Result.isSuccess`.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success(_))
    }

    /// `Result.isFailure`.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failure(_))
    }

    pub fn value(self) -> Option<A> {
        match self {
            Self::Success(value) => Some(value),
            Self::Failure(_) => None,
        }
    }

    pub fn failure(self) -> Option<E> {
        match self {
            Self::Success(_) => None,
            Self::Failure(error) => Some(error),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS decode-path cases (slice): Result/Exit/Cause inspection patterns
    #[test]
    fn result_inspection_matches_ts_patterns() {
        let ok: Result<i64, String> = Result::succeed(42);
        assert!(ok.is_success());
        assert!(!ok.is_failure());
        assert_eq!(ok.value(), Some(42));
        let bad: Result<i64, String> = Result::fail("nope".to_string());
        assert!(bad.is_failure());
        assert_eq!(bad.failure().as_deref(), Some("nope"));
    }

    #[test]
    fn exit_conversion_and_cause_inspection() {
        let exit: Exit<i64, String> = Exit::succeed(7);
        assert!(exit.is_success());
        assert_eq!(Result::from_exit(exit).expect("typed").value(), Some(7));

        let failed: Exit<i64, String> = Exit::fail("bad".to_string());
        assert!(failed.is_failure());
        let cause = failed.cause().expect("cause");
        assert_eq!(cause.failure_option().map(String::as_str), Some("bad"));
        assert_eq!(cause.die_option(), None);
        assert!(!cause.has_interrupts());

        let died: Exit<i64, String> = Exit::die("boom");
        let cause = died.cause().expect("cause");
        assert_eq!(cause.die_option(), Some("boom"));
        assert!(cause.is_die());

        let interrupted: Exit<i64, String> = Exit::interrupt();
        let cause = interrupted.cause().expect("cause");
        assert!(cause.has_interrupts());
        assert!(cause.is_interrupt());
        assert_eq!(cause.failure_option(), None);
    }
}
