//! What a check has to say: problems, and what it could not prove.

use serde::Serialize;

use crate::{pattern, text};

/// Items kept with one remark. The count is always exact.
const MAX_ITEMS: usize = 1000;

/// A problem, or something that stays unproven.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Remark {
    /// A fixed word for programs that read the report.
    pub(crate) kind: &'static str,
    pub(crate) message: String,
    pub(crate) count: u64,
    pub(crate) items: Vec<Item>,
    /// The option that accepts it from now on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) accept: Option<&'static str>,
    /// Whether --quiet tells it though all is right: no later run can prove it
    /// unless somebody acts, or it is seen only once.
    #[serde(skip)]
    pub(crate) is_told: bool,
}

/// One path, or one name of something else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Item {
    /// The name as it is, apart from bytes that are not UTF-8.
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<String>,
    /// A pattern for the name, when the name itself is none that matches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pattern: Option<String>,
}

impl Item {
    pub(crate) fn new(name: impl AsRef<[u8]>) -> Self {
        let name = name.as_ref();
        Self {
            name: text::replaced(name, "\u{fffd}").into_owned(),
            detail: None,
            pattern: Some(pattern::of(name)).filter(|pattern| pattern.as_bytes() != name),
        }
    }

    pub(crate) fn with(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

impl Remark {
    pub(crate) fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            count: 1,
            items: Vec::new(),
            accept: None,
            is_told: false,
        }
    }

    /// A remark about several things, with their number at the end of the
    /// message.
    pub(crate) fn about(
        kind: &'static str,
        message: &str,
        items: impl IntoIterator<Item = Item>,
    ) -> Self {
        let mut remark = Self::new(kind, String::new());
        remark.count = 0;
        for item in items {
            remark.count += 1;
            if remark.items.len() < MAX_ITEMS {
                remark.items.push(item);
            }
        }
        remark.message = format!("{message}: {}", remark.count);
        remark
    }

    pub(crate) fn accepted_by(mut self, option: &'static str) -> Self {
        self.accept = Some(option);
        self
    }

    pub(crate) fn told(mut self) -> Self {
        self.is_told = true;
        self
    }

    pub(crate) fn counted(mut self, count: u64) -> Self {
        self.count = count;
        self
    }
}
