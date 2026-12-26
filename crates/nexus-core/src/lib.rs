//! Portable identifiers for Nexus definitions. A reference is never a grant.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::{fmt, num::NonZeroU32};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidId {
    Name,
    ZeroVersion,
}

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Name => "expected a logical identifier with 1 to 128 ASCII bytes",
            Self::ZeroVersion => "version must be positive",
        })
    }
}

impl std::error::Error for InvalidId {}

/// Case-sensitive dotted name. Never interpret its text as a file or URL.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Name(String);

impl Name {
    pub fn new(value: impl Into<String>) -> Result<Self, InvalidId> {
        value.into().try_into()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Name {
    type Error = InvalidId;

    fn try_from(value: String) -> Result<Self, InvalidId> {
        if value.len() > 128
            || value.split('.').any(|part| {
                part.is_empty()
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        {
            return Err(InvalidId::Name);
        }
        Ok(Self(value))
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Nominal type identity. Two versions connect only through explicit conversion.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeId {
    pub name: Name,
    pub version: NonZeroU32,
}

impl TypeId {
    pub fn new(name: &str, version: u32) -> Result<Self, InvalidId> {
        Ok(Self {
            name: Name::new(name)?,
            version: NonZeroU32::new(version).ok_or(InvalidId::ZeroVersion)?,
        })
    }
}

/// An opaque input in a trusted resolver's namespace. Revision equality is
/// exact. There is no ordering, path lookup or implicit "latest" here.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceRef {
    pub id: Name,
    pub ty: TypeId,
    pub revision: Name,
}

impl ResourceRef {
    pub fn new(id: &str, ty: TypeId, revision: &str) -> Result<Self, InvalidId> {
        Ok(Self {
            id: Name::new(id)?,
            ty,
            revision: Name::new(revision)?,
        })
    }
}
