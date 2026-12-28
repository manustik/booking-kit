use booking_core::{BookingService, Clock, ServiceConfig, SystemClock, TenantId};
use booking_http::{Backend, build_router};
use clap::{Parser, Subcommand};
use std::sync::Arc;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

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

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP server.
    Serve {
        /// Address to bind.
        #[arg(long, env = "BIND_ADDR", default_value = "127.0.0.1:8080")]
        bind: String,
    },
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
    /// Revoke an API key (takes effect immediately; the token stops authenticating).
    Revoke {
        /// Tenant UUID the key belongs to.
        #[arg(long)]
        tenant: TenantId,
        /// API key id printed by `api-key create`.
        #[arg(long)]
        id: Uuid,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let cli = Cli::parse();
    let backend = Backend::connect(&cli.database).await?;

    match cli.command {
        Command::Serve { bind } => {
            let clock: Arc<dyn Clock> = Arc::new(SystemClock);
            let service = BookingService::new(backend, clock, ServiceConfig::default());
            let router = build_router(service);
            let listener = tokio::net::TcpListener::bind(&bind).await?;
            tracing::info!(address = %listener.local_addr()?, database = %cli.database, "bookingd listening");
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
