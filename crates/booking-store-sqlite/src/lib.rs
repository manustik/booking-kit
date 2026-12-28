//! SQLite store for [`booking_core`].
//!
//! Single-node deployments with WAL, foreign keys and serialized write transactions
//! (`BEGIN IMMEDIATE`). See `docs/04-postgres-schema.md` for the shared persistence design;
//! SQLite-specific notes live in the module docs and the `migrations/` directory.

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
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePoolOptions, SqliteRow,
    SqliteSynchronous,
};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool, Transaction};
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

fn backend(message: impl Into<String>) -> StoreError {
    StoreError::Backend(message.into())
}

fn db_err(err: sqlx::Error) -> StoreError {
    match err {
        sqlx::Error::Database(db) => {
            if db.is_unique_violation() {
                StoreError::Conflict(db.message().to_string())
            } else {
                StoreError::Backend(db.message().to_string())
            }
        }
        other => StoreError::Backend(other.to_string()),
    }
}

fn ts_to_us(ts: Timestamp) -> i64 {
    ts.as_microsecond()
}

fn us_to_ts(us: i64) -> Result<Timestamp, StoreError> {
    Timestamp::from_microsecond(us)
        .map_err(|err| backend(format!("invalid timestamp in store: {err}")))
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
    serde_json::to_string(value).map_err(|err| backend(format!("metadata encode error: {err}")))
}

fn text_to_json(text: &str) -> Result<Value, StoreError> {
    serde_json::from_str(text).map_err(|err| backend(format!("metadata decode error: {err}")))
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

fn parse_id<T: FromStr>(value: &str, field: &str) -> Result<T, StoreError>
where
    T::Err: std::fmt::Display,
{
    value
        .parse::<T>()
        .map_err(|err| backend(format!("invalid {field} in store: {err}")))
}

fn optional_id<T: FromStr>(value: Option<String>, field: &str) -> Result<Option<T>, StoreError>
where
    T::Err: std::fmt::Display,
{
    value.map(|raw| parse_id(&raw, field)).transpose()
}

fn row_id<T: FromStr>(row: &SqliteRow, column: &str) -> Result<T, StoreError>
where
    T::Err: std::fmt::Display,
{
    let raw: String = row.try_get(column).map_err(db_err)?;
    parse_id(&raw, column)
}

fn resource_from_row(row: &SqliteRow) -> Result<Resource, StoreError> {
    let id: ResourceId = row_id(row, "id")?;
    let tenant_id: TenantId = row_id(row, "tenant_id")?;
    let kind_raw: String = row.try_get("kind").map_err(db_err)?;
    let kind = ResourceKind::new(kind_raw).map_err(|err| backend(err.to_string()))?;
    let name: String = row.try_get("name").map_err(db_err)?;
    let capacity_raw: i64 = row.try_get("capacity").map_err(db_err)?;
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
    let active_raw: i64 = row.try_get("active").map_err(db_err)?;
    let metadata_raw: String = row.try_get("metadata").map_err(db_err)?;
    let created_at_us: i64 = row.try_get("created_at_us").map_err(db_err)?;
    let updated_at_us: i64 = row.try_get("updated_at_us").map_err(db_err)?;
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
        active: active_raw != 0,
        metadata: text_to_json(&metadata_raw)?,
        created_at: us_to_ts(created_at_us)?,
        updated_at: us_to_ts(updated_at_us)?,
    })
}

fn hold_from_row(row: &SqliteRow) -> Result<Hold, StoreError> {
    let id: HoldId = row_id(row, "id")?;
    let tenant_id: TenantId = row_id(row, "tenant_id")?;
    let status_raw: String = row.try_get("status").map_err(db_err)?;
    let expires_at_us: i64 = row.try_get("expires_at_us").map_err(db_err)?;
    let created_at_us: i64 = row.try_get("created_at_us").map_err(db_err)?;
    let ended_at_us: Option<i64> = row.try_get("ended_at_us").map_err(db_err)?;
    let confirmed_raw: Option<String> = row.try_get("confirmed_booking_id").map_err(db_err)?;
    let metadata_raw: String = row.try_get("metadata").map_err(db_err)?;
    let quote_raw: Option<String> = row.try_get("quote").map_err(db_err)?;
    Ok(Hold {
        id,
        tenant_id,
        status: hold_status_from_str(&status_raw)?,
        allocations: Vec::new(),
        expires_at: us_to_ts(expires_at_us)?,
        created_at: us_to_ts(created_at_us)?,
        ended_at: ended_at_us.map(us_to_ts).transpose()?,
        confirmed_booking_id: optional_id(confirmed_raw, "confirmed_booking_id")?,
        metadata: text_to_json(&metadata_raw)?,
        quote: quote_raw
            .map(|raw| text_to_json(&raw).map(QuoteSnapshot::new))
            .transpose()?,
    })
}

fn booking_from_row(row: &SqliteRow) -> Result<Booking, StoreError> {
    let id: BookingId = row_id(row, "id")?;
    let tenant_id: TenantId = row_id(row, "tenant_id")?;
    let status_raw: String = row.try_get("status").map_err(db_err)?;
    let created_at_us: i64 = row.try_get("created_at_us").map_err(db_err)?;
    let updated_at_us: i64 = row.try_get("updated_at_us").map_err(db_err)?;
    let cancelled_at_us: Option<i64> = row.try_get("cancelled_at_us").map_err(db_err)?;
    let completed_at_us: Option<i64> = row.try_get("completed_at_us").map_err(db_err)?;
    let no_show_at_us: Option<i64> = row.try_get("no_show_at_us").map_err(db_err)?;
    let cancel_reason: Option<String> = row.try_get("cancel_reason").map_err(db_err)?;
    let metadata_raw: String = row.try_get("metadata").map_err(db_err)?;
    let quote_raw: Option<String> = row.try_get("quote").map_err(db_err)?;
    Ok(Booking {
        id,
        tenant_id,
        status: booking_status_from_str(&status_raw)?,
        allocations: Vec::new(),
        created_at: us_to_ts(created_at_us)?,
        updated_at: us_to_ts(updated_at_us)?,
        cancelled_at: cancelled_at_us.map(us_to_ts).transpose()?,
        completed_at: completed_at_us.map(us_to_ts).transpose()?,
        no_show_at: no_show_at_us.map(us_to_ts).transpose()?,
        cancel_reason,
        metadata: text_to_json(&metadata_raw)?,
        quote: quote_raw
            .map(|raw| text_to_json(&raw).map(QuoteSnapshot::new))
            .transpose()?,
    })
}

fn allocation_from_group_row(row: &SqliteRow) -> Result<Allocation, StoreError> {
    let resource_id: ResourceId = row_id(row, "resource_id")?;
    let starts_at_us: i64 = row.try_get("starts_at_us").map_err(db_err)?;
    let ends_at_us: i64 = row.try_get("ends_at_us").map_err(db_err)?;
    let blocked_start_us: i64 = row.try_get("blocked_start_us").map_err(db_err)?;
    let blocked_end_us: i64 = row.try_get("blocked_end_us").map_err(db_err)?;
    let units_raw: i64 = row.try_get("units").map_err(db_err)?;
    let units = u32::try_from(units_raw)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| backend("invalid allocation units in store"))?;
    Ok(Allocation {
        resource_id,
        starts_at: us_to_ts(starts_at_us)?,
        ends_at: us_to_ts(ends_at_us)?,
        blocked_start: us_to_ts(blocked_start_us)?,
        blocked_end: us_to_ts(blocked_end_us)?,
        units,
    })
}

fn outbox_event_from_row(row: &SqliteRow) -> Result<OutboxEvent, StoreError> {
    let seq: i64 = row.try_get("seq").map_err(db_err)?;
    let id: EventId = row_id(row, "id")?;
    let tenant_id: TenantId = row_id(row, "tenant_id")?;
    let kind_raw: String = row.try_get("kind").map_err(db_err)?;
    let booking_raw: Option<String> = row.try_get("booking_id").map_err(db_err)?;
    let hold_raw: Option<String> = row.try_get("hold_id").map_err(db_err)?;
    let payload_raw: String = row.try_get("payload").map_err(db_err)?;
    let occurred_at_us: i64 = row.try_get("occurred_at_us").map_err(db_err)?;
    Ok(OutboxEvent {
        seq: EventSeq::new(seq),
        id,
        tenant_id,
        kind: event_kind_from_str(&kind_raw)?,
        booking_id: optional_id(booking_raw, "booking_id")?,
        hold_id: optional_id(hold_raw, "hold_id")?,
        occurred_at: us_to_ts(occurred_at_us)?,
        payload: text_to_json(&payload_raw)?,
    })
}

const RESOURCE_COLUMNS: &str = "id, tenant_id, kind, name, capacity, buffer_before_ms, buffer_after_ms, min_duration_ms, max_duration_ms, min_advance_ms, max_advance_ms, active, metadata, created_at_us, updated_at_us";
const HOLD_COLUMNS: &str = "id, tenant_id, status, expires_at_us, created_at_us, ended_at_us, confirmed_booking_id, metadata, quote";
const BOOKING_COLUMNS: &str = "id, tenant_id, status, created_at_us, updated_at_us, cancelled_at_us, completed_at_us, no_show_at_us, cancel_reason, metadata, quote";

async fn load_allocations(
    conn: &mut SqliteConnection,
    tenant: TenantId,
    owner_column: &'static str,
    owner_id: &str,
    prefer_active: bool,
) -> Result<Vec<Allocation>, StoreError> {
    // For bookings, active rows are the current allocations (rescheduling deactivates old rows);
    // if there are no active rows (cancelled booking) fall back to the historical rows.
    let active_filter = if prefer_active {
        "AND (active = 1 OR NOT EXISTS (SELECT 1 FROM resource_allocations a2 \
             WHERE a2.tenant_id = resource_allocations.tenant_id \
               AND a2.booking_id = resource_allocations.booking_id AND a2.active = 1)) "
    } else {
        ""
    };
    // `owner_column` and `active_filter` are static fragments chosen in this crate; every value
    // from a request is bound as a parameter below.
    let sql = format!(
        "SELECT resource_id, starts_at_us, ends_at_us, blocked_start_us, blocked_end_us, COUNT(*) AS units \
         FROM resource_allocations \
         WHERE tenant_id = ? AND {owner_column} = ? {active_filter}\
         GROUP BY allocation_index, resource_id \
         ORDER BY allocation_index"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.to_string())
        .bind(owner_id)
        .fetch_all(conn)
        .await
        .map_err(db_err)?;
    rows.iter().map(allocation_from_group_row).collect()
}

async fn insert_booking_row(
    conn: &mut SqliteConnection,
    booking: &Booking,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO bookings (id, tenant_id, status, created_at_us, updated_at_us, cancelled_at_us, completed_at_us, no_show_at_us, cancel_reason, metadata, quote) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(booking.id.to_string())
    .bind(booking.tenant_id.to_string())
    .bind(booking_status_to_str(booking.status)?)
    .bind(ts_to_us(booking.created_at))
    .bind(ts_to_us(booking.updated_at))
    .bind(booking.cancelled_at.map(ts_to_us))
    .bind(booking.completed_at.map(ts_to_us))
    .bind(booking.no_show_at.map(ts_to_us))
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

/// SQLite-backed [`Store`]. Clones share the same connection pool.
#[derive(Debug, Clone)]
pub struct SqliteStore {
    pool: SqlitePool,
}

impl SqliteStore {
    /// Opens (creating if missing) the SQLite database at `path`, applies migrations and returns
    /// the store. The database must be a writable local file; WAL mode is enabled.
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .filename(path.as_ref())
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_secs(5))
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await
            .map_err(db_err)?;
        Self::from_pool(pool).await
    }

    /// Wraps an existing pool (running the embedded migrations).
    pub async fn from_pool(pool: SqlitePool) -> Result<Self, StoreError> {
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|err| backend(format!("migration failed: {err}")))?;
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

#[async_trait]
impl Store for SqliteStore {
    async fn begin(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        // BEGIN IMMEDIATE takes the SQLite write lock up front; writers wait on busy_timeout.
        let tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_err)?;
        Ok(Box::new(SqliteTx { tx: Some(tx) }))
    }

    async fn snapshot(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        let tx = self.pool.begin().await.map_err(db_err)?;
        Ok(Box::new(SqliteTx { tx: Some(tx) }))
    }
}

struct SqliteTx {
    tx: Option<Transaction<'static, Sqlite>>,
}

impl SqliteTx {
    fn tx(&mut self) -> Result<&mut Transaction<'static, Sqlite>, StoreError> {
        self.tx
            .as_mut()
            .ok_or_else(|| backend("transaction already finished"))
    }
}

#[async_trait]
impl StoreTx for SqliteTx {
    async fn purge_expired_holds(&mut self, now: Timestamp) -> Result<(), StoreError> {
        let now_us = ts_to_us(now);
        let tx = self.tx()?;
        sqlx::query(
            "UPDATE resource_allocations SET active = 0 \
             WHERE active = 1 AND hold_id IN ( \
                 SELECT id FROM holds WHERE status = 'active' AND expires_at_us <= ? \
             )",
        )
        .bind(now_us)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        sqlx::query(
            "UPDATE holds SET status = 'expired', ended_at_us = expires_at_us \
             WHERE status = 'active' AND expires_at_us <= ?",
        )
        .bind(now_us)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn insert_resource(&mut self, resource: &Resource) -> Result<(), StoreError> {
        let policy = &resource.policy;
        let tx = self.tx()?;
        sqlx::query(
            "INSERT INTO resources (id, tenant_id, kind, name, capacity, buffer_before_ms, buffer_after_ms, \
                min_duration_ms, max_duration_ms, min_advance_ms, max_advance_ms, active, metadata, created_at_us, updated_at_us) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(resource.id.to_string())
        .bind(resource.tenant_id.to_string())
        .bind(resource.kind.as_str())
        .bind(&resource.name)
        .bind(i64::from(policy.capacity.get()))
        .bind(duration_to_i64(policy.buffer_before, "buffer_before")?)
        .bind(duration_to_i64(policy.buffer_after, "buffer_after")?)
        .bind(opt_duration_to_i64(policy.min_duration, "min_duration")?)
        .bind(opt_duration_to_i64(policy.max_duration, "max_duration")?)
        .bind(opt_duration_to_i64(policy.min_advance, "min_advance")?)
        .bind(opt_duration_to_i64(policy.max_advance, "max_advance")?)
        .bind(i64::from(resource.active))
        .bind(json_to_text(&resource.metadata)?)
        .bind(ts_to_us(resource.created_at))
        .bind(ts_to_us(resource.updated_at))
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn update_resource(&mut self, resource: &Resource) -> Result<(), StoreError> {
        let policy = &resource.policy;
        let tx = self.tx()?;
        let result = sqlx::query(
            "UPDATE resources SET kind = ?, name = ?, capacity = ?, buffer_before_ms = ?, buffer_after_ms = ?, \
                min_duration_ms = ?, max_duration_ms = ?, min_advance_ms = ?, max_advance_ms = ?, active = ?, \
                metadata = ?, updated_at_us = ? \
             WHERE id = ? AND tenant_id = ?",
        )
        .bind(resource.kind.as_str())
        .bind(&resource.name)
        .bind(i64::from(policy.capacity.get()))
        .bind(duration_to_i64(policy.buffer_before, "buffer_before")?)
        .bind(duration_to_i64(policy.buffer_after, "buffer_after")?)
        .bind(opt_duration_to_i64(policy.min_duration, "min_duration")?)
        .bind(opt_duration_to_i64(policy.max_duration, "max_duration")?)
        .bind(opt_duration_to_i64(policy.min_advance, "min_advance")?)
        .bind(opt_duration_to_i64(policy.max_advance, "max_advance")?)
        .bind(i64::from(resource.active))
        .bind(json_to_text(&resource.metadata)?)
        .bind(ts_to_us(resource.updated_at))
        .bind(resource.id.to_string())
        .bind(resource.tenant_id.to_string())
        .execute(&mut **tx)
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
        // Writers already hold the database write lock (BEGIN IMMEDIATE); this is a plain read.
        self.get_resource(tenant, id).await
    }

    async fn get_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError> {
        let tx = self.tx()?;
        let sql =
            format!("SELECT {RESOURCE_COLUMNS} FROM resources WHERE id = ? AND tenant_id = ?");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id.to_string())
            .bind(tenant.to_string())
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_err)?;
        row.as_ref().map(resource_from_row).transpose()
    }

    async fn list_resources(
        &mut self,
        filter: &ResourceFilter,
    ) -> Result<Vec<Resource>, StoreError> {
        let kind = filter.kind.as_ref().map(|value| value.as_str().to_string());
        let active = filter.active.map(i64::from);
        let tx = self.tx()?;
        let sql = format!(
            "SELECT {RESOURCE_COLUMNS} FROM resources \
             WHERE tenant_id = ? AND (? IS NULL OR kind = ?) AND (? IS NULL OR active = ?) \
             ORDER BY created_at_us ASC, id ASC"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(filter.tenant_id.to_string())
            .bind(kind.as_deref())
            .bind(kind.as_deref())
            .bind(active)
            .bind(active)
            .fetch_all(&mut **tx)
            .await
            .map_err(db_err)?;
        rows.iter().map(resource_from_row).collect()
    }

    async fn put_schedule(
        &mut self,
        tenant: TenantId,
        schedule: &Schedule,
    ) -> Result<(), StoreError> {
        let tx = self.tx()?;
        let tenant_s = tenant.to_string();
        let resource_s = schedule.resource_id.to_string();
        let owner: Option<String> =
            sqlx::query_scalar("SELECT tenant_id FROM resources WHERE id = ?")
                .bind(&resource_s)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db_err)?;
        if owner.as_deref() != Some(tenant_s.as_str()) {
            return Err(backend("resource does not exist for tenant"));
        }
        sqlx::query(
            "INSERT INTO schedules (resource_id, tenant_id, timezone, updated_at_us) VALUES (?, ?, ?, ?) \
             ON CONFLICT(resource_id) DO UPDATE SET tenant_id = excluded.tenant_id, timezone = excluded.timezone, \
                updated_at_us = excluded.updated_at_us",
        )
        .bind(&resource_s)
        .bind(&tenant_s)
        .bind(&schedule.timezone)
        .bind(ts_to_us(Timestamp::now()))
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        sqlx::query("DELETE FROM schedule_windows WHERE tenant_id = ? AND resource_id = ?")
            .bind(&tenant_s)
            .bind(&resource_s)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?;
        for window in &schedule.windows {
            sqlx::query(
                "INSERT INTO schedule_windows (resource_id, tenant_id, weekday, start_time, end_time) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&resource_s)
            .bind(&tenant_s)
            .bind(i64::from(window.weekday.to_monday_zero()) + 1)
            .bind(window.start.to_string())
            .bind(window.end.to_string())
            .execute(&mut **tx)
            .await
            .map_err(db_err)?;
        }
        sqlx::query("DELETE FROM schedule_exceptions WHERE tenant_id = ? AND resource_id = ?")
            .bind(&tenant_s)
            .bind(&resource_s)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?;
        for exception in &schedule.exceptions {
            let windows = serde_json::to_string(&exception.windows)
                .map_err(|err| backend(format!("exception encode error: {err}")))?;
            sqlx::query(
                "INSERT INTO schedule_exceptions (resource_id, tenant_id, local_date, closed, windows) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&resource_s)
            .bind(&tenant_s)
            .bind(exception.local_date.to_string())
            .bind(i64::from(exception.closed))
            .bind(windows)
            .execute(&mut **tx)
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
        let tx = self.tx()?;
        let tenant_s = tenant.to_string();
        let resource_s = id.to_string();
        let Some(row) =
            sqlx::query("SELECT timezone FROM schedules WHERE resource_id = ? AND tenant_id = ?")
                .bind(&resource_s)
                .bind(&tenant_s)
                .fetch_optional(&mut **tx)
                .await
                .map_err(db_err)?
        else {
            return Ok(None);
        };
        let timezone: String = row.try_get("timezone").map_err(db_err)?;
        let window_rows = sqlx::query(
            "SELECT weekday, start_time, end_time FROM schedule_windows \
             WHERE tenant_id = ? AND resource_id = ? ORDER BY weekday, start_time, end_time",
        )
        .bind(&tenant_s)
        .bind(&resource_s)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        let mut windows = Vec::with_capacity(window_rows.len());
        for row in &window_rows {
            let weekday_raw: i64 = row.try_get("weekday").map_err(db_err)?;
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
            "SELECT local_date, closed, windows FROM schedule_exceptions \
             WHERE tenant_id = ? AND resource_id = ? ORDER BY local_date",
        )
        .bind(&tenant_s)
        .bind(&resource_s)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_err)?;
        let mut exceptions = Vec::with_capacity(exception_rows.len());
        for row in &exception_rows {
            let date_raw: String = row.try_get("local_date").map_err(db_err)?;
            let closed_raw: i64 = row.try_get("closed").map_err(db_err)?;
            let windows_raw: String = row.try_get("windows").map_err(db_err)?;
            let exception_windows: Vec<CivilWindow> = serde_json::from_str(&windows_raw)
                .map_err(|err| backend(format!("exception decode error: {err}")))?;
            exceptions.push(ScheduleException {
                local_date: parse_date(&date_raw)?,
                closed: closed_raw != 0,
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
        let placeholders = vec!["?"; resources.len()].join(", ");
        let sql = format!(
            "SELECT a.resource_id, a.hold_id, a.booking_id, a.allocation_index, a.blocked_start_us, a.blocked_end_us, \
                    h.status AS hold_status, h.expires_at_us AS hold_expires_at_us, b.status AS booking_status \
             FROM resource_allocations a \
             LEFT JOIN holds h ON h.id = a.hold_id \
             LEFT JOIN bookings b ON b.id = a.booking_id \
             WHERE a.tenant_id = ? AND a.active = 1 AND a.resource_id IN ({placeholders}) \
               AND a.blocked_start_us < ? AND a.blocked_end_us > ?"
        );
        let tx = self.tx()?;
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(tenant.to_string());
        for resource in resources {
            query = query.bind(resource.to_string());
        }
        let rows = query
            .bind(ts_to_us(range.end))
            .bind(ts_to_us(range.start))
            .fetch_all(&mut **tx)
            .await
            .map_err(db_err)?;

        let now_us = ts_to_us(now);
        // (owner key, allocation_index, resource_id) -> (blocked_start, blocked_end, unit rows)
        let mut grouped: BTreeMap<(String, i64, ResourceId), (i64, i64, u32)> = BTreeMap::new();
        for row in &rows {
            let hold_id: Option<String> = row.try_get("hold_id").map_err(db_err)?;
            let booking_id: Option<String> = row.try_get("booking_id").map_err(db_err)?;
            let counts = if hold_id.is_some() {
                let status: Option<String> = row.try_get("hold_status").map_err(db_err)?;
                let expires_at: Option<i64> = row.try_get("hold_expires_at_us").map_err(db_err)?;
                status.as_deref() == Some("active")
                    && expires_at.is_some_and(|value| value > now_us)
            } else if booking_id.is_some() {
                let status: Option<String> = row.try_get("booking_status").map_err(db_err)?;
                status.as_deref() != Some("cancelled")
            } else {
                false
            };
            if !counts {
                continue;
            }
            let owner_key = match (&hold_id, &booking_id) {
                (Some(id), _) => format!("h:{id}"),
                (_, Some(id)) => format!("b:{id}"),
                _ => continue,
            };
            let allocation_index: i64 = row.try_get("allocation_index").map_err(db_err)?;
            let resource_id: ResourceId = row_id(row, "resource_id")?;
            let blocked_start: i64 = row.try_get("blocked_start_us").map_err(db_err)?;
            let blocked_end: i64 = row.try_get("blocked_end_us").map_err(db_err)?;
            let entry = grouped
                .entry((owner_key, allocation_index, resource_id))
                .or_insert((blocked_start, blocked_end, 0));
            entry.0 = entry.0.min(blocked_start);
            entry.1 = entry.1.max(blocked_end);
            entry.2 += 1;
        }
        let mut result = Vec::with_capacity(grouped.len());
        for ((_, _, resource_id), (blocked_start, blocked_end, units)) in grouped {
            result.push(AllocationRow {
                resource_id,
                blocked: TimeRange::new(us_to_ts(blocked_start)?, us_to_ts(blocked_end)?)
                    .map_err(|err| backend(err.to_string()))?,
                units: NonZeroU32::new(units).ok_or_else(|| backend("zero allocation units"))?,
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
        let tx = self.tx()?;
        let tenant_s = tenant.to_string();
        let (hold_id, booking_id) = match owner {
            AllocationOwner::Hold(id) => (Some(id.to_string()), None),
            AllocationOwner::Booking(id) => (None, Some(id.to_string())),
        };
        for (allocation_index, allocation) in allocations.iter().enumerate() {
            let allocation_index =
                i64::try_from(allocation_index).map_err(|_| backend("too many allocations"))?;
            for unit_index in 0..allocation.units.get() {
                sqlx::query(
                    "INSERT INTO resource_allocations (tenant_id, resource_id, allocation_index, unit_index, \
                        hold_id, booking_id, starts_at_us, ends_at_us, blocked_start_us, blocked_end_us, active) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1)",
                )
                .bind(&tenant_s)
                .bind(allocation.resource_id.to_string())
                .bind(allocation_index)
                .bind(i64::from(unit_index))
                .bind(hold_id.as_deref())
                .bind(booking_id.as_deref())
                .bind(ts_to_us(allocation.starts_at))
                .bind(ts_to_us(allocation.ends_at))
                .bind(ts_to_us(allocation.blocked_start))
                .bind(ts_to_us(allocation.blocked_end))
                .execute(&mut **tx)
                .await
                .map_err(db_err)?;
            }
        }
        Ok(())
    }

    async fn insert_hold(&mut self, hold: &Hold) -> Result<(), StoreError> {
        let tx = self.tx()?;
        sqlx::query(
            "INSERT INTO holds (id, tenant_id, status, expires_at_us, created_at_us, ended_at_us, \
                confirmed_booking_id, metadata, quote) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(hold.id.to_string())
        .bind(hold.tenant_id.to_string())
        .bind(hold_status_to_str(hold.status)?)
        .bind(ts_to_us(hold.expires_at))
        .bind(ts_to_us(hold.created_at))
        .bind(hold.ended_at.map(ts_to_us))
        .bind(hold.confirmed_booking_id.map(|id| id.to_string()))
        .bind(json_to_text(&hold.metadata)?)
        .bind(
            hold.quote
                .as_ref()
                .map(|quote| json_to_text(quote.value()))
                .transpose()?,
        )
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn get_hold(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<Hold>, StoreError> {
        let tx = self.tx()?;
        let sql = format!("SELECT {HOLD_COLUMNS} FROM holds WHERE id = ? AND tenant_id = ?");
        let id_s = id.to_string();
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&id_s)
            .bind(tenant.to_string())
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut hold = hold_from_row(&row)?;
        hold.allocations = load_allocations(tx, tenant, "hold_id", &id_s, false).await?;
        Ok(Some(hold))
    }

    async fn transition_hold(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        to: HoldStatus,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let tx = self.tx()?;
        let tenant_s = tenant.to_string();
        let id_s = id.to_string();
        let result = sqlx::query(
            "UPDATE holds SET status = ?, ended_at_us = ? WHERE id = ? AND tenant_id = ?",
        )
        .bind(hold_status_to_str(to)?)
        .bind(ts_to_us(at))
        .bind(&id_s)
        .bind(&tenant_s)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        if result.rows_affected() != 1 {
            return Err(backend("hold to transition does not exist"));
        }
        if matches!(to, HoldStatus::Released | HoldStatus::Expired) {
            sqlx::query(
                "UPDATE resource_allocations SET active = 0 WHERE tenant_id = ? AND hold_id = ? AND active = 1",
            )
            .bind(&tenant_s)
            .bind(&id_s)
            .execute(&mut **tx)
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
        let tx = self.tx()?;
        let tenant_s = tenant.to_string();
        let hold_s = hold_id.to_string();
        let booking_s = booking.id.to_string();
        insert_booking_row(tx, booking).await?;
        sqlx::query(
            "UPDATE resource_allocations SET hold_id = NULL, booking_id = ? \
             WHERE tenant_id = ? AND hold_id = ? AND active = 1",
        )
        .bind(&booking_s)
        .bind(&tenant_s)
        .bind(&hold_s)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        let result = sqlx::query(
            "UPDATE holds SET status = 'confirmed', ended_at_us = ?, confirmed_booking_id = ? \
             WHERE id = ? AND tenant_id = ?",
        )
        .bind(ts_to_us(at))
        .bind(&booking_s)
        .bind(&hold_s)
        .bind(&tenant_s)
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        if result.rows_affected() != 1 {
            return Err(backend("hold to confirm does not exist"));
        }
        Ok(())
    }

    async fn insert_booking(&mut self, booking: &Booking) -> Result<(), StoreError> {
        let tx = self.tx()?;
        insert_booking_row(tx, booking).await
    }

    async fn get_booking(
        &mut self,
        tenant: TenantId,
        id: BookingId,
    ) -> Result<Option<Booking>, StoreError> {
        let tx = self.tx()?;
        let sql = format!("SELECT {BOOKING_COLUMNS} FROM bookings WHERE id = ? AND tenant_id = ?");
        let id_s = id.to_string();
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&id_s)
            .bind(tenant.to_string())
            .fetch_optional(&mut **tx)
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut booking = booking_from_row(&row)?;
        booking.allocations = load_allocations(tx, tenant, "booking_id", &id_s, true).await?;
        Ok(Some(booking))
    }

    async fn list_bookings(
        &mut self,
        filter: &BookingFilter,
        page: PageRequest,
    ) -> Result<Vec<Booking>, StoreError> {
        let mut qb = QueryBuilder::<Sqlite>::new(format!(
            "SELECT {BOOKING_COLUMNS} FROM bookings b WHERE b.tenant_id = "
        ));
        qb.push_bind(filter.tenant_id.to_string());
        if !filter.statuses.is_empty() {
            qb.push(" AND b.status IN (");
            for (index, status) in filter.statuses.iter().enumerate() {
                if index > 0 {
                    qb.push(", ");
                }
                qb.push_bind(booking_status_to_str(*status)?);
            }
            qb.push(")");
        }
        if let Some(resource_id) = filter.resource_id {
            qb.push(
                " AND EXISTS (SELECT 1 FROM resource_allocations a WHERE a.tenant_id = b.tenant_id \
                  AND a.booking_id = b.id AND a.resource_id = ",
            );
            qb.push_bind(resource_id.to_string());
            qb.push(")");
        }
        if let Some(range) = &filter.overlapping {
            qb.push(
                " AND EXISTS (SELECT 1 FROM resource_allocations a WHERE a.tenant_id = b.tenant_id \
                  AND a.booking_id = b.id AND a.starts_at_us < ",
            );
            qb.push_bind(ts_to_us(range.end));
            qb.push(" AND a.ends_at_us > ");
            qb.push_bind(ts_to_us(range.start));
            qb.push(")");
        }
        if let Some(cursor) = page.after {
            qb.push(" AND (b.created_at_us < ");
            qb.push_bind(ts_to_us(cursor.created_at));
            qb.push(" OR (b.created_at_us = ");
            qb.push_bind(ts_to_us(cursor.created_at));
            qb.push(" AND b.id < ");
            qb.push_bind(cursor.id.to_string());
            qb.push("))");
        }
        qb.push(" ORDER BY b.created_at_us DESC, b.id DESC LIMIT ");
        qb.push_bind(i64::try_from(page.limit).map_err(|_| backend("page limit overflow"))?);
        let tx = self.tx()?;
        let rows = qb.build().fetch_all(&mut **tx).await.map_err(db_err)?;
        let mut bookings = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut booking = booking_from_row(row)?;
            let id_s = booking.id.to_string();
            booking.allocations =
                load_allocations(tx, filter.tenant_id, "booking_id", &id_s, true).await?;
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
        let tx = self.tx()?;
        let at_us = ts_to_us(at);
        let id_s = id.to_string();
        let tenant_s = tenant.to_string();
        let result = match status {
            BookingStatus::Cancelled => sqlx::query(
                "UPDATE bookings SET status = 'cancelled', updated_at_us = ?, cancelled_at_us = ?, cancel_reason = ? \
                 WHERE id = ? AND tenant_id = ?",
            )
            .bind(at_us)
            .bind(at_us)
            .bind(reason)
            .bind(&id_s)
            .bind(&tenant_s)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?,
            BookingStatus::Completed => sqlx::query(
                "UPDATE bookings SET status = 'completed', updated_at_us = ?, completed_at_us = ? \
                 WHERE id = ? AND tenant_id = ?",
            )
            .bind(at_us)
            .bind(at_us)
            .bind(&id_s)
            .bind(&tenant_s)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?,
            BookingStatus::NoShow => sqlx::query(
                "UPDATE bookings SET status = 'no_show', updated_at_us = ?, no_show_at_us = ? \
                 WHERE id = ? AND tenant_id = ?",
            )
            .bind(at_us)
            .bind(at_us)
            .bind(&id_s)
            .bind(&tenant_s)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?,
            BookingStatus::Confirmed => sqlx::query(
                "UPDATE bookings SET status = 'confirmed', updated_at_us = ? WHERE id = ? AND tenant_id = ?",
            )
            .bind(at_us)
            .bind(&id_s)
            .bind(&tenant_s)
            .execute(&mut **tx)
            .await
            .map_err(db_err)?,
            other => return Err(backend(format!("unsupported booking status: {other:?}"))),
        };
        if result.rows_affected() != 1 {
            return Err(backend("booking to update does not exist"));
        }
        if release_allocations {
            sqlx::query(
                "UPDATE resource_allocations SET active = 0 WHERE tenant_id = ? AND booking_id = ? AND active = 1",
            )
            .bind(&tenant_s)
            .bind(&id_s)
            .execute(&mut **tx)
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
        let tx = self.tx()?;
        sqlx::query(
            "UPDATE resource_allocations SET active = 0 \
             WHERE tenant_id = ? AND booking_id = ? AND active = 1",
        )
        .bind(tenant.to_string())
        .bind(booking_id.to_string())
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn update_booking_reschedule(
        &mut self,
        tenant: TenantId,
        booking: &Booking,
    ) -> Result<(), StoreError> {
        let tx = self.tx()?;
        let result = sqlx::query(
            "UPDATE bookings SET updated_at_us = ?, quote = ? WHERE id = ? AND tenant_id = ?",
        )
        .bind(ts_to_us(booking.updated_at))
        .bind(
            booking
                .quote
                .as_ref()
                .map(|quote| json_to_text(quote.value()))
                .transpose()?,
        )
        .bind(booking.id.to_string())
        .bind(tenant.to_string())
        .execute(&mut **tx)
        .await
        .map_err(db_err)?;
        if result.rows_affected() != 1 {
            return Err(backend("booking to update does not exist"));
        }
        Ok(())
    }

    async fn append_events(&mut self, events: &[NewEvent]) -> Result<(), StoreError> {
        let tx = self.tx()?;
        for event in events {
            sqlx::query(
                "INSERT INTO outbox_events (id, tenant_id, kind, booking_id, hold_id, payload, occurred_at_us) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(event.id.to_string())
            .bind(event.tenant_id.to_string())
            .bind(event_kind_to_str(event.kind)?)
            .bind(event.booking_id.map(|id| id.to_string()))
            .bind(event.hold_id.map(|id| id.to_string()))
            .bind(json_to_text(&event.payload)?)
            .bind(ts_to_us(event.occurred_at))
            .execute(&mut **tx)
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
        let tx = self.tx()?;
        let rows = sqlx::query(
            "SELECT seq, id, tenant_id, kind, booking_id, hold_id, payload, occurred_at_us \
             FROM outbox_events WHERE tenant_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
        )
        .bind(tenant.to_string())
        .bind(after.map_or(0, EventSeq::get))
        .bind(i64::from(limit))
        .fetch_all(&mut **tx)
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
