//! Storage backend for the reference server: delegates domain operations to a `booking-core`
//! store and owns the HTTP-layer tables (`api_keys`, `idempotency_keys`).

use async_trait::async_trait;
use booking_core::{
    Allocation, AllocationOwner, AllocationRow, Booking, BookingFilter, BookingId, BookingStatus,
    EventSeq, Hold, HoldId, HoldStatus, NewEvent, OutboxEvent, PageRequest, Resource,
    ResourceFilter, ResourceId, Schedule, Store, StoreError, StoreTx, TenantId, TimeRange,
    Timestamp,
};
use sha2::{Digest, Sha256};
use sqlx::Row;
use tracing::Instrument;
use uuid::Uuid;

#[cfg(feature = "store-postgres")]
use sqlx::types::chrono::{DateTime, Utc};

const IDEMPOTENCY_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const IDEMPOTENCY_STALE_MS: i64 = 60 * 1000;

/// A freshly created API key. The plaintext `key` is shown once and never stored.
#[derive(Debug, Clone)]
pub struct CreatedApiKey {
    pub id: Uuid,
    pub tenant_id: TenantId,
    pub key: String,
}

/// Public metadata for an API key (never includes the token or its hash).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiKeySummary {
    pub id: Uuid,
    pub label: Option<String>,
    pub created_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
}

/// Summary returned by [`Backend::sweep`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    pub idempotency_keys_deleted: u64,
    pub outbox_events_deleted: u64,
}

/// Decision returned when starting an idempotent operation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum IdempotencyBegin {
    /// No live record for the key; the caller owns execution and must complete or abort it.
    Proceed,
    /// Same key + same request hash, already completed: replay this response.
    Replay { status: u16, body: String },
    /// Same key, different request body.
    Conflict,
    /// Same key, first request still running.
    InProgress,
}

fn db_backend(err: sqlx::Error) -> StoreError {
    StoreError::Backend(err.to_string())
}

fn ms_timestamp(millis: i64) -> Result<Timestamp, StoreError> {
    Timestamp::from_millisecond(millis).map_err(|err| StoreError::Backend(err.to_string()))
}

/// SHA-256 of an API key or idempotency request body.
pub fn hash_bytes(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

/// Generates a new 256-bit bearer token (`bk_` + 64 hex characters).
fn generate_token() -> String {
    format!("bk_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

#[cfg(feature = "store-postgres")]
fn pg_ts(ts: Timestamp) -> Result<DateTime<Utc>, StoreError> {
    DateTime::from_timestamp_millis(ts.as_millisecond())
        .ok_or_else(|| StoreError::Backend("timestamp is outside the supported range".into()))
}

#[cfg(feature = "store-sqlite")]
const SQLITE_SERVER_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS api_keys (
    id              TEXT PRIMARY KEY NOT NULL,
    tenant_id       TEXT NOT NULL,
    key_hash        BLOB NOT NULL UNIQUE,
    label           TEXT,
    created_at_us   INTEGER NOT NULL,
    last_used_at_us INTEGER,
    revoked_at_us   INTEGER
) STRICT;

CREATE TABLE IF NOT EXISTS idempotency_keys (
    tenant_id       TEXT NOT NULL,
    scope           TEXT NOT NULL,
    key             TEXT NOT NULL,
    state           TEXT NOT NULL CHECK (state IN ('in_progress', 'completed')),
    request_hash    BLOB NOT NULL,
    response_status INTEGER,
    response_body   TEXT,
    created_at_us   INTEGER NOT NULL,
    expires_at_us   INTEGER NOT NULL,
    PRIMARY KEY (tenant_id, scope, key)
) STRICT;

CREATE INDEX IF NOT EXISTS idempotency_keys_expires_idx ON idempotency_keys (expires_at_us);
"#;

#[cfg(feature = "store-postgres")]
const POSTGRES_SERVER_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS api_keys (
    id            uuid PRIMARY KEY,
    tenant_id     uuid NOT NULL,
    key_hash      bytea NOT NULL UNIQUE,
    label         text,
    created_at    timestamptz NOT NULL,
    last_used_at  timestamptz,
    revoked_at    timestamptz
);

CREATE TABLE IF NOT EXISTS idempotency_keys (
    tenant_id       uuid NOT NULL,
    scope           text NOT NULL,
    key             text NOT NULL,
    state           text NOT NULL CHECK (state IN ('in_progress', 'completed')),
    request_hash    bytea NOT NULL,
    response_status integer,
    response_body   text,
    created_at      timestamptz NOT NULL,
    expires_at      timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, scope, key)
);

CREATE INDEX IF NOT EXISTS idempotency_keys_expires_idx ON idempotency_keys (expires_at);
"#;

/// Store used by `bookingd`. Selected at compile time with the `store-sqlite` and/or
/// `store-postgres` features; the URL scheme decides which one is opened at runtime.
#[derive(Clone)]
pub enum Backend {
    #[cfg(feature = "store-sqlite")]
    Sqlite(booking_store_sqlite::SqliteStore),
    #[cfg(feature = "store-postgres")]
    Postgres(booking_store_postgres::PostgresStore),
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(_) => f.write_str("Backend::Sqlite"),
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(_) => f.write_str("Backend::Postgres"),
        }
    }
}

impl Backend {
    /// Opens the database named by `database` (`postgres://...` / `postgresql://...` for
    /// PostgreSQL; anything else is treated as a SQLite file path, optionally `sqlite://path`),
    /// runs core migrations and creates the server tables.
    pub async fn connect(database: &str) -> Result<Self, StoreError> {
        if database.starts_with("postgres://") || database.starts_with("postgresql://") {
            #[cfg(feature = "store-postgres")]
            {
                let store = booking_store_postgres::PostgresStore::connect(database).await?;
                let backend = Self::Postgres(store);
                backend.run_server_migrations().await?;
                Ok(backend)
            }
            #[cfg(not(feature = "store-postgres"))]
            {
                let _ = database;
                Err(StoreError::Backend(
                    "PostgreSQL support is not compiled in; build with --features store-postgres"
                        .into(),
                ))
            }
        } else {
            #[cfg(feature = "store-sqlite")]
            {
                let path = database.strip_prefix("sqlite://").unwrap_or(database);
                let store = booking_store_sqlite::SqliteStore::connect(path).await?;
                let backend = Self::Sqlite(store);
                backend.run_server_migrations().await?;
                Ok(backend)
            }
            #[cfg(not(feature = "store-sqlite"))]
            {
                let _ = database;
                Err(StoreError::Backend(
                    "SQLite support is not compiled in; build with --features store-sqlite".into(),
                ))
            }
        }
    }

    async fn run_server_migrations(&self) -> Result<(), StoreError> {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                sqlx::raw_sql(SQLITE_SERVER_SCHEMA)
                    .execute(store.pool())
                    .await
                    .map_err(db_backend)?;
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                sqlx::raw_sql(POSTGRES_SERVER_SCHEMA)
                    .execute(store.pool())
                    .await
                    .map_err(db_backend)?;
            }
        }
        Ok(())
    }

    /// Checks that the database answers a trivial query.
    pub async fn ping(&self) -> Result<(), StoreError> {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                sqlx::query("SELECT 1")
                    .execute(store.pool())
                    .await
                    .map_err(db_backend)?;
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                sqlx::query("SELECT 1")
                    .execute(store.pool())
                    .await
                    .map_err(db_backend)?;
            }
        }
        Ok(())
    }

    /// Creates a new API key bound to `tenant`. Only the SHA-256 hash is persisted.
    pub async fn create_api_key(
        &self,
        tenant: TenantId,
        label: Option<&str>,
        now: Timestamp,
    ) -> Result<CreatedApiKey, StoreError> {
        let id = Uuid::new_v4();
        let token = generate_token();
        let hash = hash_bytes(token.as_bytes());
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                sqlx::query(
                    "INSERT INTO api_keys (id, tenant_id, key_hash, label, created_at_us) VALUES (?, ?, ?, ?, ?)",
                )
                .bind(id.to_string())
                .bind(tenant.to_string())
                .bind(hash)
                .bind(label)
                .bind(now.as_microsecond())
                .execute(store.pool())
                .await
                .map_err(db_backend)?;
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                sqlx::query(
                    "INSERT INTO api_keys (id, tenant_id, key_hash, label, created_at) VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(id)
                .bind(tenant.as_uuid())
                .bind(hash)
                .bind(label)
                .bind(pg_ts(now)?)
                .execute(store.pool())
                .await
                .map_err(db_backend)?;
            }
        }
        Ok(CreatedApiKey {
            id,
            tenant_id: tenant,
            key: token,
        })
    }

    /// Resolves a bearer token to its tenant, or `None` if unknown or revoked.
    pub async fn lookup_api_key(&self, token: &str) -> Result<Option<TenantId>, StoreError> {
        let hash = hash_bytes(token.as_bytes());
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                let tenant: Option<String> = sqlx::query_scalar(
                    "SELECT tenant_id FROM api_keys WHERE key_hash = ? AND revoked_at_us IS NULL",
                )
                .bind(hash)
                .fetch_optional(store.pool())
                .await
                .map_err(db_backend)?;
                tenant
                    .map(|raw| {
                        raw.parse::<TenantId>().map_err(|err| {
                            StoreError::Backend(format!("invalid tenant_id in api_keys: {err}"))
                        })
                    })
                    .transpose()
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                let tenant: Option<Uuid> = sqlx::query_scalar(
                    "SELECT tenant_id FROM api_keys WHERE key_hash = $1 AND revoked_at IS NULL",
                )
                .bind(hash)
                .fetch_optional(store.pool())
                .await
                .map_err(db_backend)?;
                Ok(tenant.map(TenantId::from_uuid))
            }
        }
    }

    /// Lists every API key of `tenant` (active and revoked), newest first.
    pub async fn list_api_keys(&self, tenant: TenantId) -> Result<Vec<ApiKeySummary>, StoreError> {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                let rows = sqlx::query(
                    "SELECT id, label, created_at_us, revoked_at_us FROM api_keys \
                     WHERE tenant_id = ? ORDER BY created_at_us DESC, id ASC",
                )
                .bind(tenant.to_string())
                .fetch_all(store.pool())
                .await
                .map_err(db_backend)?;
                let mut keys = Vec::with_capacity(rows.len());
                for row in rows {
                    let raw_id: String = row.try_get("id").map_err(db_backend)?;
                    let id = Uuid::parse_str(&raw_id).map_err(|err| {
                        StoreError::Backend(format!("invalid api key id in api_keys: {err}"))
                    })?;
                    let created_us: i64 = row.try_get("created_at_us").map_err(db_backend)?;
                    let revoked_us: Option<i64> =
                        row.try_get("revoked_at_us").map_err(db_backend)?;
                    keys.push(ApiKeySummary {
                        id,
                        label: row.try_get("label").map_err(db_backend)?,
                        created_at: ms_timestamp(created_us / 1000)?,
                        revoked_at: revoked_us.map(|us| ms_timestamp(us / 1000)).transpose()?,
                    });
                }
                Ok(keys)
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                let rows = sqlx::query(
                    "SELECT id, label, created_at, revoked_at FROM api_keys \
                     WHERE tenant_id = $1 ORDER BY created_at DESC, id ASC",
                )
                .bind(tenant.as_uuid())
                .fetch_all(store.pool())
                .await
                .map_err(db_backend)?;
                let mut keys = Vec::with_capacity(rows.len());
                for row in rows {
                    let created: DateTime<Utc> = row.try_get("created_at").map_err(db_backend)?;
                    let revoked: Option<DateTime<Utc>> =
                        row.try_get("revoked_at").map_err(db_backend)?;
                    keys.push(ApiKeySummary {
                        id: row.try_get("id").map_err(db_backend)?,
                        label: row.try_get("label").map_err(db_backend)?,
                        created_at: ms_timestamp(created.timestamp_millis())?,
                        revoked_at: revoked
                            .map(|ts| ms_timestamp(ts.timestamp_millis()))
                            .transpose()?,
                    });
                }
                Ok(keys)
            }
        }
    }

    /// Atomically revokes `key_id` and creates a replacement key for the same tenant.
    /// Returns `None` when the key does not exist for that tenant or is already revoked.
    pub async fn rotate_api_key(
        &self,
        tenant: TenantId,
        key_id: Uuid,
        label: Option<&str>,
        now: Timestamp,
    ) -> Result<Option<CreatedApiKey>, StoreError> {
        let new_id = Uuid::new_v4();
        let token = generate_token();
        let hash = hash_bytes(token.as_bytes());
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                let mut tx = store.pool().begin().await.map_err(db_backend)?;
                let revoked = sqlx::query(
                    "UPDATE api_keys SET revoked_at_us = ? \
                     WHERE id = ? AND tenant_id = ? AND revoked_at_us IS NULL",
                )
                .bind(now.as_microsecond())
                .bind(key_id.to_string())
                .bind(tenant.to_string())
                .execute(&mut *tx)
                .await
                .map_err(db_backend)?
                .rows_affected();
                if revoked == 0 {
                    return Ok(None);
                }
                sqlx::query(
                    "INSERT INTO api_keys (id, tenant_id, key_hash, label, created_at_us) \
                     VALUES (?, ?, ?, ?, ?)",
                )
                .bind(new_id.to_string())
                .bind(tenant.to_string())
                .bind(hash)
                .bind(label)
                .bind(now.as_microsecond())
                .execute(&mut *tx)
                .await
                .map_err(db_backend)?;
                tx.commit().await.map_err(db_backend)?;
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                let mut tx = store.pool().begin().await.map_err(db_backend)?;
                let revoked = sqlx::query(
                    "UPDATE api_keys SET revoked_at = $1 \
                     WHERE id = $2 AND tenant_id = $3 AND revoked_at IS NULL",
                )
                .bind(pg_ts(now)?)
                .bind(key_id)
                .bind(tenant.as_uuid())
                .execute(&mut *tx)
                .await
                .map_err(db_backend)?
                .rows_affected();
                if revoked == 0 {
                    return Ok(None);
                }
                sqlx::query(
                    "INSERT INTO api_keys (id, tenant_id, key_hash, label, created_at) \
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(new_id)
                .bind(tenant.as_uuid())
                .bind(hash)
                .bind(label)
                .bind(pg_ts(now)?)
                .execute(&mut *tx)
                .await
                .map_err(db_backend)?;
                tx.commit().await.map_err(db_backend)?;
            }
        }
        Ok(Some(CreatedApiKey {
            id: new_id,
            tenant_id: tenant,
            key: token,
        }))
    }

    /// Starts (or looks up) an idempotent operation. See [`IdempotencyBegin`].
    pub async fn begin_idempotency(
        &self,
        tenant: TenantId,
        scope: &str,
        key: &str,
        request_hash: &[u8],
        now: Timestamp,
    ) -> Result<IdempotencyBegin, StoreError> {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                let pool = store.pool();
                let now_us = now.as_microsecond();
                let expires_us = now_us + IDEMPOTENCY_TTL_MS * 1000;
                let tenant_s = tenant.to_string();
                sqlx::query(
                    "DELETE FROM idempotency_keys WHERE tenant_id = ? AND scope = ? AND key = ? AND expires_at_us <= ?",
                )
                .bind(&tenant_s)
                .bind(scope)
                .bind(key)
                .bind(now_us)
                .execute(pool)
                .await
                .map_err(db_backend)?;
                let inserted = sqlx::query(
                    "INSERT INTO idempotency_keys (tenant_id, scope, key, state, request_hash, created_at_us, expires_at_us) \
                     VALUES (?, ?, ?, 'in_progress', ?, ?, ?) \
                     ON CONFLICT(tenant_id, scope, key) DO NOTHING",
                )
                .bind(&tenant_s)
                .bind(scope)
                .bind(key)
                .bind(request_hash)
                .bind(now_us)
                .bind(expires_us)
                .execute(pool)
                .await
                .map_err(db_backend)?
                .rows_affected()
                    == 1;
                if inserted {
                    return Ok(IdempotencyBegin::Proceed);
                }
                let row = sqlx::query(
                    "SELECT state, request_hash, response_status, response_body, created_at_us \
                     FROM idempotency_keys WHERE tenant_id = ? AND scope = ? AND key = ?",
                )
                .bind(&tenant_s)
                .bind(scope)
                .bind(key)
                .fetch_optional(pool)
                .await
                .map_err(db_backend)?;
                let Some(row) = row else {
                    return Ok(IdempotencyBegin::InProgress);
                };
                let state: String = row.try_get("state").map_err(db_backend)?;
                let stored_hash: Vec<u8> = row.try_get("request_hash").map_err(db_backend)?;
                if state == "completed" {
                    if stored_hash != request_hash {
                        return Ok(IdempotencyBegin::Conflict);
                    }
                    let status: Option<i32> = row.try_get("response_status").map_err(db_backend)?;
                    let body: Option<String> = row.try_get("response_body").map_err(db_backend)?;
                    return match (status, body) {
                        (Some(status), Some(body)) => Ok(IdempotencyBegin::Replay {
                            status: status as u16,
                            body,
                        }),
                        _ => Err(StoreError::Backend(
                            "completed idempotency row is missing its response".into(),
                        )),
                    };
                }
                let created_at_us: i64 = row.try_get("created_at_us").map_err(db_backend)?;
                let stale_before = now_us - IDEMPOTENCY_STALE_MS * 1000;
                if created_at_us > stale_before {
                    return Ok(IdempotencyBegin::InProgress);
                }
                let reclaimed = sqlx::query(
                    "UPDATE idempotency_keys SET request_hash = ?, created_at_us = ?, expires_at_us = ? \
                     WHERE tenant_id = ? AND scope = ? AND key = ? AND state = 'in_progress' AND created_at_us <= ?",
                )
                .bind(request_hash)
                .bind(now_us)
                .bind(expires_us)
                .bind(&tenant_s)
                .bind(scope)
                .bind(key)
                .bind(stale_before)
                .execute(pool)
                .await
                .map_err(db_backend)?
                .rows_affected()
                    == 1;
                Ok(if reclaimed {
                    IdempotencyBegin::Proceed
                } else {
                    IdempotencyBegin::InProgress
                })
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                let pool = store.pool();
                let now_pg = pg_ts(now)?;
                let shifted = |delta_ms: i64| -> Result<DateTime<Utc>, StoreError> {
                    let millis = now
                        .as_millisecond()
                        .checked_add(delta_ms)
                        .ok_or_else(|| StoreError::Backend("timestamp overflow".into()))?;
                    let ts = Timestamp::from_millisecond(millis)
                        .map_err(|err| StoreError::Backend(err.to_string()))?;
                    pg_ts(ts)
                };
                let expires_pg = shifted(IDEMPOTENCY_TTL_MS)?;
                let stale_before = shifted(-IDEMPOTENCY_STALE_MS)?;
                let tenant_uuid = tenant.as_uuid();
                sqlx::query(
                    "DELETE FROM idempotency_keys WHERE tenant_id = $1 AND scope = $2 AND key = $3 AND expires_at <= $4",
                )
                .bind(tenant_uuid)
                .bind(scope)
                .bind(key)
                .bind(now_pg)
                .execute(pool)
                .await
                .map_err(db_backend)?;
                let inserted = sqlx::query(
                    "INSERT INTO idempotency_keys (tenant_id, scope, key, state, request_hash, created_at, expires_at) \
                     VALUES ($1, $2, $3, 'in_progress', $4, $5, $6) \
                     ON CONFLICT (tenant_id, scope, key) DO NOTHING",
                )
                .bind(tenant_uuid)
                .bind(scope)
                .bind(key)
                .bind(request_hash)
                .bind(now_pg)
                .bind(expires_pg)
                .execute(pool)
                .await
                .map_err(db_backend)?
                .rows_affected()
                    == 1;
                if inserted {
                    return Ok(IdempotencyBegin::Proceed);
                }
                let row = sqlx::query(
                    "SELECT state, request_hash, response_status, response_body, created_at \
                     FROM idempotency_keys WHERE tenant_id = $1 AND scope = $2 AND key = $3",
                )
                .bind(tenant_uuid)
                .bind(scope)
                .bind(key)
                .fetch_optional(pool)
                .await
                .map_err(db_backend)?;
                let Some(row) = row else {
                    return Ok(IdempotencyBegin::InProgress);
                };
                let state: String = row.try_get("state").map_err(db_backend)?;
                let stored_hash: Vec<u8> = row.try_get("request_hash").map_err(db_backend)?;
                if state == "completed" {
                    if stored_hash != request_hash {
                        return Ok(IdempotencyBegin::Conflict);
                    }
                    let status: Option<i32> = row.try_get("response_status").map_err(db_backend)?;
                    let body: Option<String> = row.try_get("response_body").map_err(db_backend)?;
                    return match (status, body) {
                        (Some(status), Some(body)) => Ok(IdempotencyBegin::Replay {
                            status: status as u16,
                            body,
                        }),
                        _ => Err(StoreError::Backend(
                            "completed idempotency row is missing its response".into(),
                        )),
                    };
                }
                let created_at: DateTime<Utc> = row.try_get("created_at").map_err(db_backend)?;
                if created_at > stale_before {
                    return Ok(IdempotencyBegin::InProgress);
                }
                let reclaimed = sqlx::query(
                    "UPDATE idempotency_keys SET request_hash = $1, created_at = $2, expires_at = $3 \
                     WHERE tenant_id = $4 AND scope = $5 AND key = $6 AND state = 'in_progress' AND created_at <= $7",
                )
                .bind(request_hash)
                .bind(now_pg)
                .bind(expires_pg)
                .bind(tenant_uuid)
                .bind(scope)
                .bind(key)
                .bind(stale_before)
                .execute(pool)
                .await
                .map_err(db_backend)?
                .rows_affected()
                    == 1;
                Ok(if reclaimed {
                    IdempotencyBegin::Proceed
                } else {
                    IdempotencyBegin::InProgress
                })
            }
        }
    }

    /// Stores the successful response for an idempotency key.
    pub async fn complete_idempotency(
        &self,
        tenant: TenantId,
        scope: &str,
        key: &str,
        response_status: u16,
        response_body: &str,
    ) -> Result<(), StoreError> {
        let status = i32::from(response_status);
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                sqlx::query(
                    "UPDATE idempotency_keys SET state = 'completed', response_status = ?, response_body = ? \
                     WHERE tenant_id = ? AND scope = ? AND key = ?",
                )
                .bind(status)
                .bind(response_body)
                .bind(tenant.to_string())
                .bind(scope)
                .bind(key)
                .execute(store.pool())
                .await
                .map_err(db_backend)?;
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                sqlx::query(
                    "UPDATE idempotency_keys SET state = 'completed', response_status = $1, response_body = $2 \
                     WHERE tenant_id = $3 AND scope = $4 AND key = $5",
                )
                .bind(status)
                .bind(response_body)
                .bind(tenant.as_uuid())
                .bind(scope)
                .bind(key)
                .execute(store.pool())
                .await
                .map_err(db_backend)?;
            }
        }
        Ok(())
    }

    /// Revokes an API key of `tenant`. Returns `true` when a live key was revoked, `false` when
    /// the key does not exist for that tenant or was already revoked.
    pub async fn revoke_api_key(
        &self,
        tenant: TenantId,
        key_id: Uuid,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                let rows = sqlx::query(
                    "UPDATE api_keys SET revoked_at_us = ? \
                     WHERE id = ? AND tenant_id = ? AND revoked_at_us IS NULL",
                )
                .bind(now.as_microsecond())
                .bind(key_id.to_string())
                .bind(tenant.to_string())
                .execute(store.pool())
                .await
                .map_err(db_backend)?
                .rows_affected();
                Ok(rows == 1)
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                let rows = sqlx::query(
                    "UPDATE api_keys SET revoked_at = $1 \
                     WHERE id = $2 AND tenant_id = $3 AND revoked_at IS NULL",
                )
                .bind(pg_ts(now)?)
                .bind(key_id)
                .bind(tenant.as_uuid())
                .execute(store.pool())
                .await
                .map_err(db_backend)?
                .rows_affected();
                Ok(rows == 1)
            }
        }
    }

    /// Maintenance pass:
    /// 1. purges expired holds through a write transaction (marks them `expired` and releases
    ///    their allocations);
    /// 2. deletes expired idempotency keys;
    /// 3. when `outbox_retention_days` is set, deletes outbox events older than that many days.
    pub async fn sweep(
        &self,
        now: Timestamp,
        outbox_retention_days: Option<u64>,
    ) -> Result<SweepReport, StoreError> {
        let mut tx = self.begin().await?;
        tx.purge_expired_holds(now).await?;
        tx.commit().await?;

        let outbox_cutoff_ms = outbox_retention_days.map(|days| {
            let retention_ms = i64::try_from(days)
                .unwrap_or(i64::MAX)
                .saturating_mul(86_400_000);
            now.as_millisecond().saturating_sub(retention_ms)
        });

        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                let pool = store.pool();
                let now_us = now.as_microsecond();
                let idempotency_keys_deleted =
                    sqlx::query("DELETE FROM idempotency_keys WHERE expires_at_us <= ?")
                        .bind(now_us)
                        .execute(pool)
                        .await
                        .map_err(db_backend)?
                        .rows_affected();
                let outbox_events_deleted = match outbox_cutoff_ms {
                    Some(cutoff_ms) => {
                        sqlx::query("DELETE FROM outbox_events WHERE occurred_at_us < ?")
                            .bind(cutoff_ms.saturating_mul(1000))
                            .execute(pool)
                            .await
                            .map_err(db_backend)?
                            .rows_affected()
                    }
                    None => 0,
                };
                Ok(SweepReport {
                    idempotency_keys_deleted,
                    outbox_events_deleted,
                })
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                let pool = store.pool();
                let now_pg = pg_ts(now)?;
                let idempotency_keys_deleted =
                    sqlx::query("DELETE FROM idempotency_keys WHERE expires_at <= $1")
                        .bind(now_pg)
                        .execute(pool)
                        .await
                        .map_err(db_backend)?
                        .rows_affected();
                let outbox_events_deleted = match outbox_cutoff_ms {
                    Some(cutoff_ms) => {
                        let cutoff_ts = Timestamp::from_millisecond(cutoff_ms)
                            .map_err(|err| StoreError::Backend(err.to_string()))?;
                        let cutoff_pg = pg_ts(cutoff_ts)?;
                        sqlx::query("DELETE FROM outbox_events WHERE occurred_at < $1")
                            .bind(cutoff_pg)
                            .execute(pool)
                            .await
                            .map_err(db_backend)?
                            .rows_affected()
                    }
                    None => 0,
                };
                Ok(SweepReport {
                    idempotency_keys_deleted,
                    outbox_events_deleted,
                })
            }
        }
    }

    /// Releases an in-progress idempotency key after a failed attempt.
    pub async fn abort_idempotency(
        &self,
        tenant: TenantId,
        scope: &str,
        key: &str,
    ) -> Result<(), StoreError> {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => {
                sqlx::query(
                    "DELETE FROM idempotency_keys WHERE tenant_id = ? AND scope = ? AND key = ? AND state = 'in_progress'",
                )
                .bind(tenant.to_string())
                .bind(scope)
                .bind(key)
                .execute(store.pool())
                .await
                .map_err(db_backend)?;
            }
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => {
                sqlx::query(
                    "DELETE FROM idempotency_keys WHERE tenant_id = $1 AND scope = $2 AND key = $3 AND state = 'in_progress'",
                )
                .bind(tenant.as_uuid())
                .bind(scope)
                .bind(key)
                .execute(store.pool())
                .await
                .map_err(db_backend)?;
            }
        }
        Ok(())
    }
}

/// Builds the span for one store round trip (`otel.kind=client`, `db.system`,
/// `db.operation.name`); created inside the active HTTP span so traces show every SQL call as a
/// child of the request.
fn store_span(system: &'static str, operation: &'static str) -> tracing::Span {
    tracing::info_span!(
        "store.query",
        "otel.kind" = "client",
        "db.system" = system,
        "db.operation.name" = operation,
    )
}

/// Observability decorator around a store transaction; delegates every call unchanged.
struct TracedTx {
    inner: Box<dyn StoreTx>,
    system: &'static str,
}

#[async_trait]
impl StoreTx for TracedTx {
    async fn purge_expired_holds(&mut self, now: Timestamp) -> Result<(), StoreError> {
        let span = store_span(self.system, "purge_expired_holds");
        async move { self.inner.purge_expired_holds(now).await }
            .instrument(span)
            .await
    }

    async fn insert_resource(&mut self, resource: &Resource) -> Result<(), StoreError> {
        let span = store_span(self.system, "insert_resource");
        async move { self.inner.insert_resource(resource).await }
            .instrument(span)
            .await
    }

    async fn update_resource(&mut self, resource: &Resource) -> Result<(), StoreError> {
        let span = store_span(self.system, "update_resource");
        async move { self.inner.update_resource(resource).await }
            .instrument(span)
            .await
    }

    async fn lock_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError> {
        let span = store_span(self.system, "lock_resource");
        async move { self.inner.lock_resource(tenant, id).await }
            .instrument(span)
            .await
    }

    async fn get_resource(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Resource>, StoreError> {
        let span = store_span(self.system, "get_resource");
        async move { self.inner.get_resource(tenant, id).await }
            .instrument(span)
            .await
    }

    async fn list_resources(
        &mut self,
        filter: &ResourceFilter,
    ) -> Result<Vec<Resource>, StoreError> {
        let span = store_span(self.system, "list_resources");
        async move { self.inner.list_resources(filter).await }
            .instrument(span)
            .await
    }

    async fn put_schedule(
        &mut self,
        tenant: TenantId,
        schedule: &Schedule,
    ) -> Result<(), StoreError> {
        let span = store_span(self.system, "put_schedule");
        async move { self.inner.put_schedule(tenant, schedule).await }
            .instrument(span)
            .await
    }

    async fn get_schedule(
        &mut self,
        tenant: TenantId,
        id: ResourceId,
    ) -> Result<Option<Schedule>, StoreError> {
        let span = store_span(self.system, "get_schedule");
        async move { self.inner.get_schedule(tenant, id).await }
            .instrument(span)
            .await
    }

    async fn active_allocations(
        &mut self,
        tenant: TenantId,
        resources: &[ResourceId],
        range: TimeRange,
        now: Timestamp,
    ) -> Result<Vec<AllocationRow>, StoreError> {
        let span = store_span(self.system, "active_allocations");
        async move {
            self.inner
                .active_allocations(tenant, resources, range, now)
                .await
        }
        .instrument(span)
        .await
    }

    async fn insert_allocations(
        &mut self,
        tenant: TenantId,
        owner: AllocationOwner,
        allocations: &[Allocation],
    ) -> Result<(), StoreError> {
        let span = store_span(self.system, "insert_allocations");
        async move {
            self.inner
                .insert_allocations(tenant, owner, allocations)
                .await
        }
        .instrument(span)
        .await
    }

    async fn insert_hold(&mut self, hold: &Hold) -> Result<(), StoreError> {
        let span = store_span(self.system, "insert_hold");
        async move { self.inner.insert_hold(hold).await }
            .instrument(span)
            .await
    }

    async fn get_hold(&mut self, tenant: TenantId, id: HoldId) -> Result<Option<Hold>, StoreError> {
        let span = store_span(self.system, "get_hold");
        async move { self.inner.get_hold(tenant, id).await }
            .instrument(span)
            .await
    }

    async fn transition_hold(
        &mut self,
        tenant: TenantId,
        id: HoldId,
        to: HoldStatus,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let span = store_span(self.system, "transition_hold");
        async move { self.inner.transition_hold(tenant, id, to, at).await }
            .instrument(span)
            .await
    }

    async fn confirm_hold(
        &mut self,
        tenant: TenantId,
        hold_id: HoldId,
        booking: &Booking,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let span = store_span(self.system, "confirm_hold");
        async move { self.inner.confirm_hold(tenant, hold_id, booking, at).await }
            .instrument(span)
            .await
    }

    async fn insert_booking(&mut self, booking: &Booking) -> Result<(), StoreError> {
        let span = store_span(self.system, "insert_booking");
        async move { self.inner.insert_booking(booking).await }
            .instrument(span)
            .await
    }

    async fn get_booking(
        &mut self,
        tenant: TenantId,
        id: BookingId,
    ) -> Result<Option<Booking>, StoreError> {
        let span = store_span(self.system, "get_booking");
        async move { self.inner.get_booking(tenant, id).await }
            .instrument(span)
            .await
    }

    async fn list_bookings(
        &mut self,
        filter: &BookingFilter,
        page: PageRequest,
    ) -> Result<Vec<Booking>, StoreError> {
        let span = store_span(self.system, "list_bookings");
        async move { self.inner.list_bookings(filter, page).await }
            .instrument(span)
            .await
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
        let span = store_span(self.system, "set_booking_status");
        async move {
            self.inner
                .set_booking_status(tenant, id, status, at, reason, release_allocations)
                .await
        }
        .instrument(span)
        .await
    }

    async fn deactivate_booking_allocations(
        &mut self,
        tenant: TenantId,
        booking_id: BookingId,
    ) -> Result<(), StoreError> {
        let span = store_span(self.system, "deactivate_booking_allocations");
        async move {
            self.inner
                .deactivate_booking_allocations(tenant, booking_id)
                .await
        }
        .instrument(span)
        .await
    }

    async fn update_booking_reschedule(
        &mut self,
        tenant: TenantId,
        booking: &Booking,
    ) -> Result<(), StoreError> {
        let span = store_span(self.system, "update_booking_reschedule");
        async move { self.inner.update_booking_reschedule(tenant, booking).await }
            .instrument(span)
            .await
    }

    async fn append_events(&mut self, events: &[NewEvent]) -> Result<(), StoreError> {
        let span = store_span(self.system, "append_events");
        async move { self.inner.append_events(events).await }
            .instrument(span)
            .await
    }

    async fn list_events(
        &mut self,
        tenant: TenantId,
        after: Option<EventSeq>,
        limit: u32,
    ) -> Result<Vec<OutboxEvent>, StoreError> {
        let span = store_span(self.system, "list_events");
        async move { self.inner.list_events(tenant, after, limit).await }
            .instrument(span)
            .await
    }

    async fn commit(self: Box<Self>) -> Result<(), StoreError> {
        let span = store_span(self.system, "commit");
        async move { self.inner.commit().await }
            .instrument(span)
            .await
    }

    async fn rollback(self: Box<Self>) -> Result<(), StoreError> {
        let span = store_span(self.system, "rollback");
        async move { self.inner.rollback().await }
            .instrument(span)
            .await
    }
}

#[async_trait]
impl Store for Backend {
    async fn begin(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => Ok(Box::new(TracedTx {
                inner: store.begin().await?,
                system: "sqlite",
            })),
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => Ok(Box::new(TracedTx {
                inner: store.begin().await?,
                system: "postgresql",
            })),
        }
    }

    async fn snapshot(&self) -> Result<Box<dyn StoreTx>, StoreError> {
        match self {
            #[cfg(feature = "store-sqlite")]
            Backend::Sqlite(store) => Ok(Box::new(TracedTx {
                inner: store.snapshot().await?,
                system: "sqlite",
            })),
            #[cfg(feature = "store-postgres")]
            Backend::Postgres(store) => Ok(Box::new(TracedTx {
                inner: store.snapshot().await?,
                system: "postgresql",
            })),
        }
    }
}
