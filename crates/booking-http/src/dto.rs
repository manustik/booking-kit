//! HTTP request/response shapes. Core domain types are reused directly in JSON responses.

use booking_core::{
    AllocationRequest, AvailabilityQuery, AvailabilityResult, OutboxEvent, Resource, ResourceId,
    ResourcePolicy, ScheduleException, Slot, Timestamp, WeeklyWindow,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

pub(crate) fn default_metadata() -> Value {
    serde_json::json!({})
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateResourceRequest {
    #[schema(value_type = String, example = "staff")]
    pub kind: String,
    pub name: String,
    #[serde(default)]
    #[schema(value_type = Object)]
    pub policy: ResourcePolicy,
    #[serde(default = "default_metadata")]
    #[schema(value_type = Object)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateResourceRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    #[schema(value_type = Object)]
    pub policy: Option<ResourcePolicy>,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    #[schema(value_type = Object)]
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ScheduleRequest {
    pub timezone: String,
    #[serde(default)]
    #[schema(value_type = Vec<Object>)]
    pub windows: Vec<WeeklyWindow>,
    #[serde(default)]
    #[schema(value_type = Vec<Object>)]
    pub exceptions: Vec<ScheduleException>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct SlotQueryRequest {
    #[schema(value_type = Vec<String>)]
    pub resource_ids: Vec<ResourceId>,
    #[schema(value_type = String)]
    pub from: Timestamp,
    #[schema(value_type = String)]
    pub to: Timestamp,
    pub duration_ms: u64,
    pub step_ms: u64,
    #[serde(default)]
    pub units: Option<u32>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct AvailabilityCheckRequest {
    #[schema(value_type = Vec<Object>)]
    pub items: Vec<AvailabilityQuery>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateHoldRequest {
    #[schema(value_type = Vec<Object>)]
    pub allocations: Vec<AllocationRequest>,
    #[serde(default)]
    pub ttl_ms: Option<u64>,
    #[serde(default)]
    pub allow_outside_schedule: bool,
    #[serde(default = "default_metadata")]
    #[schema(value_type = Object)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ConfirmHoldRequest {
    #[serde(default = "default_metadata")]
    #[schema(value_type = Object)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateBookingRequest {
    #[schema(value_type = Vec<Object>)]
    pub allocations: Vec<AllocationRequest>,
    #[serde(default)]
    pub allow_outside_schedule: bool,
    #[serde(default = "default_metadata")]
    #[schema(value_type = Object)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RescheduleBookingRequest {
    #[schema(value_type = Vec<Object>)]
    pub allocations: Vec<AllocationRequest>,
    #[serde(default)]
    pub allow_outside_schedule: bool,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct CancelBookingRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceListResponse {
    pub items: Vec<Resource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotsResponse {
    pub slots: Vec<Slot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AvailabilityCheckResponse {
    pub results: Vec<AvailabilityResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageResponse<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventsResponse {
    pub events: Vec<OutboxEvent>,
    pub next_after: Option<i64>,
}
