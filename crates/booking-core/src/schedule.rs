//! Weekly schedules in civil local time plus per-date exceptions.

use crate::error::{Error, ValidationError};
use crate::ids::ResourceId;
use crate::time::TimeRange;
use jiff::Timestamp;
use jiff::civil;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub const MAX_WEEKLY_WINDOWS: usize = 64;
pub const MAX_EXCEPTIONS: usize = 400;
pub const MAX_WINDOWS_PER_EXCEPTION: usize = 16;
/// Hard safety limit for one schedule resolution: at most 3660 days (about ten years).
///
/// Resolution walks the calendar day by day, so longer ranges are rejected with a validation
/// error instead of doing unbounded work.
pub const MAX_SCHEDULE_RESOLUTION_DAYS: i64 = 3660;
const MAX_SCHEDULE_RESOLUTION_MS: i64 = MAX_SCHEDULE_RESOLUTION_DAYS * 24 * 60 * 60 * 1000;
/// Upper bound on candidate starts generated for a single resolved window.
pub(crate) const MAX_SLOT_CANDIDATES_PER_WINDOW: u128 = 200_000;

/// Day of week in ISO-8601 order (Monday first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    pub const ALL: [Weekday; 7] = [
        Weekday::Monday,
        Weekday::Tuesday,
        Weekday::Wednesday,
        Weekday::Thursday,
        Weekday::Friday,
        Weekday::Saturday,
        Weekday::Sunday,
    ];

    /// Maps a Monday-zero offset (`0..=6`) to a weekday.
    pub fn from_monday_zero(index: u8) -> Option<Self> {
        Self::ALL.get(usize::from(index)).copied()
    }

    /// Monday-zero offset (`0..=6`).
    pub fn to_monday_zero(self) -> u8 {
        Self::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(0) as u8
    }
}

/// A weekly recurring local-time window on a resource schedule.
///
/// If `end > start`, the window runs on the same local date. If `end <= start`, it crosses
/// midnight into the next local date (`start == end` means a full local day).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WeeklyWindow {
    pub weekday: Weekday,
    pub start: civil::Time,
    pub end: civil::Time,
}

/// A local-time window used inside a schedule exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CivilWindow {
    pub start: civil::Time,
    pub end: civil::Time,
}

/// Replaces the weekly windows of one local date. `closed = true` means no availability;
/// `closed = false` means exactly the listed windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleException {
    pub local_date: civil::Date,
    pub closed: bool,
    pub windows: Vec<CivilWindow>,
}

/// Availability schedule of a resource. Upserted as a whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub resource_id: ResourceId,
    /// IANA time zone identifier, e.g. `Europe/Andorra`.
    pub timezone: String,
    pub windows: Vec<WeeklyWindow>,
    pub exceptions: Vec<ScheduleException>,
}

impl Schedule {
    /// Validates time zone, limits, duplicates and exception shapes.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if TimeZone::get(&self.timezone).is_err() {
            return Err(ValidationError::new(
                "timezone",
                "must be a valid IANA time zone identifier",
            ));
        }
        if self.windows.len() > MAX_WEEKLY_WINDOWS {
            return Err(ValidationError::new(
                "windows",
                format!("at most {MAX_WEEKLY_WINDOWS} weekly windows are allowed"),
            ));
        }
        let mut seen = HashSet::new();
        for window in &self.windows {
            if !seen.insert((
                window.weekday,
                window.start.to_string(),
                window.end.to_string(),
            )) {
                return Err(ValidationError::new("windows", "duplicate weekly window"));
            }
        }
        if self.exceptions.len() > MAX_EXCEPTIONS {
            return Err(ValidationError::new(
                "exceptions",
                format!("at most {MAX_EXCEPTIONS} exceptions are allowed"),
            ));
        }
        let mut dates = HashSet::new();
        for exception in &self.exceptions {
            if !dates.insert(exception.local_date) {
                return Err(ValidationError::new(
                    "exceptions",
                    "duplicate local_date in exceptions",
                ));
            }
            if exception.closed && !exception.windows.is_empty() {
                return Err(ValidationError::new(
                    "exceptions",
                    "a closed exception must not list windows",
                ));
            }
            if !exception.closed && exception.windows.is_empty() {
                return Err(ValidationError::new(
                    "exceptions",
                    "an open exception must list at least one window",
                ));
            }
            if exception.windows.len() > MAX_WINDOWS_PER_EXCEPTION {
                return Err(ValidationError::new(
                    "exceptions",
                    format!(
                        "at most {MAX_WINDOWS_PER_EXCEPTION} windows per exception are allowed"
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// A resolved window before merging: instants plus the civil start/end it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RawWindow {
    pub start: Timestamp,
    pub end: Timestamp,
    pub civil_start: civil::DateTime,
    pub civil_end: civil::DateTime,
}

impl RawWindow {
    pub(crate) fn as_range(self) -> TimeRange {
        TimeRange::new_unchecked(self.start, self.end)
    }
}

/// Resolves and merges schedule windows touching `[from, to)`.
///
/// Returned ranges are half-open instants and include the adjacent windows that touch.
/// Overlapping or touching windows are merged.
pub fn resolve_schedule_windows(
    schedule: &Schedule,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<TimeRange>, Error> {
    schedule.validate()?;
    let raw = resolve_raw_windows(schedule, from, to)?;
    let mut ranges: Vec<TimeRange> = raw.iter().map(|window| window.as_range()).collect();
    Ok(merge_ranges(&mut ranges))
}

/// Merges overlapping or touching half-open ranges into sorted continuous ranges.
pub fn merge_ranges(ranges: &mut Vec<TimeRange>) -> Vec<TimeRange> {
    ranges.sort_by(|a, b| a.start.cmp(&b.start).then(a.end.cmp(&b.end)));
    let mut merged: Vec<TimeRange> = Vec::with_capacity(ranges.len());
    for range in ranges.drain(..) {
        match merged.last_mut() {
            Some(current) if range.start <= current.end => {
                if range.end > current.end {
                    current.end = range.end;
                }
            }
            _ => merged.push(range),
        }
    }
    merged
}

/// Resolves raw schedule windows that intersect `[from, to)` without merging them.
pub(crate) fn resolve_raw_windows(
    schedule: &Schedule,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<RawWindow>, ValidationError> {
    if from >= to {
        return Err(ValidationError::new("from", "must be before to"));
    }
    let span_ms = to.as_millisecond().saturating_sub(from.as_millisecond());
    if span_ms > MAX_SCHEDULE_RESOLUTION_MS {
        return Err(ValidationError::new(
            "to",
            format!(
                "schedule resolution range must not exceed {MAX_SCHEDULE_RESOLUTION_DAYS} days"
            ),
        ));
    }
    let tz = TimeZone::get(&schedule.timezone).map_err(|_| {
        ValidationError::new("timezone", "must be a valid IANA time zone identifier")
    })?;
    let exceptions: HashMap<&civil::Date, &ScheduleException> = schedule
        .exceptions
        .iter()
        .map(|exception| (&exception.local_date, exception))
        .collect();

    let local_from = tz.to_datetime(from).date();
    let local_to = tz.to_datetime(to).date();
    let mut date = local_from.yesterday().map_err(|_| {
        ValidationError::new("from", "timestamp is outside the supported calendar range")
    })?;

    let mut resolved = Vec::new();
    loop {
        let weekly_times: Vec<(civil::Time, civil::Time)> = if let Some(exception) =
            exceptions.get(&date)
        {
            if exception.closed {
                Vec::new()
            } else {
                exception
                    .windows
                    .iter()
                    .map(|window| (window.start, window.end))
                    .collect()
            }
        } else {
            let weekday = Weekday::from_monday_zero(date.weekday().to_monday_zero_offset() as u8)
                .expect("jiff weekday is always 0..=6");
            schedule
                .windows
                .iter()
                .filter(|window| window.weekday == weekday)
                .map(|window| (window.start, window.end))
                .collect()
        };

        for (start_time, end_time) in weekly_times {
            let civil_start = civil::DateTime::from_parts(date, start_time);
            let end_date = if end_time > start_time {
                date
            } else {
                date.tomorrow().map_err(|_| {
                    ValidationError::new(
                        "windows",
                        "window is outside the supported calendar range",
                    )
                })?
            };
            let civil_end = civil::DateTime::from_parts(end_date, end_time);

            // DST policy: start prefers the earlier occurrence (compatible);
            // end prefers the later occurrence. Both shift forward across a gap.
            let start = tz
                .to_ambiguous_timestamp(civil_start)
                .compatible()
                .map_err(|_| {
                    ValidationError::new("windows", "window is outside the supported range")
                })?;
            let end = tz.to_ambiguous_timestamp(civil_end).later().map_err(|_| {
                ValidationError::new("windows", "window is outside the supported range")
            })?;
            if end <= start {
                continue;
            }
            if start < to && end > from {
                resolved.push(RawWindow {
                    start,
                    end,
                    civil_start,
                    civil_end,
                });
            }
        }

        if date >= local_to {
            break;
        }
        date = date.tomorrow().map_err(|_| {
            ValidationError::new("to", "timestamp is outside the supported calendar range")
        })?;
    }
    Ok(resolved)
}
