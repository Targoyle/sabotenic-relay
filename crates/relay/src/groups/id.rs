use std::borrow::Borrow;
use std::fmt::{self, Display, Formatter};
use std::sync::Arc;

use super::GroupRefusal;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct GroupId(Arc<str>);

impl GroupId {
    pub fn new(text: &str, max_bytes: usize) -> Result<Self, GroupRefusal> {
        let has_length = (1..=max_bytes).contains(&text.len());
        if !has_length || text.chars().any(char::is_control) {
            return Err(GroupRefusal::InvalidGroupId { max_bytes });
        }
        Ok(Self(text.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for GroupId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl Display for GroupId {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
