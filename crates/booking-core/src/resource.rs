//! Resources: the things that can be booked, and their policy.

use crate::error::ValidationError;
use crate::ids::{ResourceId, TenantId};
use crate::serde_util;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::num::NonZeroU32;
use std::time::Duration;

pub const MAX_CAPACITY: u32 = 100_000;
pub const MAX_BUFFER_MS: i64 = 7 * 24 * 60 * 60 * 1000;
pub const MAX_METADATA_BYTES: usize = 16 * 1024;
pub const MAX_RESOURCE_NAME_CHARS: usize = 120;
pub const MAX_KIND_BYTES: usize = 32;

/// Free-form lowercase slug (`room`, `table`, `staff`, `court`, ...).
/// The kernel only uses it for filtering; it never branches on its value.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct ResourceKind(String);

impl<'de> Deserialize<'de> for ResourceKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}

impl ResourceKind {
    /// Creates and validates a resource kind slug.
    pub fn new(raw: impl Into<String>) -> Result<Self, ValidationError> {
        let value = raw.into();
        let bytes = value.as_bytes();
        if bytes.is_empty() || bytes.len() > MAX_KIND_BYTES {
            return Err(ValidationError::new(
                "kind",
                format!("must be 1..={MAX_KIND_BYTES} characters"),
            ));
        }
        if !bytes[0].is_ascii_lowercase() {
            return Err(ValidationError::new(
                "kind",
                "must start with a lowercase ASCII letter",
            ));
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
        {
            return Err(ValidationError::new(
                "kind",
                "only lowercase ASCII letters, digits, '_' and '-' are allowed",
            ));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for ResourceKind {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

fn default_capacity() -> NonZeroU32 {
    NonZeroU32::MIN
}

/// Capacity and timing rules attached to a resource.
///
/// In JSON, durations are integer milliseconds and use the `_ms` suffix. Omitted fields take
/// their defaults (`capacity = 1`, zero buffers, no duration/advance bounds); explicit values are
/// always validated and never clamped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourcePolicy {
    #[serde(default = "default_capacity")]
    pub capacity: NonZeroU32,

    #[serde(default, rename = "buffer_before_ms", with = "serde_util::duration_ms")]
    pub buffer_before: Duration,

    #[serde(default, rename = "buffer_after_ms", with = "serde_util::duration_ms")]
    pub buffer_after: Duration,

    #[serde(
        default,
        rename = "min_duration_ms",
        with = "serde_util::option_duration_ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_duration: Option<Duration>,

    #[serde(
        default,
        rename = "max_duration_ms",
        with = "serde_util::option_duration_ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_duration: Option<Duration>,

    #[serde(
        default,
        rename = "min_advance_ms",
        with = "serde_util::option_duration_ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_advance: Option<Duration>,

    #[serde(
        default,
        rename = "max_advance_ms",
        with = "serde_util::option_duration_ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_advance: Option<Duration>,
}

impl Default for ResourcePolicy {
    fn default() -> Self {
        Self {
            capacity: NonZeroU32::MIN,
            buffer_before: Duration::ZERO,
            buffer_after: Duration::ZERO,
            min_duration: None,
            max_duration: None,
            min_advance: None,
            max_advance: None,
        }
    }
}

impl ResourcePolicy {
    /// Validates every policy constraint. Never clamps silently.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.capacity.get() > MAX_CAPACITY {
            return Err(ValidationError::new(
                "policy.capacity",
                format!("must be between 1 and {MAX_CAPACITY}"),
            ));
        }
        let buffer_before_ms = policy_duration_ms(self.buffer_before, "policy.buffer_before_ms")?;
        let buffer_after_ms = policy_duration_ms(self.buffer_after, "policy.buffer_after_ms")?;
        if buffer_before_ms > MAX_BUFFER_MS {
            return Err(ValidationError::new(
                "policy.buffer_before_ms",
                format!("must not exceed {MAX_BUFFER_MS} ms"),
            ));
        }
        if buffer_after_ms > MAX_BUFFER_MS {
            return Err(ValidationError::new(
                "policy.buffer_after_ms",
                format!("must not exceed {MAX_BUFFER_MS} ms"),
            ));
        }

        if let Some(min) = self.min_duration {
            if min.is_zero() {
                return Err(ValidationError::new(
                    "policy.min_duration_ms",
                    "must be greater than zero",
                ));
            }
            policy_duration_ms(min, "policy.min_duration_ms")?;
        }
        if let Some(max) = self.max_duration {
            if max.is_zero() {
                return Err(ValidationError::new(
                    "policy.max_duration_ms",
                    "must be greater than zero",
                ));
            }
            policy_duration_ms(max, "policy.max_duration_ms")?;
        }
        if let (Some(min), Some(max)) = (self.min_duration, self.max_duration)
            && max < min
        {
            return Err(ValidationError::new(
                "policy.max_duration_ms",
                "must be greater than or equal to policy.min_duration_ms",
            ));
        }

        for (value, field) in [
            (self.min_advance, "policy.min_advance_ms"),
            (self.max_advance, "policy.max_advance_ms"),
        ] {
            if let Some(duration) = value {
                policy_duration_ms(duration, field)?;
            }
        }
        if let (Some(min), Some(max)) = (self.min_advance, self.max_advance)
            && max < min
        {
            return Err(ValidationError::new(
                "policy.max_advance_ms",
                "must be greater than or equal to policy.min_advance_ms",
            ));
        }
        Ok(())
    }

    /// Validated capacity as `u32`.
    pub fn capacity_u32(&self) -> u32 {
        self.capacity.get()
    }
}

/// Converts a policy duration to `i64` milliseconds with a field-scoped error.
pub(crate) fn policy_duration_ms(duration: Duration, field: &str) -> Result<i64, ValidationError> {
    crate::time::duration_to_ms(duration, field)
}

/// A bookable resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    pub id: ResourceId,
    pub tenant_id: TenantId,
    pub kind: ResourceKind,
    pub name: String,
    pub policy: ResourcePolicy,
    pub active: bool,
    /// Opaque product metadata (JSON object, at most 16 KiB). Never interpreted by the kernel.
    pub metadata: Value,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Validates a resource display name.
pub(crate) fn validate_name(name: &str) -> Result<(), ValidationError> {
    if name.trim().is_empty() {
        return Err(ValidationError::new("name", "must not be empty"));
    }
    if name.chars().count() > MAX_RESOURCE_NAME_CHARS {
        return Err(ValidationError::new(
            "name",
            format!("must be at most {MAX_RESOURCE_NAME_CHARS} characters"),
        ));
    }
    Ok(())
}

/// Validates that opaque metadata is a JSON object within the size limit.
pub(crate) fn validate_metadata(metadata: &Value) -> Result<(), ValidationError> {
    if !metadata.is_object() {
        return Err(ValidationError::new("metadata", "must be a JSON object"));
    }
    let size = metadata.to_string().len();
    if size > MAX_METADATA_BYTES {
        return Err(ValidationError::new(
            "metadata",
            format!("serialized size must not exceed {MAX_METADATA_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// Filter for listing resources.
#[derive(Debug, Clone)]
pub struct ResourceFilter {
    pub tenant_id: TenantId,
    pub kind: Option<ResourceKind>,
    pub active: Option<bool>,
}
