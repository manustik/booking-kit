//! Strongly typed identifiers. All entity ids are UUIDv7 (time-ordered).

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

macro_rules! uuid_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// Generates a new UUIDv7 identifier.
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }

            /// Wraps an existing UUID.
            pub const fn from_uuid(value: Uuid) -> Self {
                Self(value)
            }

            /// Returns the underlying UUID.
            pub const fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Ok(Self(Uuid::from_str(s)?))
            }
        }

        impl From<Uuid> for $name {
            fn from(value: Uuid) -> Self {
                Self(value)
            }
        }
    };
}

uuid_id!(
    /// Isolation boundary. Every resource, hold, booking and event belongs to one tenant.
    TenantId
);
uuid_id!(
    /// Identifies a bookable resource.
    ResourceId
);
uuid_id!(
    /// Identifies a hold.
    HoldId
);
uuid_id!(
    /// Identifies a booking.
    BookingId
);
uuid_id!(
    /// Identifies an outbox event.
    EventId
);

/// Monotonic sequence number of an outbox event, assigned by the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventSeq(i64);

impl EventSeq {
    pub const fn new(value: i64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> i64 {
        self.0
    }
}

impl fmt::Display for EventSeq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Source of entity identifiers. Inject a deterministic generator in tests.
pub trait IdGenerator: Send + Sync {
    fn resource_id(&self) -> ResourceId;
    fn hold_id(&self) -> HoldId;
    fn booking_id(&self) -> BookingId;
    fn event_id(&self) -> EventId;
}

/// Default generator: time-ordered UUIDv7.
#[derive(Debug, Clone, Copy, Default)]
pub struct UuidV7Generator;

impl IdGenerator for UuidV7Generator {
    fn resource_id(&self) -> ResourceId {
        ResourceId::new()
    }

    fn hold_id(&self) -> HoldId {
        HoldId::new()
    }

    fn booking_id(&self) -> BookingId {
        BookingId::new()
    }

    fn event_id(&self) -> EventId {
        EventId::new()
    }
}
