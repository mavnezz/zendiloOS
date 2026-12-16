use std::error::Error;

/// A secondary adapter behind a port failed (database, host, agent).
///
/// Contexts treat it as opaque: they cannot recover from it, only pass it
/// on. The source chain is meant for logs, never for API clients.
#[derive(Debug, thiserror::Error)]
#[error("{what} {}", failure.words())]
pub struct PortError {
    what: &'static str,
    failure: PortFailure,
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

/// What became of the request, as far as zendiloosd can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortFailure {
    /// Not reached, no answer, or nothing that could be read.
    Unavailable,
    /// It answered, and refused the request.
    Refused,
    /// It answered that the request ran and failed.
    Failed,
    /// It answered something other than what the request expects.
    Unexpected,
}

impl PortFailure {
    fn words(self) -> &'static str {
        match self {
            Self::Unavailable => "is unavailable",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::Unexpected => "answered unexpectedly",
        }
    }
}

impl PortError {
    /// `what` names the resource in a few words, e.g. `"system information"`.
    pub fn new(what: &'static str, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::with(what, PortFailure::Unavailable, source)
    }

    /// As [`PortError::new`], for an adapter that answered: it refused, it
    /// failed, or its answer did not fit.
    pub fn with(
        what: &'static str,
        failure: PortFailure,
        source: impl Into<Box<dyn Error + Send + Sync>>,
    ) -> Self {
        Self { what, failure, source: source.into() }
    }

    pub fn what(&self) -> &'static str {
        self.what
    }

    pub fn failure(&self) -> PortFailure {
        self.failure
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_cause_as_source() {
        let error = PortError::new("system information", std::io::Error::other("no /proc"));
        assert_eq!(error.to_string(), "system information is unavailable");
        assert_eq!(error.source().unwrap().to_string(), "no /proc");
    }

    #[test]
    fn says_what_an_answer_was() {
        let cases = [
            (PortFailure::Refused, "privileged agent refused"),
            (PortFailure::Failed, "privileged agent failed"),
            (PortFailure::Unexpected, "privileged agent answered unexpectedly"),
        ];
        for (outcome, words) in cases {
            let error = PortError::with("privileged agent", outcome, "why");
            assert_eq!(error.to_string(), words);
            assert_eq!(error.failure(), outcome);
        }
    }
}
