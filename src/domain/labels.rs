//! A label and the color the API gives it, for the Labels columns.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    pub name: String,
    /// Hex color without the leading `#`, if the API provided one.
    pub color: Option<String>,
}
