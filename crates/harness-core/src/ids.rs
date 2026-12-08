use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{HarnessError, Result};

fn validate_slug_id(raw: &str, label: &str, max_len: usize) -> Result<()> {
    if raw.is_empty() || raw.len() > max_len {
        return Err(HarnessError::Validation(format!(
            "{label} must be 1..={max_len} chars, got len {}",
            raw.len()
        )));
    }
    if raw.contains("..") || raw.contains('/') || raw.contains('\\') || raw.contains('\0') {
        return Err(HarnessError::Validation(format!(
            "{label} contains forbidden path/control characters: {raw:?}"
        )));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(HarnessError::Validation(format!(
            "{label} must contain only ASCII alphanumeric, '-' or '_': {raw:?}"
        )));
    }
    Ok(())
}

fn validate_prefixed_num_id(raw: &str, prefix: &str, label: &str) -> Result<()> {
    let Some(rest) = raw.strip_prefix(prefix) else {
        return Err(HarnessError::Validation(format!(
            "{label} must start with '{prefix}': {raw:?}"
        )));
    };
    if rest.len() < 3 || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HarnessError::Validation(format!(
            "{label} suffix must be at least 3 ASCII digits: {raw:?}"
        )));
    }
    Ok(())
}

macro_rules! slug_id {
    ($name:ident, $label:expr, $max_len:expr) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self> {
                let s = value.into();
                validate_slug_id(&s, $label, $max_len)?;
                Ok(Self(s))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = HarnessError;

            fn from_str(s: &str) -> Result<Self> {
                Self::new(s)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                let s = String::deserialize(deserializer)?;
                Self::new(s).map_err(serde::de::Error::custom)
            }
        }
    };
}

macro_rules! prefixed_num_id {
    ($name:ident, $prefix:expr, $label:expr) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self> {
                let s = value.into();
                validate_prefixed_num_id(&s, $prefix, $label)?;
                Ok(Self(s))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = HarnessError;

            fn from_str(s: &str) -> Result<Self> {
                Self::new(s)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                let s = String::deserialize(deserializer)?;
                Self::new(s).map_err(serde::de::Error::custom)
            }
        }
    };
}

slug_id!(ProjectId, "ProjectId", 64);
slug_id!(PlanId, "PlanId", 64);
slug_id!(RunId, "RunId", 64);
slug_id!(AttemptId, "AttemptId", 64);
slug_id!(ApprovalId, "ApprovalId", 64);
slug_id!(LeaseId, "LeaseId", 64);
slug_id!(SessionId, "SessionId", 64);
slug_id!(ArtifactId, "ArtifactId", 64);
slug_id!(OperationId, "OperationId", 96);
slug_id!(DefectId, "DefectId", 64);

prefixed_num_id!(TicketId, "TKT-", "TicketId");
prefixed_num_id!(RequirementId, "REQ-", "RequirementId");
prefixed_num_id!(AcceptanceId, "AC-", "AcceptanceId");

/// Lowercase 64-character SHA-256 hex digest.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha256Digest(String);

impl Sha256Digest {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let s = value.into();
        if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(HarnessError::Validation(format!(
                "Sha256Digest must be 64 lowercase hex chars, got {s:?}"
            )));
        }
        Ok(Self(s))
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(bytes);
        Self(hex::encode(digest))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Sha256Digest {
    type Err = HarnessError;

    fn from_str(s: &str) -> Result<Self> {
        Self::new(s)
    }
}

impl Serialize for Sha256Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Sha256Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::new(s).map_err(serde::de::Error::custom)
    }
}

/// Git commit SHA (7..=40 lowercase hex characters).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GitSha(String);

impl GitSha {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let s = value.into();
        if !(7..=40).contains(&s.len())
            || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(HarnessError::Validation(format!(
                "GitSha must be 7..=40 lowercase hex chars, got {s:?}"
            )));
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GitSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for GitSha {
    type Err = HarnessError;

    fn from_str(s: &str) -> Result<Self> {
        Self::new(s)
    }
}

impl Serialize for GitSha {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for GitSha {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::new(s).map_err(serde::de::Error::custom)
    }
}
