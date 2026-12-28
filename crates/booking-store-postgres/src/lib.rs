//! PostgreSQL store for [`booking_core`].
//!
//! Production store: transactions, row locks on resources, lazy expiry of holds and a
//! database-enforced anti-overbooking constraint (`EXCLUDE USING gist` over materialized unit
//! rows). Requires PostgreSQL 15+ and the `btree_gist` extension.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use booking_core::{
    Allocation, AllocationOwner, AllocationRow, Booking, BookingFilter, BookingId, BookingStatus,
    CivilWindow, EventId, EventKind, EventSeq, Hold, HoldId, HoldStatus, NewEvent, OutboxEvent,
    PageRequest, QuoteSnapshot, Resource, ResourceFilter, ResourceId, ResourceKind, ResourcePolicy,
    Schedule, ScheduleException, Store, StoreError, StoreTx, TenantId, TimeRange, Timestamp,
    Weekday, WeeklyWindow,
};
use jiff::civil;
use serde_json::Value;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgRow};
use sqlx::types::chrono::{DateTime, Utc};
use sqlx::{PgConnection, Postgres, QueryBuilder, Row, Transaction};
use std::collections::HashSet;
use std::num::NonZeroU32;
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

fn backend(message: impl Into<String>) -> StoreError {
    StoreError::Backend(message.into())
}

fn db_err(err: sqlx::Error) -> StoreError {
    match &err {
        sqlx::Error::Database(db) => {
            if db.is_unique_violation() || db.code().as_deref() == Some("23P01") {
                return StoreError::Conflict(db.message().to_string());
            }
            StoreError::Backend(db.message().to_string())
        }
        other => StoreError::Backend(other.to_string()),
    }
}

fn ts_to_dt(ts: Timestamp) -> Result<DateTime<Utc>, StoreError> {
    DateTime::from_timestamp_millis(ts.as_millisecond())
        .ok_or_else(|| backend("timestamp is outside the supported range"))
}

fn dt_to_ts(dt: DateTime<Utc>) -> Result<Timestamp, StoreError> {
    Timestamp::from_millisecond(dt.timestamp_millis())
        .map_err(|err| backend(format!("invalid timestamp in store: {err}")))
}

fn opt_dt_to_ts(dt: Option<DateTime<Utc>>) -> Result<Option<Timestamp>, StoreError> {
    dt.map(dt_to_ts).transpose()
}

fn duration_to_i64(duration: Duration, field: &str) -> Result<i64, StoreError> {
    i64::try_from(duration.as_millis())
        .map_err(|_| backend(format!("{field} is too large to persist")))
}

fn opt_duration_to_i64(duration: Option<Duration>, field: &str) -> Result<Option<i64>, StoreError> {
    duration
        .map(|value| duration_to_i64(value, field))
        .transpose()
}

fn ms_to_duration(ms: i64, field: &str) -> Result<Duration, StoreError> {
    let ms = u64::try_from(ms).map_err(|_| backend(format!("negative {field} in store")))?;
    Ok(Duration::from_millis(ms))
}

fn opt_ms_to_duration(ms: Option<i64>, field: &str) -> Result<Option<Duration>, StoreError> {
    ms.map(|value| ms_to_duration(value, field)).transpose()
}

fn json_to_text(value: &Value) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|err| backend(format!("json encode error: {err}")))
}

fn text_to_json(text: &str) -> Result<Value, StoreError> {
    serde_json::from_str(text).map_err(|err| backend(format!("json decode error: {err}")))
}

fn hold_status_to_str(status: HoldStatus) -> Result<&'static str, StoreError> {
    match status {
        HoldStatus::Active => Ok("active"),
        HoldStatus::Confirmed => Ok("confirmed"),
        HoldStatus::Released => Ok("released"),
        HoldStatus::Expired => Ok("expired"),
        other => Err(backend(format!("unsupported hold status: {other:?}"))),
    }
}

fn hold_status_from_str(value: &str) -> Result<HoldStatus, StoreError> {
    match value {
        "active" => Ok(HoldStatus::Active),
        "confirmed" => Ok(HoldStatus::Confirmed),
        "released" => Ok(HoldStatus::Released),
        "expired" => Ok(HoldStatus::Expired),
        other => Err(backend(format!("invalid hold status in store: {other}"))),
    }
}

fn booking_status_to_str(status: BookingStatus) -> Result<&'static str, StoreError> {
    match status {
        BookingStatus::Confirmed => Ok("confirmed"),
        BookingStatus::Cancelled => Ok("cancelled"),
        BookingStatus::Completed => Ok("completed"),
        BookingStatus::NoShow => Ok("no_show"),
        other => Err(backend(format!("unsupported booking status: {other:?}"))),
    }
}

fn booking_status_from_str(value: &str) -> Result<BookingStatus, StoreError> {
    match value {
        "confirmed" => Ok(BookingStatus::Confirmed),
        "cancelled" => Ok(BookingStatus::Cancelled),
        "completed" => Ok(BookingStatus::Completed),
        "no_show" => Ok(BookingStatus::NoShow),
        other => Err(backend(format!("invalid booking status in store: {other}"))),
    }
}

fn event_kind_to_str(kind: EventKind) -> Result<&'static str, StoreError> {
    match kind {
        EventKind::HoldCreated => Ok("hold.created"),
        EventKind::HoldReleased => Ok("hold.released"),
        EventKind::HoldConfirmed => Ok("hold.confirmed"),
        EventKind::BookingCreated => Ok("booking.created"),
        EventKind::BookingCancelled => Ok("booking.cancelled"),
        EventKind::BookingCompleted => Ok("booking.completed"),
        EventKind::BookingNoShow => Ok("booking.no_show"),
        EventKind::BookingRescheduled => Ok("booking.rescheduled"),
        other => Err(backend(format!("unsupported event kind: {other:?}"))),
    }
}

fn event_kind_from_str(value: &str) -> Result<EventKind, StoreError> {
    match value {
        "hold.created" => Ok(EventKind::HoldCreated),
        "hold.released" => Ok(EventKind::HoldReleased),
        "hold.confirmed" => Ok(EventKind::HoldConfirmed),
        "booking.created" => Ok(EventKind::BookingCreated),
        "booking.cancelled" => Ok(EventKind::BookingCancelled),
        "booking.completed" => Ok(EventKind::BookingCompleted),
        "booking.no_show" => Ok(EventKind::BookingNoShow),
        "booking.rescheduled" => Ok(EventKind::BookingRescheduled),
        other => Err(backend(format!("invalid event kind in store: {other}"))),
    }
}

fn parse_time(value: &str) -> Result<civil::Time, StoreError> {
    value
        .parse::<civil::Time>()
        .map_err(|err| backend(format!("invalid time {value:?} in store: {err}")))
}

fn parse_date(value: &str) -> Result<civil::Date, StoreError> {
    value
        .parse::<civil::Date>()
        .map_err(|err| backend(format!("invalid date {value:?} in store: {err}")))
}

fn optional_uuid_to_id<T: FromStr>(
    value: Option<Uuid>,
    field: &str,
) -> Result<Option<T>, StoreError>
where
    T::Err: std::fmt::Display,
{
    value
        .map(|uuid| {
            T::from_str(&uuid.to_string())
                .map_err(|err| backend(format!("invalid {field} in store: {err}")))
        })
        .transpose()
}

fn resource_from_row(row: &PgRow) -> Result<Resource, StoreError> {
    let id = ResourceId::from_uuid(row.try_get::<Uuid, _>("id").map_err(db_err)?);
    let tenant_id = TenantId::from_uuid(row.try_get::<Uuid, _>("tenant_id").map_err(db_err)?);
    let kind_raw: String = row.try_get("kind").map_err(db_err)?;
    let kind = ResourceKind::new(kind_raw).map_err(|err| backend(err.to_string()))?;
    let name: String = row.try_get("name").map_err(db_err)?;
    let capacity_raw: i32 = row.try_get("capacity").map_err(db_err)?;
    let capacity = u32::try_from(capacity_raw)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| backend("invalid capacity in store"))?;
    let buffer_before_ms: i64 = row.try_get("buffer_before_ms").map_err(db_err)?;
    let buffer_after_ms: i64 = row.try_get("buffer_after_ms").map_err(db_err)?;
    let min_duration_ms: Option<i64> = row.try_get("min_duration_ms").map_err(db_err)?;
    let max_duration_ms: Option<i64> = row.try_get("max_duration_ms").map_err(db_err)?;
    let min_advance_ms: Option<i64> = row.try_get("min_advance_ms").map_err(db_err)?;
    let max_advance_ms: Option<i64> = row.try_get("max_advance_ms").map_err(db_err)?;
    let active: bool = row.try_get("active").map_err(db_err)?;
    let metadata_raw: String = row.try_get("metadata").map_err(db_err)?;
    let created_at: DateTime<Utc> = row.try_get("created_at").map_err(db_err)?;
    let updated_at: DateTime<Utc> = row.try_get("updated_at").map_err(db_err)?;
    let policy = ResourcePolicy {
        capacity,
        buffer_before: ms_to_duration(buffer_before_ms, "buffer_before_ms")?,
        buffer_after: ms_to_duration(buffer_after_ms, "buffer_after_ms")?,
        min_duration: opt_ms_to_duration(min_duration_ms, "min_duration_ms")?,
        max_duration: opt_ms_to_duration(max_duration_ms, "max_duration_ms")?,
        min_advance: opt_ms_to_duration(min_advance_ms, "min_advance_ms")?,
        max_advance: opt_ms_to_duration(max_advance_ms, "max_advance_ms")?,
    };
    Ok(Resource {
        id,
        tenant_id,
        kind,
        name,
        policy,
        active,
        metadata: text_to_json(&metadata_raw)?,
        created_at: dt_to_ts(created_at)?,
        updated_at: dt_to_ts(updated_at)?,
    })
}

fn hold_from_row(row: &PgRow) -> Result<Hold, StoreError> {
    let id = HoldId::from_uuid(row.try_get::<Uuid, _>("id").map_err(db_err)?);
    let tenant_id = TenantId::from_uuid(row.try_get::<Uuid, _>("tenant_id").map_err(db_err)?);
    let status_raw: String = row.try_get("status").map_err(db_err)?;
    let expires_at: DateTime<Utc> = row.try_get("expires_at").map_err(db_err)?;
    let created_at: DateTime<Utc> = row.try_get("created_at").map_err(db_err)?;
    let ended_at: Option<DateTime<Utc>> = row.try_get("ended_at").map_err(db_err)?;
    let confirmed_booking_id: Option<Uuid> = row.try_get("confirmed_booking_id").map_err(db_err)?;
    let metadata_raw: String = row.try_get("metadata").map_err(db_err)?;
    let quote_raw: Option<String> = row.try_get("quote").map_err(db_err)?;
    Ok(Hold {
        id,
        tenant_id,
        status: hold_status_from_str(&status_raw)?,
        allocations: Vec::new(),
        expires_at: dt_to_ts(expires_at)?,
        created_at: dt_to_ts(created_at)?,
        ended_at: opt_dt_to_ts(ended_at)?,
        confirmed_booking_id: optional_uuid_to_id(confirmed_booking_id, "confirmed_booking_id")?,
        metadata: text_to_json(&metadata_raw)?,
        quote: quote_raw
            .map(|raw| text_to_json(&raw).map(QuoteSnapshot::new))
            .transpose()?,
    })
}

fn booking_from_row(row: &PgRow) -> Result<Booking, StoreError> {
    let id = BookingId::from_uuid(row.try_get::<Uuid, _>("id").map_err(db_err)?);
    let tenant_id = TenantId::from_uuid(row.try_get::<Uuid, _>("tenant_id").map_err(db_err)?);
    let status_raw: String = row.try_get("status").map_err(db_err)?;
    let created_at: DateTime<Utc> = row.try_get("created_at").map_err(db_err)?;
    let updated_at: DateTime<Utc> = row.try_get("updated_at").map_err(db_err)?;
    let cancelled_at: Option<DateTime<Utc>> = row.try_get("cancelled_at").map_err(db_err)?;
    let completed_at: Option<DateTime<Utc>> = row.try_get("completed_at").map_err(db_err)?;
    let no_show_at: Option<DateTime<Utc>> = row.try_get("no_show_at").map_err(db_err)?;
    let cancel_reason: Option<String> = row.try_get("cancel_reason").map_err(db_err)?;
    let metadata_raw: String = row.try_get("metadata").map_err(db_err)?;
    let quote_raw: Option<String> = row.try_get("quote").map_err(db_err)?;
    Ok(Booking {
        id,
        tenant_id,
        status: booking_status_from_str(&status_raw)?,
        allocations: Vec::new(),
        created_at: dt_to_ts(created_at)?,
        updated_at: dt_to_ts(updated_at)?,
        cancelled_at: opt_dt_to_ts(cancelled_at)?,
        completed_at: opt_dt_to_ts(completed_at)?,
        no_show_at: opt_dt_to_ts(no_show_at)?,
        cancel_reason,
        metadata: text_to_json(&metadata_raw)?,
        quote: quote_raw
            .map(|raw| text_to_json(&raw).map(QuoteSnapshot::new))
            .transpose()?,
    })
}

fn allocation_from_group_row(row: &PgRow) -> Result<Allocation, StoreError> {
    let resource_id = ResourceId::from_uuid(row.try_get::<Uuid, _>("resource_id").map_err(db_err)?);
    let starts_at: DateTime<Utc> = row.try_get("starts_at").map_err(db_err)?;
    let ends_at: DateTime<Utc> = row.try_get("ends_at").map_err(db_err)?;
    let blocked_start: DateTime<Utc> = row.try_get("blocked_start").map_err(db_err)?;
    let blocked_end: DateTime<Utc> = row.try_get("blocked_end").map_err(db_err)?;
    let units_raw: i32 = row.try_get("units").map_err(db_err)?;
    let units = u32::try_from(units_raw)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| backend("invalid allocation units in store"))?;
    Ok(Allocation {
        resource_id,
        starts_at: dt_to_ts(starts_at)?,
        ends_at: dt_to_ts(ends_at)?,
        blocked_start: dt_to_ts(blocked_start)?,
        blocked_end: dt_to_ts(blocked_end)?,
        units,
    })
}

fn outbox_event_from_row(row: &PgRow) -> Result<OutboxEvent, StoreError> {
    let seq: i64 = row.try_get("seq").map_err(db_err)?;
    let id = EventId::from_uuid(row.try_get::<Uuid, _>("id").map_err(db_err)?);
    let tenant_id = TenantId::from_uuid(row.try_get::<Uuid, _>("tenant_id").map_err(db_err)?);
    let kind_raw: String = row.try_get("kind").map_err(db_err)?;
    let booking_id: Option<Uuid> = row.try_get("booking_id").map_err(db_err)?;
    let hold_id: Option<Uuid> = row.try_get("hold_id").map_err(db_err)?;
    let payload_raw: String = row.try_get("payload").map_err(db_err)?;
    let occurred_at: DateTime<Utc> = row.try_get("occurred_at").map_err(db_err)?;
    Ok(OutboxEvent {
        seq: EventSeq::new(seq),
        id,
        tenant_id,
        kind: event_kind_from_str(&kind_raw)?,
        booking_id: optional_uuid_to_id(booking_id, "booking_id")?,
        hold_id: optional_uuid_to_id(hold_id, "hold_id")?,
        occurred_at: dt_to_ts(occurred_at)?,
        payload: text_to_json(&payload_raw)?,
    })
}

const RESOURCE_COLUMNS: &str = "id, tenant_id, kind, name, capacity, buffer_before_ms, buffer_after_ms, \
    min_duration_ms, max_duration_ms, min_advance_ms, max_advance_ms, active, metadata::text AS metadata, \
    created_at, updated_at";
const HOLD_COLUMNS: &str = "id, tenant_id, status::text AS status, expires_at, created_at, ended_at, \
    confirmed_booking_id, metadata::text AS metadata, quote::text AS quote";
const BOOKING_COLUMNS: &str = "id, tenant_id, status::text AS status, created_at, updated_at, cancelled_at, \
    completed_at, no_show_at, cancel_reason, metadata::text AS metadata, quote::text AS quote";

async fn load_allocations(
    conn: &mut PgConnection,
    tenant: TenantId,
    owner_column: &'static str,
    owner_id: Uuid,
    prefer_active: bool,
) -> Result<Vec<Allocation>, StoreError> {
    // For bookings, active rows are the current allocations (rescheduling deactivates old rows);
    // if there are no active rows (cancelled booking) fall back to the historical rows.
    let active_filter = if prefer_active {
        "AND (a.active OR NOT EXISTS (SELECT 1 FROM resource_allocations a2 \
             WHERE a2.tenant_id = a.tenant_id AND a2.booking_id = a.booking_id AND a2.active)) "
    } else {
        ""
    };
    // `owner_column` and `active_filter` are static fragments chosen in this crate; every value
    // from a request is bound as a parameter below.
    let sql = format!(
        "SELECT a.resource_id, MIN(a.starts_at) AS starts_at, MAX(a.ends_at) AS ends_at, \
                MIN(lower(a.blocked)) AS blocked_start, MAX(upper(a.blocked)) AS blocked_end, \
                COUNT(*)::int AS units \
         FROM resource_allocations a \
         WHERE a.tenant_id = $1 AND a.{owner_column} = $2 {active_filter}\
         GROUP BY a.allocation_index, a.resource_id \
         ORDER BY a.allocation_index"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.as_uuid())
        .bind(owner_id)
        .fetch_all(conn)
        .await
        .map_err(db_err)?;
    rows.iter().map(allocation_from_group_row).collect()
}

async fn insert_booking_row(conn: &mut PgConnection, booking: &Booking) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO bookings (id, tenant_id, status, created_at, updated_at, cancelled_at, completed_at, \
            no_show_at, cancel_reason, metadata, quote) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::jsonb, $11::text::jsonb)",
    )
    .bind(booking.id.as_uuid())
    .bind(booking.tenant_id.as_uuid())
    .bind(booking_status_to_str(booking.status)?)
    .bind(ts_to_dt(booking.created_at)?)
    .bind(ts_to_dt(booking.updated_at)?)
    .bind(booking.cancelled_at.map(ts_to_dt).transpose()?)
    .bind(booking.completed_at.map(ts_to_dt).transpose()?)
    .bind(booking.no_show_at.map(ts_to_dt).transpose()?)
    .bind(booking.cancel_reason.as_deref())
    .bind(json_to_text(&booking.metadata)?)
    .bind(
        booking
            .quote
            .as_ref()
            .map(|quote| json_to_text(quote.value()))
            .transpose()?,
    )
    .execute(conn)
    .await
    .map_err(db_err)?;
    Ok(())
}

/// PostgreSQL-backed [`Store`]. Clones share the same connection pool.
#[derive(Debug, Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    /// Connects with the given PostgreSQL URL, applies embedded migrations and returns the store.
    pub async fn connect(database_url: &str) -> Result<Self, StoreError> {
        let options = PgConnectOptions::from_str(database_url)
            .map_err(|err| backend(format!("invalid database url: {err}")))?;
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect_with(options)
            .await
            .map_err(db_err)?;
        Self::from_pool(pool).await
    }

    /// Wraps an existing pool (running the embedded migrations).
    pub async fn from_pool(pool: PgPool) -> Result<Self, StoreError> {
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|err| backend(format!("migration failed: {err}")))?;
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn begin(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        let tx = self.pool.begin().await.map_err(db_err)?;
        Ok(Box::new(PgTx { tx: Some(tx) }))
    }

    async fn snapshot(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        let tx = self.pool.begin().await.map_err(db_err)?;
        Ok(Box::new(PgTx { tx: Some(tx) }))
    }
}

struct PgTx {
    tx: Option<Transaction<'static, Postgres>>,
}

impl PgTx {
    fn conn(&mut self) -> Result<&mut PgConnection, StoreError> {
        match self.tx.as_mut() {
            Some(tx) => Ok(&mut **tx),
            None => Err(backend("transaction already finished")),
        }
    }
}

#[async_trait]
impl StoreTx for PgTx {
    async fn purge_expired_holds(&mut self, now: Timestamp) -> Result<(), StoreError> {
        let now = ts_to_dt(now)?;
        let conn = self.conn()?;
        sqlx::query(
            "WITH expired AS ( \
                 UPDATE holds SET status = 'expired', ended_at = expires_at \
                 WHERE status = 'active' AND expires_at <= $1 \
                 RETURNING id \
             ) \
             UPDATE resource_allocations a SET active = false \
             FROM expired e WHERE a.hold_id = e.id AND a.active",
        )
        .bind(now)
        .execute(&mut *conn)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn insert_resource(&mut self, resource: &Resource) -> Result<(), StoreError> {
        let policy = &resource.policy;
        let capacity = i32::try_from(policy.capacity.get())
            .map_err(|_| backend("capacity is too large to persist"))?;
        let conn = self.conn()?;
        sqlx::query(
            "INSERT INTO resources (id, tenant_id, kind, name, capacity, buffer_before_ms, buffer_after_ms, \
                min_duration_ms, max_duration_ms, min_advance_ms, max_advance_ms, active, metadata, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13::text::jsonb, $14, $15)",
        )
        .bind(resource.id.as_uuid())
        .bind(resource.tenant_id.as_uuid())
        .bind(resource.kind.as_str())
        .bind(&resource.name)
        .bind(capacity)
        .bind(duration_to_i64(policy.buffer_before, "buffer_before")?)
        .bind(duration_to_i64(policy.buffer_after, "buffer_after")?)
        .bind(opt_duration_to_i64(policy.min_duration, "min_duration")?)
        .bind(opt_duration_to_i64(policy.max_duration, "max_duration")?)
        .bind(opt_duration_to_i64(policy.min_advance, "min_advance")?)
        .bind(opt_duration_to_i64(policy.max_advance, "max_advance")?)
        .bind(resource.active)
        .bind(json_to_text(&resource.metadata)?)
        .bind(ts_to_dt(resource.created_at)?)
        .bind(ts_to_dt(resource.updated_at)?)
        .execute(&mut *conn)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn update_resource(&mut self, resource: &Resource) -> Result<(), StoreError> {
        let policy = &resource.policy;
        let capacity = i32::try_from(policy.capacity.get())
            .map_err(|_| backend("capacity is too large to persist"))?;
        let conn = self.conn()?;
        let result = sqlx::query(
            "UPDATE resources SET kind = $1, name = $2, capacity = $3, buffer_before_ms = $4, buffer_after_ms = $5, \
                min_duration_ms = $6, max_duration_ms = $7, min_advance_ms = $8, max_advance_ms = $9, active = $10, \
                metadata = $11::text::jsonb, updated_at = $12 \
             WHERE id = $13 AND tenant_id = $14",
        )
        .bind(resource.kind.as_str())
        .bind(&resource.name)
        .bind(capacity)
        .bind(duration_to_i64(policy.buffer_before, "buffer_before")?)
        .bind(duration_to_i64(policy.buffer_after, "buffer_after")?)
        .bind(opt_duration_to_i64(policy.min_duration, "min_duration")?)
        .bind(opt_duration_to_i64(policy.max_duration, "max_duration")?)
        .bind(opt_duration_to_i64(policy.min_advance, "min_advance")?)
        .bind(opt_duration_to_i64(policy.max_advance, "max_advance")?)
        .bind(resource.active)
        .bind(json_to_text(&resource.metadata)?)
        .bind(ts_to_dt(resource.updated_at)?)
        .bind(resource.id.as_uuid())
        .bind(resource.tenant_id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err)?;
        if result.rows_affected() != 1 {
            return Err(backend("resource to update does not exist"));
        }
        Ok(())
    }

    async fn lock_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError> {
        let conn = self.conn()?;
        let sql = format!(
            "SELECT {RESOURCE_COLUMNS} FROM resources WHERE id = $1 AND tenant_id = $2 FOR UPDATE"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id.as_uuid())
            .bind(tenant.as_uuid())
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err)?;
        row.as_ref().map(resource_from_row).transpose()
    }

    async fn get_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError> {
        let conn = self.conn()?;
        let sql =
            format!("SELECT {RESOURCE_COLUMNS} FROM resources WHERE id = $1 AND tenant_id = $2");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id.as_uuid())
            .bind(tenant.as_uuid())
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err)?;
        row.as_ref().map(resource_from_row).transpose()
    }

    async fn list_resources(
        &mut self,
        filter: &ResourceFilter,
    ) -> Result<Vec<Resource>, StoreError> {
        let kind = filter.kind.as_ref().map(|value| value.as_str());
        let conn = self.conn()?;
        let sql = format!(
            "SELECT {RESOURCE_COLUMNS} FROM resources \
             WHERE tenant_id = $1 AND ($2::text IS NULL OR kind = $2::text) AND ($3::boolean IS NULL OR active = $3::boolean) \
             ORDER BY created_at ASC, id ASC"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(filter.tenant_id.as_uuid())
            .bind(kind)
            .bind(filter.active)
            .fetch_all(&mut *conn)
            .await
            .map_err(db_err)?;
        rows.iter().map(resource_from_row).collect()
    }

    async fn put_schedule(
        &mut self,
        tenant: TenantId,
        schedule: &Schedule,
    ) -> Result<(), StoreError> {
        let conn = self.conn()?;
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT tenant_id FROM resources WHERE id = $1")
                .bind(schedule.resource_id.as_uuid())
                .fetch_optional(&mut *conn)
                .await
                .map_err(db_err)?;
        if owner != Some(tenant.as_uuid()) {
            return Err(backend("resource does not exist for tenant"));
        }
        sqlx::query(
            "INSERT INTO schedules (resource_id, tenant_id, timezone, updated_at) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (resource_id) DO UPDATE SET tenant_id = excluded.tenant_id, timezone = excluded.timezone, \
                updated_at = excluded.updated_at",
        )
        .bind(schedule.resource_id.as_uuid())
        .bind(tenant.as_uuid())
        .bind(&schedule.timezone)
        .bind(ts_to_dt(Timestamp::now())?)
        .execute(&mut *conn)
        .await
        .map_err(db_err)?;
        sqlx::query("DELETE FROM schedule_windows WHERE tenant_id = $1 AND resource_id = $2")
            .bind(tenant.as_uuid())
            .bind(schedule.resource_id.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?;
        for window in &schedule.windows {
            sqlx::query(
                "INSERT INTO schedule_windows (resource_id, tenant_id, weekday, start_time, end_time) \
                 VALUES ($1, $2, $3, $4::text::time, $5::text::time)",
            )
            .bind(schedule.resource_id.as_uuid())
            .bind(tenant.as_uuid())
            .bind(i16::from(window.weekday.to_monday_zero()) + 1)
            .bind(window.start.to_string())
            .bind(window.end.to_string())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?;
        }
        sqlx::query("DELETE FROM schedule_exceptions WHERE tenant_id = $1 AND resource_id = $2")
            .bind(tenant.as_uuid())
            .bind(schedule.resource_id.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?;
        for exception in &schedule.exceptions {
            let windows = serde_json::to_string(&exception.windows)
                .map_err(|err| backend(format!("exception encode error: {err}")))?;
            sqlx::query(
                "INSERT INTO schedule_exceptions (resource_id, tenant_id, local_date, closed, windows) \
                 VALUES ($1, $2, $3::text::date, $4, $5::text::jsonb)",
            )
            .bind(schedule.resource_id.as_uuid())
            .bind(tenant.as_uuid())
            .bind(exception.local_date.to_string())
            .bind(exception.closed)
            .bind(windows)
            .execute(&mut *conn)
            .await
            .map_err(db_err)?;
        }
        Ok(())
    }

    async fn get_schedule(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Schedule>, StoreError> {
        let conn = self.conn()?;
        let Some(row) =
            sqlx::query("SELECT timezone FROM schedules WHERE resource_id = $1 AND tenant_id = $2")
                .bind(id.as_uuid())
                .bind(tenant.as_uuid())
                .fetch_optional(&mut *conn)
                .await
                .map_err(db_err)?
        else {
            return Ok(None);
        };
        let timezone: String = row.try_get("timezone").map_err(db_err)?;
        let window_rows = sqlx::query(
            "SELECT weekday, start_time::text AS start_time, end_time::text AS end_time \
             FROM schedule_windows WHERE tenant_id = $1 AND resource_id = $2 \
             ORDER BY weekday, start_time, end_time",
        )
        .bind(tenant.as_uuid())
        .bind(id.as_uuid())
        .fetch_all(&mut *conn)
        .await
        .map_err(db_err)?;
        let mut windows = Vec::with_capacity(window_rows.len());
        for row in &window_rows {
            let weekday_raw: i16 = row.try_get("weekday").map_err(db_err)?;
            let weekday = u8::try_from(weekday_raw - 1)
                .ok()
                .and_then(Weekday::from_monday_zero)
                .ok_or_else(|| backend("invalid weekday in store"))?;
            let start_raw: String = row.try_get("start_time").map_err(db_err)?;
            let end_raw: String = row.try_get("end_time").map_err(db_err)?;
            windows.push(WeeklyWindow {
                weekday,
                start: parse_time(&start_raw)?,
                end: parse_time(&end_raw)?,
            });
        }
        let exception_rows = sqlx::query(
            "SELECT local_date::text AS local_date, closed, windows::text AS windows \
             FROM schedule_exceptions WHERE tenant_id = $1 AND resource_id = $2 \
             ORDER BY local_date",
        )
        .bind(tenant.as_uuid())
        .bind(id.as_uuid())
        .fetch_all(&mut *conn)
        .await
        .map_err(db_err)?;
        let mut exceptions = Vec::with_capacity(exception_rows.len());
        for row in &exception_rows {
            let date_raw: String = row.try_get("local_date").map_err(db_err)?;
            let closed: bool = row.try_get("closed").map_err(db_err)?;
            let windows_raw: String = row.try_get("windows").map_err(db_err)?;
            let exception_windows: Vec<CivilWindow> = serde_json::from_str(&windows_raw)
                .map_err(|err| backend(format!("exception decode error: {err}")))?;
            exceptions.push(ScheduleException {
                local_date: parse_date(&date_raw)?,
                closed,
                windows: exception_windows,
            });
        }
        Ok(Some(Schedule {
            resource_id: id,
            timezone,
            windows,
            exceptions,
        }))
    }

    async fn active_allocations(
        &mut self,
        tenant: TenantId,
        resources: &[ResourceId],
        range: TimeRange,
        now: Timestamp,
    ) -> Result<Vec<AllocationRow>, StoreError> {
        if resources.is_empty() {
            return Ok(Vec::new());
        }
        let resource_ids: Vec<Uuid> = resources.iter().map(|id| id.as_uuid()).collect();
        let range_start = ts_to_dt(range.start)?;
        let range_end = ts_to_dt(range.end)?;
        let now = ts_to_dt(now)?;
        let conn = self.conn()?;
        let rows = sqlx::query(
            "SELECT a.resource_id, \
                    MIN(lower(a.blocked)) AS blocked_start, \
                    MAX(upper(a.blocked)) AS blocked_end, \
                    COUNT(*)::int AS units \
             FROM resource_allocations a \
             LEFT JOIN holds h ON h.id = a.hold_id \
             LEFT JOIN bookings b ON b.id = a.booking_id \
             WHERE a.tenant_id = $1 \
               AND a.active \
               AND a.resource_id = ANY($2::uuid[]) \
               AND a.blocked && tstzrange($3, $4, '[)') \
               AND ((a.hold_id IS NOT NULL AND h.status = 'active' AND h.expires_at > $5) \
                    OR (a.booking_id IS NOT NULL AND b.status <> 'cancelled')) \
             GROUP BY a.resource_id, COALESCE(a.hold_id, a.booking_id), a.allocation_index",
        )
        .bind(tenant.as_uuid())
        .bind(resource_ids)
        .bind(range_start)
        .bind(range_end)
        .bind(now)
        .fetch_all(&mut *conn)
        .await
        .map_err(db_err)?;
        let mut result = Vec::with_capacity(rows.len());
        for row in &rows {
            let resource_id =
                ResourceId::from_uuid(row.try_get::<Uuid, _>("resource_id").map_err(db_err)?);
            let blocked_start: DateTime<Utc> = row.try_get("blocked_start").map_err(db_err)?;
            let blocked_end: DateTime<Utc> = row.try_get("blocked_end").map_err(db_err)?;
            let units_raw: i32 = row.try_get("units").map_err(db_err)?;
            let units = u32::try_from(units_raw)
                .ok()
                .and_then(NonZeroU32::new)
                .ok_or_else(|| backend("invalid allocation units in store"))?;
            result.push(AllocationRow {
                resource_id,
                blocked: TimeRange::new(dt_to_ts(blocked_start)?, dt_to_ts(blocked_end)?)
                    .map_err(|err| backend(err.to_string()))?,
                units,
            });
        }
        Ok(result)
    }

    async fn insert_allocations(
        &mut self,
        tenant: TenantId,
        owner: AllocationOwner,
        allocations: &[Allocation],
    ) -> Result<(), StoreError> {
        let conn = self.conn()?;
        let (hold_id, booking_id) = match owner {
            AllocationOwner::Hold(id) => (Some(id.as_uuid()), None),
            AllocationOwner::Booking(id) => (None, Some(id.as_uuid())),
        };
        for (allocation_index, allocation) in allocations.iter().enumerate() {
            let allocation_index =
                i32::try_from(allocation_index).map_err(|_| backend("too many allocations"))?;
            let capacity: i32 = sqlx::query_scalar(
                "SELECT capacity FROM resources WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant.as_uuid())
            .bind(allocation.resource_id.as_uuid())
            .fetch_one(&mut *conn)
            .await
            .map_err(db_err)?;
            let capacity =
                u32::try_from(capacity).map_err(|_| backend("invalid capacity in store"))?;
            let used: Vec<i32> = sqlx::query_scalar(
                "SELECT DISTINCT unit_index FROM resource_allocations \
                 WHERE tenant_id = $1 AND resource_id = $2 AND active \
                   AND blocked && tstzrange($3, $4, '[)')",
            )
            .bind(tenant.as_uuid())
            .bind(allocation.resource_id.as_uuid())
            .bind(ts_to_dt(allocation.blocked_start)?)
            .bind(ts_to_dt(allocation.blocked_end)?)
            .fetch_all(&mut *conn)
            .await
            .map_err(db_err)?;
            let used: HashSet<i32> = used.into_iter().collect();
            let needed = allocation.units.get() as usize;
            let mut chosen = Vec::with_capacity(needed);
            for unit_index in 0..capacity {
                let unit_index = i32::try_from(unit_index)
                    .map_err(|_| backend("capacity is too large to persist"))?;
                if !used.contains(&unit_index) {
                    chosen.push(unit_index);
                    if chosen.len() == needed {
                        break;
                    }
                }
            }
            if chosen.len() < needed {
                return Err(StoreError::Conflict(format!(
                    "no free units for resource {}",
                    allocation.resource_id
                )));
            }
            for unit_index in chosen {
                sqlx::query(
                    "INSERT INTO resource_allocations (tenant_id, resource_id, allocation_index, unit_index, \
                        hold_id, booking_id, starts_at, ends_at, blocked, active) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, tstzrange($9, $10, '[)'), true)",
                )
                .bind(tenant.as_uuid())
                .bind(allocation.resource_id.as_uuid())
                .bind(allocation_index)
                .bind(unit_index)
                .bind(hold_id)
                .bind(booking_id)
                .bind(ts_to_dt(allocation.starts_at)?)
                .bind(ts_to_dt(allocation.ends_at)?)
                .bind(ts_to_dt(allocation.blocked_start)?)
                .bind(ts_to_dt(allocation.blocked_end)?)
                .execute(&mut *conn)
                .await
                .map_err(db_err)?;
            }
        }
        Ok(())
    }

    async fn insert_hold(&mut self, hold: &Hold) -> Result<(), StoreError> {
        let conn = self.conn()?;
        sqlx::query(
            "INSERT INTO holds (id, tenant_id, status, expires_at, created_at, ended_at, confirmed_booking_id, metadata, quote) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::jsonb, $9::text::jsonb)",
        )
        .bind(hold.id.as_uuid())
        .bind(hold.tenant_id.as_uuid())
        .bind(hold_status_to_str(hold.status)?)
        .bind(ts_to_dt(hold.expires_at)?)
        .bind(ts_to_dt(hold.created_at)?)
        .bind(hold.ended_at.map(ts_to_dt).transpose()?)
        .bind(hold.confirmed_booking_id.map(|id| id.as_uuid()))
        .bind(json_to_text(&hold.metadata)?)
        .bind(
            hold.quote
                .as_ref()
                .map(|quote| json_to_text(quote.value()))
                .transpose()?,
        )
        .execute(&mut *conn)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get_hold(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<Hold>, StoreError> {
        let conn = self.conn()?;
        let sql =
            format!("SELECT {HOLD_COLUMNS} FROM holds WHERE id = $1 AND tenant_id = $2 FOR UPDATE");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id.as_uuid())
            .bind(tenant.as_uuid())
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut hold = hold_from_row(&row)?;
        hold.allocations =
            load_allocations(&mut *conn, tenant, "hold_id", id.as_uuid(), false).await?;
        Ok(Some(hold))
    }

    async fn transition_hold(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        to: HoldStatus,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let conn = self.conn()?;
        let result = sqlx::query(
            "UPDATE holds SET status = $1, ended_at = $2 WHERE id = $3 AND tenant_id = $4",
        )
        .bind(hold_status_to_str(to)?)
        .bind(ts_to_dt(at)?)
        .bind(id.as_uuid())
        .bind(tenant.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err)?;
        if result.rows_affected() != 1 {
            return Err(backend("hold to transition does not exist"));
        }
        if matches!(to, HoldStatus::Released | HoldStatus::Expired) {
            sqlx::query(
                "UPDATE resource_allocations SET active = false \
                 WHERE tenant_id = $1 AND hold_id = $2 AND active",
            )
            .bind(tenant.as_uuid())
            .bind(id.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?;
        }
        Ok(())
    }

    async fn confirm_hold(
        &mut self,
        tenant: TenantId,
        hold_id: HoldId,
        booking: &Booking,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let conn = self.conn()?;
        insert_booking_row(&mut *conn, booking).await?;
        sqlx::query(
            "UPDATE resource_allocations SET hold_id = NULL, booking_id = $1 \
             WHERE tenant_id = $2 AND hold_id = $3 AND active",
        )
        .bind(booking.id.as_uuid())
        .bind(tenant.as_uuid())
        .bind(hold_id.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err)?;
        let result = sqlx::query(
            "UPDATE holds SET status = 'confirmed', ended_at = $1, confirmed_booking_id = $2 \
             WHERE id = $3 AND tenant_id = $4",
        )
        .bind(ts_to_dt(at)?)
        .bind(booking.id.as_uuid())
        .bind(hold_id.as_uuid())
        .bind(tenant.as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(db_err)?;
        if result.rows_affected() != 1 {
            return Err(backend("hold to confirm does not exist"));
        }
        Ok(())
    }

    async fn insert_booking(&mut self, booking: &Booking) -> Result<(), StoreError> {
        let conn = self.conn()?;
        insert_booking_row(&mut *conn, booking).await
    }

    async fn get_booking(
        &mut self,
        tenant: TenantId,
        id: BookingId,
    ) -> Result<Option<Booking>, StoreError> {
        let conn = self.conn()?;
        let sql = format!(
            "SELECT {BOOKING_COLUMNS} FROM bookings WHERE id = $1 AND tenant_id = $2 FOR UPDATE"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id.as_uuid())
            .bind(tenant.as_uuid())
            .fetch_optional(&mut *conn)
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut booking = booking_from_row(&row)?;
        booking.allocations =
            load_allocations(&mut *conn, tenant, "booking_id", id.as_uuid(), true).await?;
        Ok(Some(booking))
    }

    async fn list_bookings(
        &mut self,
        filter: &BookingFilter,
        page: PageRequest,
    ) -> Result<Vec<Booking>, StoreError> {
        let mut qb = QueryBuilder::<Postgres>::new(format!(
            "SELECT {BOOKING_COLUMNS} FROM bookings b WHERE b.tenant_id = "
        ));
        qb.push_bind(filter.tenant_id.as_uuid());
        if !filter.statuses.is_empty() {
            let statuses: Result<Vec<String>, StoreError> = filter
                .statuses
                .iter()
                .map(|status| booking_status_to_str(*status).map(str::to_string))
                .collect();
            qb.push(" AND b.status = ANY(");
            qb.push_bind(statuses?);
            qb.push(")");
        }
        if let Some(resource_id) = filter.resource_id {
            qb.push(
                " AND EXISTS (SELECT 1 FROM resource_allocations a WHERE a.tenant_id = b.tenant_id \
                  AND a.booking_id = b.id AND a.resource_id = ",
            );
            qb.push_bind(resource_id.as_uuid());
            qb.push(")");
        }
        if let Some(range) = &filter.overlapping {
            qb.push(
                " AND EXISTS (SELECT 1 FROM resource_allocations a WHERE a.tenant_id = b.tenant_id \
                  AND a.booking_id = b.id AND a.starts_at < ",
            );
            qb.push_bind(ts_to_dt(range.end)?);
            qb.push(" AND a.ends_at > ");
            qb.push_bind(ts_to_dt(range.start)?);
            qb.push(")");
        }
        if let Some(cursor) = page.after {
            let created_at = ts_to_dt(cursor.created_at)?;
            qb.push(" AND (b.created_at < ");
            qb.push_bind(created_at);
            qb.push(" OR (b.created_at = ");
            qb.push_bind(created_at);
            qb.push(" AND b.id < ");
            qb.push_bind(cursor.id.as_uuid());
            qb.push("))");
        }
        qb.push(" ORDER BY b.created_at DESC, b.id DESC LIMIT ");
        qb.push_bind(i64::try_from(page.limit).map_err(|_| backend("page limit overflow"))?);
        let conn = self.conn()?;
        let rows = qb.build().fetch_all(&mut *conn).await.map_err(db_err)?;
        let mut bookings = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut booking = booking_from_row(row)?;
            let id = booking.id;
            booking.allocations = load_allocations(
                &mut *conn,
                filter.tenant_id,
                "booking_id",
                id.as_uuid(),
                true,
            )
            .await?;
            bookings.push(booking);
        }
        Ok(bookings)
    }

    async fn set_booking_status(
        &mut self,
        tenant: TenantId,
        id: BookingId,
        status: BookingStatus,
        at: Timestamp,
        reason: Option<&str>,
        release_allocations: bool,
    ) -> Result<(), StoreError> {
        let conn = self.conn()?;
        let at = ts_to_dt(at)?;
        let result = match status {
            BookingStatus::Cancelled => sqlx::query(
                "UPDATE bookings SET status = 'cancelled', updated_at = $1, cancelled_at = $1, cancel_reason = $2 \
                 WHERE id = $3 AND tenant_id = $4",
            )
            .bind(at)
            .bind(reason)
            .bind(id.as_uuid())
            .bind(tenant.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?,
            BookingStatus::Completed => sqlx::query(
                "UPDATE bookings SET status = 'completed', updated_at = $1, completed_at = $1 \
                 WHERE id = $2 AND tenant_id = $3",
            )
            .bind(at)
            .bind(id.as_uuid())
            .bind(tenant.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?,
            BookingStatus::NoShow => sqlx::query(
                "UPDATE bookings SET status = 'no_show', updated_at = $1, no_show_at = $1 \
                 WHERE id = $2 AND tenant_id = $3",
            )
            .bind(at)
            .bind(id.as_uuid())
            .bind(tenant.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?,
            BookingStatus::Confirmed => sqlx::query(
                "UPDATE bookings SET status = 'confirmed', updated_at = $1 WHERE id = $2 AND tenant_id = $3",
            )
            .bind(at)
            .bind(id.as_uuid())
            .bind(tenant.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?,
            other => return Err(backend(format!("unsupported booking status: {other:?}"))),
        };
        if result.rows_affected() != 1 {
            return Err(backend("booking to update does not exist"));
        }
        if release_allocations {
            sqlx::query(
                "UPDATE resource_allocations SET active = false \
                 WHERE tenant_id = $1 AND booking_id = $2 AND active",
            )
            .bind(tenant.as_uuid())
            .bind(id.as_uuid())
            .execute(&mut *conn)
            .await
            .map_err(db_err)?;
        }
        Ok(())
    }

    async fn deactivate_booking_allocations(
        &mut self,
        tenant: TenantId,
        booking_id: BookingId,
    ) -> Result<(), StoreError> {
        let conn = self.conn()?;
        sqlx::query(
            "UPDATE resource_allocations SET active = false \
             WHERE tenant_id = $1 AND booking_id = $2 AND active",
        )
        .bind(tenant.as_uuid())
        .bind(booking_id.as_uuid())
        .execute(conn)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn update_booking_reschedule(
        &mut self,
        tenant: TenantId,
        booking: &Booking,
    ) -> Result<(), StoreError> {
        let conn = self.conn()?;
        let result = sqlx::query(
            "UPDATE bookings SET updated_at = $1, quote = $2::text::jsonb WHERE id = $3 AND tenant_id = $4",
        )
        .bind(ts_to_dt(booking.updated_at)?)
        .bind(
            booking
                .quote
                .as_ref()
                .map(|quote| json_to_text(quote.value()))
                .transpose()?,
        )
        .bind(booking.id.as_uuid())
        .bind(tenant.as_uuid())
        .execute(conn)
        .await
        .map_err(db_err)?;
        if result.rows_affected() != 1 {
            return Err(backend("booking to update does not exist"));
        }
        Ok(())
    }

    async fn append_events(&mut self, events: &[NewEvent]) -> Result<(), StoreError> {
        let conn = self.conn()?;
        for event in events {
            sqlx::query(
                "INSERT INTO outbox_events (id, tenant_id, kind, booking_id, hold_id, payload, occurred_at) \
                 VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, $7)",
            )
            .bind(event.id.as_uuid())
            .bind(event.tenant_id.as_uuid())
            .bind(event_kind_to_str(event.kind)?)
            .bind(event.booking_id.map(|id| id.as_uuid()))
            .bind(event.hold_id.map(|id| id.as_uuid()))
            .bind(json_to_text(&event.payload)?)
            .bind(ts_to_dt(event.occurred_at)?)
            .execute(&mut *conn)
            .await
            .map_err(db_err)?;
        }
        Ok(())
    }

    async fn list_events(
        &mut self,
        tenant: TenantId,
        after: Option<EventSeq>,
        limit: u32,
    ) -> Result<Vec<OutboxEvent>, StoreError> {
        let conn = self.conn()?;
        let rows = sqlx::query(
            "SELECT seq, id, tenant_id, kind, booking_id, hold_id, payload::text AS payload, occurred_at \
             FROM outbox_events WHERE tenant_id = $1 AND seq > $2 ORDER BY seq ASC LIMIT $3",
        )
        .bind(tenant.as_uuid())
        .bind(after.map_or(0, EventSeq::get))
        .bind(i64::from(limit))
        .fetch_all(&mut *conn)
        .await
        .map_err(db_err)?;
        rows.iter().map(outbox_event_from_row).collect()
    }

    async fn commit(mut self: Box<Self>) -> Result<(), StoreError> {
        if let Some(tx) = self.tx.take() {
            tx.commit().await.map_err(db_err)?;
        }
        Ok(())
    }

    async fn rollback(mut self: Box<Self>) -> Result<(), StoreError> {
        if let Some(tx) = self.tx.take() {
            tx.rollback().await.map_err(db_err)?;
        }
        Ok(())
    }
}
