//! Pricing extension point.
//!
//! The kernel owns no pricing rules, taxes or currencies. A product may plug a [`QuoteProvider`]
//! into [`crate::BookingService::with_quote_provider`]; the kernel calls it before persisting a
//! hold, a direct booking or a reschedule and stores the returned opaque [`QuoteSnapshot`] on the
//! hold/booking (and in emitted events). Confirming a hold carries its quote snapshot over to the
//! booking.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::booking::AllocationRequest;
use crate::error::Error;
use crate::ids::{BookingId, TenantId};

/// Opaque, caller-defined quote snapshot (e.g. amount, currency, tax breakdown). Any JSON value
/// is accepted; the kernel only stores, returns and emits it verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct QuoteSnapshot(Value);

impl QuoteSnapshot {
    pub fn new(value: Value) -> Self {
        Self(value)
    }

    pub fn value(&self) -> &Value {
        &self.0
    }

    pub fn into_value(self) -> Value {
        self.0
    }
}

impl From<Value> for QuoteSnapshot {
    fn from(value: Value) -> Self {
        Self(value)
    }
}

/// Input passed to a [`QuoteProvider`].
///
/// `booking_id` is `Some` when the quote is being recomputed for a reschedule; on creation it is
/// `None`. `metadata` is the opaque request metadata for holds/direct bookings, or the existing
/// booking metadata for reschedules. For holds confirmed later, the hold's metadata was the one
/// passed when the quote was requested.
#[derive(Debug, Clone, PartialEq)]
pub struct QuoteRequest {
    pub tenant_id: TenantId,
    pub booking_id: Option<BookingId>,
    pub allocations: Vec<AllocationRequest>,
    pub metadata: Value,
}

/// Caller-supplied pricing adapter.
///
/// Return `Err(Error::QuoteRejected(message))` to refuse the operation (the hold/booking/
/// reschedule is not persisted and no event is emitted). The provider is called before the write
/// transaction; capacity and scheduling rules are still enforced by the kernel afterwards.
#[async_trait]
pub trait QuoteProvider: Send + Sync {
    async fn quote(&self, request: QuoteRequest) -> Result<QuoteSnapshot, Error>;
}
