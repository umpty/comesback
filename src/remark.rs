//! What a check has to say: problems, and what it could not prove.

use serde::Serialize;

/// Paths kept with one remark. The count is always exact.
const MAX_PATHS: usize = 1000;

/// A problem, or something that stays unproven.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Remark {
    /// A fixed word for programs that read the report.
    pub(crate) kind: &'static str,
    pub(crate) message: String,
    pub(crate) count: u64,
    pub(crate) paths: Vec<String>,
    /// The option that accepts it from now on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) accept: Option<&'static str>,
}

impl Remark {
    pub(crate) fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            count: 1,
            paths: Vec::new(),
            accept: None,
        }
    }

    /// A remark about paths, with their number at the end of the message.
    pub(crate) fn about(
        kind: &'static str,
        message: &str,
        paths: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut remark = Self::new(kind, String::new());
        remark.count = 0;
        for path in paths {
            remark.count += 1;
            if remark.paths.len() < MAX_PATHS {
                remark.paths.push(path);
            }
        }
        remark.message = format!("{message}: {}", remark.count);
        remark
    }

    pub(crate) fn accepted_by(mut self, option: &'static str) -> Self {
        self.accept = Some(option);
        self
    }

    pub(crate) fn counted(mut self, count: u64) -> Self {
        self.count = count;
        self
    }
}
