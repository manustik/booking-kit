mod telemetry;

use booking_core::{BookingService, Clock, ServiceConfig, SystemClock, TenantId};
use booking_http::{Backend, RateLimiter, build_router_with_rate_limit};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "bookingd",
    version,
    about = "Reference HTTP server for the booking-kit kernel"
)]
struct Cli {
    /// Database URL: a SQLite file path, or `postgres://...` when built with store-postgres.
    #[arg(
        long,
        env = "DATABASE_URL",
        global = true,
        default_value = "booking.sqlite"
    )]
    database: String,

    /// Log format for stdout logs (`text` or `json`).
    #[arg(
        long,
        env = "LOG_FORMAT",
        global = true,
        value_enum,
        default_value = "text"
    )]
    log_format: LogFormat,

    /// OTLP/HTTP traces endpoint (full URL including `/v1/traces`, e.g.
    /// `http://localhost:4318/v1/traces`) to enable OpenTelemetry trace export
    /// (env BOOKING_OTEL_ENDPOINT). Also enabled when `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`
    /// or `OTEL_EXPORTER_OTLP_ENDPOINT` is set.
    #[arg(long, env = "BOOKING_OTEL_ENDPOINT", global = true)]
    otel_endpoint: Option<String>,

    /// OTLP/HTTP metrics endpoint (full URL including `/v1/metrics`, e.g.
    /// `http://localhost:4318/v1/metrics`) to enable OpenTelemetry metrics export
    /// (env BOOKING_OTEL_METRICS_ENDPOINT). Also enabled when
    /// `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` is set; `OTEL_EXPORTER_OTLP_ENDPOINT` alone
    /// does not enable metrics.
    #[arg(long, env = "BOOKING_OTEL_METRICS_ENDPOINT", global = true)]
    otel_metrics_endpoint: Option<String>,

    /// OTLP/HTTP logs endpoint (full URL including `/v1/logs`, e.g.
    /// `http://localhost:4318/v1/logs`) to enable OpenTelemetry logs export in addition to
    /// stdout logs (env BOOKING_OTEL_LOGS_ENDPOINT). Also enabled when
    /// `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` is set; `OTEL_EXPORTER_OTLP_ENDPOINT` alone does not
    /// enable logs.
    #[arg(long, env = "BOOKING_OTEL_LOGS_ENDPOINT", global = true)]
    otel_logs_endpoint: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP server.
    Serve(ServeArgs),
    /// Manage API keys.
    ApiKey {
        #[command(subcommand)]
        command: ApiKeyCommand,
    },
    /// Maintenance: purge expired holds, expired idempotency keys and optionally old outbox events.
    Sweep {
        /// Delete outbox events older than this many days (omit to keep the whole feed).
        #[arg(long)]
        outbox_retention_days: Option<u64>,
    },
}

/// Runtime controls for `bookingd serve`. Unset flags use the `ServiceConfig` defaults; every
/// option can also be provided through the environment variables shown in `--help`.
#[derive(Debug, Clone, Args)]
struct ServeArgs {
    /// Address to bind.
    #[arg(long, env = "BIND_ADDR", default_value = "127.0.0.1:8080")]
    bind: String,

    /// Maximum hold TTL in milliseconds (env BOOKING_MAX_HOLD_TTL_MS).
    #[arg(long, env = "BOOKING_MAX_HOLD_TTL_MS")]
    max_hold_ttl_ms: Option<u64>,

    /// Default hold TTL in milliseconds (env BOOKING_DEFAULT_HOLD_TTL_MS).
    #[arg(long, env = "BOOKING_DEFAULT_HOLD_TTL_MS")]
    default_hold_ttl_ms: Option<u64>,

    /// Maximum allocations per hold / booking / reschedule (env BOOKING_MAX_ALLOCATIONS).
    #[arg(long, env = "BOOKING_MAX_ALLOCATIONS")]
    max_allocations: Option<usize>,

    /// Maximum slots returned by find_slots (env BOOKING_MAX_SLOT_LIMIT).
    #[arg(long, env = "BOOKING_MAX_SLOT_LIMIT")]
    max_slot_limit: Option<usize>,

    /// Maximum items per availability check batch (env BOOKING_MAX_AVAILABILITY_BATCH).
    #[arg(long, env = "BOOKING_MAX_AVAILABILITY_BATCH")]
    max_availability_batch: Option<usize>,

    /// Maximum page size for booking listings, 1..=200 (env BOOKING_MAX_PAGE_SIZE).
    #[arg(long, env = "BOOKING_MAX_PAGE_SIZE")]
    max_page_size: Option<u32>,

    /// Maximum query range in milliseconds for find_slots / check_availability
    /// (env BOOKING_MAX_QUERY_RANGE_MS).
    #[arg(long, env = "BOOKING_MAX_QUERY_RANGE_MS")]
    max_query_range_ms: Option<u64>,

    /// Maximum allocation duration in milliseconds for holds / bookings / reschedules
    /// (env BOOKING_MAX_ALLOCATION_DURATION_MS).
    #[arg(long, env = "BOOKING_MAX_ALLOCATION_DURATION_MS")]
    max_allocation_duration_ms: Option<u64>,

    /// Enable per-tenant rate limiting at this sustained rate (requests/second)
    /// (env BOOKING_RATE_LIMIT_RPS). Disabled when unset.
    #[arg(long, env = "BOOKING_RATE_LIMIT_RPS")]
    rate_limit_rps: Option<u32>,

    /// Burst size for the per-tenant rate limiter; defaults to the sustained rate
    /// (env BOOKING_RATE_LIMIT_BURST).
    #[arg(long, env = "BOOKING_RATE_LIMIT_BURST")]
    rate_limit_burst: Option<u32>,
}

impl ServeArgs {
    fn service_config(&self) -> Result<ServiceConfig, String> {
        let mut config = ServiceConfig::default();

        if let Some(ms) = self.max_hold_ttl_ms {
            if ms == 0 {
                return Err("max hold TTL must be greater than zero".into());
            }
            config.max_hold_ttl = Duration::from_millis(ms);
        }
        if let Some(ms) = self.default_hold_ttl_ms {
            if ms == 0 {
                return Err("default hold TTL must be greater than zero".into());
            }
            config.default_hold_ttl = Duration::from_millis(ms);
        }
        if config.default_hold_ttl > config.max_hold_ttl {
            return Err("default hold TTL must not exceed the maximum hold TTL".into());
        }
        if let Some(value) = self.max_allocations {
            if value == 0 {
                return Err("max allocations must be greater than zero".into());
            }
            config.max_allocations = value;
        }
        if let Some(value) = self.max_slot_limit {
            if value == 0 {
                return Err("max slot limit must be greater than zero".into());
            }
            config.max_slot_limit = value;
        }
        if let Some(value) = self.max_availability_batch {
            if value == 0 {
                return Err("max availability batch must be greater than zero".into());
            }
            config.max_availability_batch = value;
        }
        if let Some(value) = self.max_page_size {
            if value == 0 || value > 200 {
                return Err("max page size must be between 1 and 200".into());
            }
            config.max_page_size = value;
            if config.default_page_size > value {
                config.default_page_size = value;
            }
        }
        if let Some(ms) = self.max_query_range_ms {
            if ms == 0 {
                return Err("max query range must be greater than zero".into());
            }
            config.max_query_range = Duration::from_millis(ms);
        }
        if let Some(ms) = self.max_allocation_duration_ms {
            if ms == 0 {
                return Err("max allocation duration must be greater than zero".into());
            }
            config.max_allocation_duration = Duration::from_millis(ms);
        }
        Ok(config)
    }

    fn rate_limiter(&self) -> Result<Option<RateLimiter>, String> {
        match (self.rate_limit_rps, self.rate_limit_burst) {
            (None, None) => Ok(None),
            (None, Some(_)) => {
                Err("rate limit burst requires rate limit requests-per-second".into())
            }
            (Some(rps), None) => RateLimiter::new(rps, rps).map(Some),
            (Some(rps), Some(burst)) => RateLimiter::new(rps, burst).map(Some),
        }
    }
}

#[derive(Debug, Subcommand)]
enum ApiKeyCommand {
    /// Create an API key for a tenant. The token is printed once.
    Create {
        /// Tenant UUID the key belongs to.
        #[arg(long)]
        tenant: TenantId,
        /// Optional label for operators.
        #[arg(long)]
        label: Option<String>,
    },
    /// List API keys for a tenant (id, status, timestamps and label; never the token).
    List {
        /// Tenant UUID the keys belong to.
        #[arg(long)]
        tenant: TenantId,
    },
    /// Revoke an API key (takes effect immediately; the token stops authenticating).
    Revoke {
        /// Tenant UUID the key belongs to.
        #[arg(long)]
        tenant: TenantId,
        /// API key id printed by `api-key create`.
        #[arg(long)]
        id: Uuid,
    },
    /// Atomically revoke an API key and create its replacement. The new token is printed once.
    Rotate {
        /// Tenant UUID the key belongs to.
        #[arg(long)]
        tenant: TenantId,
        /// Existing (non-revoked) API key id to replace.
        #[arg(long)]
        id: Uuid,
        /// Optional label for the replacement key.
        #[arg(long)]
        label: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let otel_endpoints = telemetry::OtelEndpoints::resolve(
        cli.otel_endpoint.clone(),
        cli.otel_metrics_endpoint.clone(),
        cli.otel_logs_endpoint.clone(),
    )
    .map_err(Box::<dyn std::error::Error>::from)?;
    let _telemetry = telemetry::init(cli.log_format, otel_endpoints)?;
    let backend = Backend::connect(&cli.database).await?;

    match cli.command {
        Command::Serve(args) => {
            let service_config = args
                .service_config()
                .map_err(Box::<dyn std::error::Error>::from)?;
            let rate_limiter = args
                .rate_limiter()
                .map_err(Box::<dyn std::error::Error>::from)?;
            let rate_limited = rate_limiter.is_some();
            let clock: Arc<dyn Clock> = Arc::new(SystemClock);
            let service = BookingService::new(backend, clock, service_config);
            let router = build_router_with_rate_limit(service, rate_limiter);
            let listener = tokio::net::TcpListener::bind(&args.bind).await?;
            tracing::info!(
                address = %listener.local_addr()?,
                database = %cli.database,
                rate_limited,
                "bookingd listening"
            );
            axum::serve(listener, router)
                .with_graceful_shutdown(shutdown_signal())
                .await?;
        }
        Command::ApiKey {
            command: ApiKeyCommand::Create { tenant, label },
        } => {
            let created = backend
                .create_api_key(tenant, label.as_deref(), SystemClock.now())
                .await?;
            println!(
                "created API key id={} tenant={}",
                created.id, created.tenant_id
            );
            println!("token (shown once, store it securely): {}", created.key);
        }
        Command::ApiKey {
            command: ApiKeyCommand::List { tenant },
        } => {
            let keys = backend.list_api_keys(tenant).await?;
            if keys.is_empty() {
                println!("no API keys for tenant {tenant}");
            }
            for key in keys {
                let status = if key.revoked_at.is_some() {
                    "revoked"
                } else {
                    "active"
                };
                let created = key.created_at;
                let revoked = key
                    .revoked_at
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "-".to_owned());
                let label = key.label.as_deref().unwrap_or("-");
                println!(
                    "{} {status} created={created} revoked={revoked} label={label}",
                    key.id
                );
            }
        }
        Command::ApiKey {
            command: ApiKeyCommand::Revoke { tenant, id },
        } => {
            let revoked = backend
                .revoke_api_key(tenant, id, SystemClock.now())
                .await?;
            if revoked {
                println!("revoked API key id={id} tenant={tenant}");
            } else {
                return Err("API key not found for that tenant (or already revoked)".into());
            }
        }
        Command::ApiKey {
            command: ApiKeyCommand::Rotate { tenant, id, label },
        } => {
            let created = backend
                .rotate_api_key(tenant, id, label.as_deref(), SystemClock.now())
                .await?;
            let Some(created) = created else {
                return Err("API key not found for that tenant (or already revoked)".into());
            };
            println!(
                "rotated API key: revoked id={id} created API key id={} tenant={}",
                created.id, created.tenant_id
            );
            println!("token (shown once, store it securely): {}", created.key);
        }
        Command::Sweep {
            outbox_retention_days,
        } => {
            let report = backend
                .sweep(SystemClock.now(), outbox_retention_days)
                .await?;
            println!(
                "sweep complete: idempotency_keys_deleted={} outbox_events_deleted={}",
                report.idempotency_keys_deleted, report.outbox_events_deleted
            );
        }
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_args() -> ServeArgs {
        ServeArgs {
            bind: "127.0.0.1:0".into(),
            max_hold_ttl_ms: None,
            default_hold_ttl_ms: None,
            max_allocations: None,
            max_slot_limit: None,
            max_availability_batch: None,
            max_page_size: None,
            max_query_range_ms: None,
            max_allocation_duration_ms: None,
            rate_limit_rps: None,
            rate_limit_burst: None,
        }
    }

    #[test]
    fn defaults_match_service_config() {
        let args = base_args();
        let config = args.service_config().expect("default config");
        let defaults = ServiceConfig::default();
        assert_eq!(config.max_allocations, defaults.max_allocations);
        assert_eq!(config.max_slot_limit, defaults.max_slot_limit);
        assert_eq!(
            config.max_availability_batch,
            defaults.max_availability_batch
        );
        assert_eq!(config.max_page_size, defaults.max_page_size);
        assert_eq!(config.default_page_size, defaults.default_page_size);
        assert_eq!(config.max_query_range, defaults.max_query_range);
        assert_eq!(
            config.max_allocation_duration,
            defaults.max_allocation_duration
        );
        assert_eq!(config.default_hold_ttl, defaults.default_hold_ttl);
        assert_eq!(config.max_hold_ttl, defaults.max_hold_ttl);
        assert!(args.rate_limiter().expect("no limiter").is_none());
    }

    #[test]
    fn overrides_are_applied_and_validated() {
        let mut args = base_args();
        args.max_hold_ttl_ms = Some(120_000);
        args.default_hold_ttl_ms = Some(60_000);
        args.max_allocations = Some(8);
        args.max_slot_limit = Some(200);
        args.max_availability_batch = Some(50);
        args.max_page_size = Some(20);
        args.max_query_range_ms = Some(86_400_000);
        args.max_allocation_duration_ms = Some(2_592_000_000);
        let config = args.service_config().expect("overrides");
        assert_eq!(config.max_hold_ttl, Duration::from_secs(120));
        assert_eq!(config.default_hold_ttl, Duration::from_secs(60));
        assert_eq!(config.max_allocations, 8);
        assert_eq!(config.max_slot_limit, 200);
        assert_eq!(config.max_availability_batch, 50);
        assert_eq!(config.max_page_size, 20);
        assert_eq!(config.default_page_size, 20);
        assert_eq!(config.max_query_range, Duration::from_secs(86_400));
        assert_eq!(
            config.max_allocation_duration,
            Duration::from_secs(2_592_000)
        );

        let too_short = ServeArgs {
            default_hold_ttl_ms: Some(120_000),
            max_hold_ttl_ms: Some(60_000),
            ..base_args()
        };
        assert!(too_short.service_config().is_err());

        for field in [
            ServeArgs {
                max_hold_ttl_ms: Some(0),
                ..base_args()
            },
            ServeArgs {
                default_hold_ttl_ms: Some(0),
                ..base_args()
            },
            ServeArgs {
                max_allocations: Some(0),
                ..base_args()
            },
            ServeArgs {
                max_slot_limit: Some(0),
                ..base_args()
            },
            ServeArgs {
                max_availability_batch: Some(0),
                ..base_args()
            },
            ServeArgs {
                max_page_size: Some(0),
                ..base_args()
            },
            ServeArgs {
                max_page_size: Some(201),
                ..base_args()
            },
            ServeArgs {
                max_query_range_ms: Some(0),
                ..base_args()
            },
            ServeArgs {
                max_allocation_duration_ms: Some(0),
                ..base_args()
            },
        ] {
            assert!(field.service_config().is_err());
        }
    }

    #[test]
    fn rate_limiter_options() {
        let mut args = base_args();
        args.rate_limit_rps = Some(5);
        assert!(args.rate_limiter().expect("limiter").is_some());

        args.rate_limit_burst = Some(10);
        assert!(args.rate_limiter().expect("limiter").is_some());

        let only_burst = ServeArgs {
            rate_limit_burst: Some(10),
            ..base_args()
        };
        assert!(only_burst.rate_limiter().is_err());

        let zero_rps = ServeArgs {
            rate_limit_rps: Some(0),
            ..base_args()
        };
        assert!(zero_rps.rate_limiter().is_err());

        let zero_burst = ServeArgs {
            rate_limit_rps: Some(5),
            rate_limit_burst: Some(0),
            ..base_args()
        };
        assert!(zero_burst.rate_limiter().is_err());
    }

    #[test]
    fn cli_parses_log_format_and_serve_controls() {
        let cli = Cli::try_parse_from([
            "bookingd",
            "--log-format",
            "json",
            "--otel-endpoint",
            "http://collector:4318/v1/traces",
            "--otel-metrics-endpoint",
            "http://collector:4318/v1/metrics",
            "--otel-logs-endpoint",
            "http://collector:4318/v1/logs",
            "serve",
            "--rate-limit-rps",
            "5",
            "--max-query-range-ms",
            "1000",
        ])
        .expect("parse cli");
        assert!(matches!(cli.log_format, LogFormat::Json));
        assert_eq!(
            cli.otel_endpoint.as_deref(),
            Some("http://collector:4318/v1/traces")
        );
        assert_eq!(
            cli.otel_metrics_endpoint.as_deref(),
            Some("http://collector:4318/v1/metrics")
        );
        assert_eq!(
            cli.otel_logs_endpoint.as_deref(),
            Some("http://collector:4318/v1/logs")
        );
        match cli.command {
            Command::Serve(args) => {
                assert_eq!(args.rate_limit_rps, Some(5));
                assert_eq!(args.max_query_range_ms, Some(1000));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }
}
