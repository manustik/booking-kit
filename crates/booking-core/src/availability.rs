//! Availability queries: slot search, exact batch checks and pure helpers.

use crate::error::{Error, ValidationError};
use crate::ids::{ResourceId, TenantId};
use crate::resource::{Resource, policy_duration_ms};
use crate::schedule::{
    MAX_SLOT_CANDIDATES_PER_WINDOW, Schedule, resolve_raw_windows, resolve_schedule_windows,
};
use crate::serde_util;
use crate::store::AllocationRow;
use crate::time::{TimeRange, add_ms, duration_to_ms, sub_ms};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::time::Duration;

fn default_units() -> NonZeroU32 {
    NonZeroU32::MIN
}

/// Query for fixed-duration slot search (`find_slots`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotQuery {
    pub tenant_id: TenantId,
    pub resource_ids: Vec<ResourceId>,
    pub from: Timestamp,
    pub to: Timestamp,
    #[serde(rename = "duration_ms", with = "serde_util::duration_ms")]
    pub duration: Duration,
    #[serde(rename = "step_ms", with = "serde_util::duration_ms")]
    pub step: Duration,
    #[serde(default = "default_units")]
    pub units: NonZeroU32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// A candidate booking window returned by `find_slots`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    pub resource_id: ResourceId,
    pub start: Timestamp,
    pub end: Timestamp,
    /// Free units over the candidate's blocked interval (always `>= requested units`).
    pub remaining_units: u32,
}

/// One exact-interval availability query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailabilityQuery {
    pub resource_id: ResourceId,
    pub during: TimeRange,
    #[serde(default = "default_units")]
    pub units: NonZeroU32,
}

/// Why an exact interval is not bookable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UnavailableReason {
    ScheduleMissing,
    ResourceInactive,
    OutsideSchedule,
    DurationNotAllowed,
    AdvanceViolation,
    InsufficientCapacity,
}

/// Result of one exact-interval availability query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailabilityResult {
    pub resource_id: ResourceId,
    pub during: TimeRange,
    pub units: NonZeroU32,
    pub available: bool,
    pub remaining_units: u32,
    pub reason: Option<UnavailableReason>,
}

/// Peak concurrent units of `rows` inside `window` (half-open intervals).
///
/// Rows whose blocked interval only touches the boundary do not overlap it.
pub fn peak_usage(rows: &[AllocationRow], window: TimeRange) -> u32 {
    let mut events: Vec<(i64, i64)> = Vec::with_capacity(rows.len() * 2);
    for row in rows {
        let start = row.blocked.start.max(window.start);
        let end = row.blocked.end.min(window.end);
        if start < end {
            let units = i64::from(row.units.get());
            events.push((start.as_millisecond(), units));
            events.push((end.as_millisecond(), -units));
        }
    }
    // At the same instant, ends (-) sort before starts (+): half-open ranges do not overlap.
    events.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut current: i64 = 0;
    let mut peak: i64 = 0;
    for (_, delta) in events {
        current += delta;
        if current > peak {
            peak = current;
        }
    }
    u32::try_from(peak.max(0)).unwrap_or(u32::MAX)
}

/// Checks the resource's `min_duration` / `max_duration` policy.
pub(crate) fn check_duration(resource: &Resource, duration_ms: i64) -> Result<(), Error> {
    let policy = &resource.policy;
    if let Some(min) = policy.min_duration {
        let min_ms = policy_duration_ms(min, "policy.min_duration_ms")?;
        if duration_ms < min_ms {
            return Err(Error::DurationNotAllowed(resource.id));
        }
    }
    if let Some(max) = policy.max_duration {
        let max_ms = policy_duration_ms(max, "policy.max_duration_ms")?;
        if duration_ms > max_ms {
            return Err(Error::DurationNotAllowed(resource.id));
        }
    }
    Ok(())
}

/// Whether `start` satisfies the resource's `min_advance` / `max_advance` policy at `now`.
pub(crate) fn advance_allowed(
    resource: &Resource,
    start: Timestamp,
    now: Timestamp,
) -> Result<bool, ValidationError> {
    let policy = &resource.policy;
    let start_ms = start.as_millisecond();
    let now_ms = now.as_millisecond();
    if let Some(min) = policy.min_advance {
        let min_ms = policy_duration_ms(min, "policy.min_advance_ms")?;
        if start_ms < now_ms.saturating_add(min_ms) {
            return Ok(false);
        }
    }
    if let Some(max) = policy.max_advance {
        let max_ms = policy_duration_ms(max, "policy.max_advance_ms")?;
        if start_ms > now_ms.saturating_add(max_ms) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Builds the blocked interval `[start - buffer_before, start + duration + buffer_after)`.
pub(crate) fn blocked_interval(
    resource: &Resource,
    start: Timestamp,
    duration_ms: i64,
) -> Result<TimeRange, Error> {
    let buffer_before_ms =
        policy_duration_ms(resource.policy.buffer_before, "policy.buffer_before_ms")?;
    let buffer_after_ms =
        policy_duration_ms(resource.policy.buffer_after, "policy.buffer_after_ms")?;
    let blocked_start = sub_ms(start, buffer_before_ms).ok_or_else(|| {
        ValidationError::new("during", "blocked interval is outside the supported range")
    })?;
    let total_ms = duration_ms
        .checked_add(buffer_after_ms)
        .ok_or_else(|| ValidationError::new("during", "blocked interval is too large"))?;
    let blocked_end = add_ms(start, total_ms).ok_or_else(|| {
        ValidationError::new("during", "blocked interval is outside the supported range")
    })?;
    Ok(TimeRange::new(blocked_start, blocked_end)?)
}

/// Generates sorted slots for a single resource.
#[allow(clippy::too_many_arguments)]
pub(crate) fn slots_for_resource(
    resource: &Resource,
    schedule: &Schedule,
    rows: &[AllocationRow],
    from: Timestamp,
    to: Timestamp,
    duration_ms: i64,
    step_ms: i64,
    units: u32,
    limit: usize,
    now: Timestamp,
) -> Result<Vec<Slot>, Error> {
    check_duration(resource, duration_ms)?;
    let raw_windows = resolve_raw_windows(schedule, from, to)?;
    let tz = TimeZone::get(&schedule.timezone).map_err(|_| {
        ValidationError::new("timezone", "must be a valid IANA time zone identifier")
    })?;

    let step_ns = i128::from(step_ms)
        .checked_mul(1_000_000)
        .filter(|value| *value > 0)
        .ok_or_else(|| ValidationError::new("step_ms", "step is out of range"))?;
    let from_ms = from.as_millisecond();
    let to_ms = to.as_millisecond();
    let mut candidate_starts: BTreeSet<i64> = BTreeSet::new();

    for window in raw_windows {
        let anchor_ns = TimeZone::UTC
            .to_timestamp(window.civil_start)
            .map_err(|_| ValidationError::new("windows", "window is outside the supported range"))?
            .as_nanosecond();
        let end_ns = TimeZone::UTC
            .to_timestamp(window.civil_end)
            .map_err(|_| ValidationError::new("windows", "window is outside the supported range"))?
            .as_nanosecond();
        if end_ns <= anchor_ns {
            continue;
        }
        let span = u128::try_from(end_ns - anchor_ns).unwrap_or(u128::MAX);
        let step_u = u128::try_from(step_ns).unwrap_or(u128::MAX);
        let iterations = span / step_u + 1;
        if iterations > MAX_SLOT_CANDIDATES_PER_WINDOW {
            return Err(ValidationError::new(
                "step_ms",
                "too many candidate slots for the requested range and step",
            )
            .into());
        }
        let mut civil_ns = anchor_ns;
        for _ in 0..iterations {
            if civil_ns >= end_ns {
                break;
            }
            let civil_ts = Timestamp::from_nanosecond(civil_ns).map_err(|_| {
                ValidationError::new("step_ms", "candidate is outside the supported range")
            })?;
            let civil_dt = TimeZone::UTC.to_datetime(civil_ts);
            let start_ts = tz
                .to_ambiguous_timestamp(civil_dt)
                .compatible()
                .map_err(|_| {
                    ValidationError::new("windows", "candidate is outside the supported range")
                })?;
            if start_ts >= window.start && start_ts < window.end {
                let start_ms = start_ts.as_millisecond();
                let end_ms = start_ms.checked_add(duration_ms);
                if start_ms >= from_ms
                    && end_ms.is_some_and(|end| end <= to_ms && end <= window.end.as_millisecond())
                {
                    candidate_starts.insert(start_ms);
                }
            }
            civil_ns = match civil_ns.checked_add(step_ns) {
                Some(next) => next,
                None => break,
            };
        }
    }

    let capacity = resource.policy.capacity.get();
    let mut slots = Vec::new();
    for start_ms in candidate_starts {
        if slots.len() >= limit {
            break;
        }
        let start = Timestamp::from_millisecond(start_ms).map_err(|_| {
            ValidationError::new("from", "timestamp is outside the supported range")
        })?;
        if !advance_allowed(resource, start, now)? {
            continue;
        }
        let end = Timestamp::from_millisecond(start_ms + duration_ms)
            .map_err(|_| ValidationError::new("to", "timestamp is outside the supported range"))?;
        let blocked = blocked_interval(resource, start, duration_ms)?;
        let peak = peak_usage(rows, blocked);
        let remaining = capacity.saturating_sub(peak);
        if remaining >= units {
            slots.push(Slot {
                resource_id: resource.id,
                start,
                end,
                remaining_units: remaining,
            });
        }
    }
    Ok(slots)
}

/// Convenience: validates and converts a `Duration` query field into milliseconds.
pub(crate) fn query_duration_ms(value: &Duration, field: &str) -> Result<i64, ValidationError> {
    let ms = duration_to_ms(*value, field)?;
    if ms <= 0 {
        return Err(ValidationError::new(field, "must be greater than zero"));
    }
    Ok(ms)
}

/// Re-exported for callers that do not need a store: resolves a schedule's windows.
pub fn resolve_windows(
    schedule: &Schedule,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<TimeRange>, Error> {
    resolve_schedule_windows(schedule, from, to)
}
