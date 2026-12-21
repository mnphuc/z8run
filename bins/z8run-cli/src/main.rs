//! # z8run CLI
//!
//! Main entry point for the z8run flow engine.
//! Manages the server, migrations, plugins and system information.

mod desktop;
mod init;
mod interval_schedule;
mod model_cli;
mod n8n_audit;
mod n8n_converter;
mod secrets;

use clap::{Parser, Subcommand};
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

/// z8run - Next Generation Visual Flow Engine
#[derive(Parser)]
#[command(name = "z8run", version, about, long_about = None)]
struct Cli {
    /// Log level (trace, debug, info, warn, error)
    #[arg(long, env = "Z8_LOG_LEVEL", default_value = "info")]
    log_level: String,

    /// Data directory [default: ./data; without a subcommand, the per-user
    /// data directory]
    #[arg(long, env = "Z8_DATA_DIR")]
    data_dir: Option<String>,

    /// Without a subcommand, z8run runs in desktop mode: it serves on
    /// 127.0.0.1, keeps data in the per-user data directory and opens the
    /// editor in the browser.
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the z8run server
    Serve {
        /// HTTP/WebSocket port
        #[arg(short, long, env = "Z8_PORT", default_value = "7700")]
        port: u16,

        /// Bind address
        #[arg(long, env = "Z8_BIND", default_value = "0.0.0.0")]
        bind: String,

        /// Database URL (sqlite://./data/z8run.db or postgres://...)
        #[arg(long, env = "Z8_DB_URL")]
        db_url: Option<String>,
    },

    /// Choose the database and port, and save them for later starts
    ///
    /// Writes <data dir>/z8run.env. Without flags it asks interactively.
    /// Examples:
    ///   z8run init
    ///   z8run init --db-url postgres://user:pass@localhost:5432/z8run --port 8080
    Init {
        /// Database URL to use instead of asking
        #[arg(long)]
        db_url: Option<String>,
        /// Port to use instead of asking (default 7700)
        #[arg(long)]
        port: Option<u16>,
        /// Replace an existing config without asking
        #[arg(long)]
        force: bool,
    },

    /// Run database migrations
    Migrate {
        /// Database URL
        #[arg(long, env = "Z8_DB_URL")]
        db_url: Option<String>,
    },

    /// Opt-in PostgreSQL interval planning and one-shot inert execution
    IntervalSchedule {
        /// Database URL for migrated PostgreSQL storage
        #[arg(long, env = "Z8_DB_URL", hide_env_values = true)]
        db_url: Option<String>,
        #[command(subcommand)]
        action: interval_schedule::Action,
    },

    /// Start the opt-in text-only CLI gateway on a separate isolated Linux worker
    ModelCli {
        #[arg(long, value_enum)]
        provider: model_cli::Provider,
        #[arg(long)]
        executable: std::path::PathBuf,
        #[arg(long, default_value_t = 7710)]
        port: u16,
        #[arg(long, default_value_t = 25)]
        timeout_secs: u64,
        #[arg(long)]
        acknowledge_isolated_worker: bool,
    },

    /// Plugin management
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },

    /// Show system information
    Info,

    /// Audit n8n JSON exports for migration compatibility (offline)
    AuditN8n {
        /// Path to the n8n workflow JSON export or array of exports
        file: std::path::PathBuf,
    },

    /// Convert a supported n8n JSON export to z8run JSON on stdout (offline)
    ConvertN8n {
        /// Path to the n8n workflow JSON export
        file: std::path::PathBuf,
    },

    /// Validate a flow file
    Validate {
        /// Path to the flow file (JSON)
        file: String,
    },
}

#[derive(Subcommand)]
enum PluginAction {
    /// List installed plugins
    List,
    /// Install a plugin from a local .wasm file or directory
    ///
    /// Examples:
    ///   z8run plugin install ./csv-parser.wasm
    ///   z8run plugin install ./plugins/json-transform/
    Install {
        /// Path to .wasm file or plugin directory with manifest.toml
        source: String,
    },
    /// Uninstall a plugin by name
    ///
    /// Examples:
    ///   z8run plugin remove csv-parser
    Remove {
        /// Plugin name (as shown in 'plugin list')
        name: String,
    },
    /// Scan the plugin directory
    Scan,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Offline conversion and the isolated worker do not load server configuration.
    match Cli::parse().command {
        Some(Commands::AuditN8n { file }) => return write_n8n_audit(&file),
        Some(Commands::ConvertN8n { file }) => {
            return n8n_converter::write_converted_export(&file, std::io::stdout().lock());
        }
        Some(Commands::ModelCli {
            provider,
            executable,
            port,
            timeout_secs,
            acknowledge_isolated_worker,
        }) => {
            return model_cli::serve(
                provider,
                executable,
                port,
                timeout_secs,
                acknowledge_isolated_worker,
            )
            .await;
        }
        _ => {}
    }
    // Load .env file (silently ignore if not found)
    dotenvy::dotenv().ok();

    // Then the saved `z8run init` answers, without overriding anything set
    // already. Parse again so arguments backed by env vars see them.
    let cli = Cli::parse();
    let config_loaded = init::load(std::path::Path::new(&data_dir_for(&cli)))?;
    let cli = if config_loaded { Cli::parse() } else { cli };

    // Keep operator responses machine-readable on stdout without discarding logs.
    let interval_command = matches!(&cli.command, Some(Commands::IntervalSchedule { .. }));
    tracing_subscriber::fmt()
        .with_writer(move || -> Box<dyn std::io::Write> {
            if interval_command {
                Box::new(std::io::stderr())
            } else {
                Box::new(std::io::stdout())
            }
        })
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&cli.log_level)),
        )
        .with_target(true)
        .with_thread_ids(false)
        .init();

    // A double-clicked console closes on exit; keep errors readable.
    let desktop_mode = cli.command.is_none();
    let result = run(cli).await;
    if let Err(e) = &result {
        if desktop_mode {
            eprintln!("\nError: {e:#}");
            desktop::wait_before_exit();
        }
    }
    result
}

/// Data directory for the command: `--data-dir`/`Z8_DATA_DIR` if given, else
/// the per-user directory for desktop mode and `init`, else `./data`.
fn data_dir_for(cli: &Cli) -> String {
    match (&cli.data_dir, &cli.command) {
        (Some(dir), _) => dir.clone(),
        (None, None | Some(Commands::Init { .. })) => {
            desktop::default_data_dir().to_string_lossy().into_owned()
        }
        (None, Some(_)) => "./data".to_string(),
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let data_dir = data_dir_for(&cli);
    match cli.command {
        Some(Commands::ModelCli { .. }) => anyhow::bail!(
            "Start the isolated worker explicitly before loading server configuration"
        ),
        None => cmd_desktop(data_dir).await?,
        Some(Commands::Init {
            db_url,
            port,
            force,
        }) => {
            init::run(std::path::Path::new(&data_dir), db_url, port, force).await?;
        }
        Some(Commands::Serve { port, bind, db_url }) => {
            cmd_serve(port, bind, db_url, &data_dir, false).await?;
        }
        Some(Commands::Migrate { db_url }) => {
            cmd_migrate(db_url, &data_dir).await?;
        }
        Some(Commands::IntervalSchedule { db_url, action }) => {
            interval_schedule::run(db_url, action).await?;
        }
        Some(Commands::Plugin { action }) => {
            cmd_plugin(action, &data_dir).await?;
        }
        Some(Commands::Info) => {
            cmd_info();
        }
        Some(Commands::AuditN8n { .. } | Commands::ConvertN8n { .. }) => {
            anyhow::bail!("Run offline migration commands before loading server configuration")
        }
        Some(Commands::Validate { file }) => {
            cmd_validate(&file).await?;
        }
    }

    Ok(())
}

fn write_n8n_audit(file: &std::path::Path) -> anyhow::Result<()> {
    use std::io::Write;
    let report = n8n_audit::read_and_audit_n8n_export(file)?;
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &report)?;
    writeln!(stdout)?;
    Ok(())
}

/// Desktop mode (no subcommand). Honors the same environment variables as
/// `serve`, with local-only defaults.
async fn cmd_desktop(data_dir: String) -> anyhow::Result<()> {
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let port: u16 = match env("Z8_PORT") {
        Some(p) => p
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("Z8_PORT must be a port number, got '{p}'"))?,
        None => 7700,
    };
    let bind = env("Z8_BIND").unwrap_or_else(|| "127.0.0.1".to_string());
    let open = desktop::browser_enabled() && z8run_api::ui::is_embedded();

    if desktop::is_running(port).await {
        let url = format!("http://localhost:{port}");
        println!("z8run is already running: {url}");
        if open {
            desktop::open_browser(&url);
        }
        return Ok(());
    }

    let db_url = env("Z8_DB_URL");
    if db_url.is_none() {
        println!(
            "Using SQLite in {data_dir}. Run `z8run init` to choose another file or PostgreSQL."
        );
    }
    cmd_serve(port, bind, db_url, &data_dir, open).await
}

/// Default SQLite URL for `data_dir`. sqlx percent-decodes the path, so the
/// characters that would change its meaning (`%`, `?`, `#`) are encoded; a
/// Windows user name like `ana#1` must not cut the path short.
fn sqlite_url(data_dir: &str) -> String {
    init::sqlite_file_url(&format!("{data_dir}/z8run.db"))
}

/// Host to show in the editor URL: a wildcard bind is reachable locally.
fn display_host(bind: &str) -> &str {
    match bind {
        "0.0.0.0" | "::" | "[::]" => "localhost",
        other => other,
    }
}

/// The well-known placeholder secret shipped in `.env.example`.
const WEAK_PLACEHOLDER_SECRET: &str = "change-me-in-production";

/// Minimum acceptable secret length (in characters) for adequate entropy.
const MIN_SECRET_LEN: usize = 16;

/// Returns `true` if the given secret is a known default or too short.
fn is_weak_secret(value: &str) -> bool {
    value == WEAK_PLACEHOLDER_SECRET || value.len() < MIN_SECRET_LEN
}

/// Reject known-weak/default production secrets.
///
/// Fails with an actionable [`anyhow`] error when `value` matches the shipped
/// placeholder or is shorter than [`MIN_SECRET_LEN`] characters.
fn validate_production_secret(name: &str, value: &str) -> anyhow::Result<()> {
    if is_weak_secret(value) {
        anyhow::bail!(
            "{name} is a known default or too short; set a strong secret (>= {MIN_SECRET_LEN} chars). \
             Generate with: openssl rand -base64 32"
        );
    }
    Ok(())
}

/// Masks the password in a database URL so it is safe to log.
///
/// `scheme://user:pass@host/db` becomes `scheme://user:***@host/db`. URLs
/// without userinfo (e.g. SQLite file paths) are returned unchanged.
fn mask_db_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let after_scheme = scheme_end + 3;
    // The userinfo ends at the first '@' after the scheme.
    let Some(at_rel) = url[after_scheme..].find('@') else {
        return url.to_string();
    };
    let at = after_scheme + at_rel;
    let userinfo = &url[after_scheme..at];
    let masked_userinfo = match userinfo.find(':') {
        Some(colon) => format!("{}:***", &userinfo[..colon]),
        None => userinfo.to_string(),
    };
    format!("{}{}{}", &url[..after_scheme], masked_userinfo, &url[at..])
}

/// The storage and vault backends selected by the database URL.
type Backends = (
    Arc<dyn z8run_storage::repository::FlowRepository>,
    Arc<dyn z8run_storage::repository::UserRepository>,
    Arc<dyn z8run_storage::repository::ExecutionRepository>,
    Arc<dyn z8run_storage::credential_vault::CredentialVault>,
    Arc<dyn z8run_storage::job_queue::JobQueue>,
);

/// Split producers/consumers only for a shared PostgreSQL database. Keep
/// legacy 1/0 values for single-process installations.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ManualQueueMode {
    Disabled,
    Local,
    Api,
    Worker,
}

impl ManualQueueMode {
    fn parse(value: Option<&str>, postgres: bool) -> anyhow::Result<Self> {
        match value {
            None | Some("" | "0") => Ok(Self::Disabled),
            Some("1") => Ok(Self::Local),
            Some("api") if postgres => Ok(Self::Api),
            Some("worker") if postgres => Ok(Self::Worker),
            Some("api" | "worker") => anyhow::bail!("Separate queue roles require PostgreSQL"),
            _ => anyhow::bail!("Z8_MANUAL_QUEUE must be 0, 1, api, or worker"),
        }
    }
}

/// Start the z8run server.
async fn cmd_serve(
    port: u16,
    bind: String,
    db_url: Option<String>,
    data_dir: &str,
    open_browser: bool,
) -> anyhow::Result<()> {
    println!(
        r#"
    ╔═══════════════════════════════════════╗
    ║           z8run v{}            ║
    ║   Next Generation Flow Engine         ║
    ╚═══════════════════════════════════════╝
    "#,
        env!("CARGO_PKG_VERSION")
    );

    tracing::info!(port, bind = %bind, data_dir, "Starting z8run server");

    // Create data directory if it doesn't exist
    std::fs::create_dir_all(data_dir)?;
    std::fs::create_dir_all(format!("{}/plugins", data_dir))?;

    // Scan plugins
    let registry = z8run_runtime::registry::PluginRegistry::new(format!("{}/plugins", data_dir));
    // A failed scan leaves the server usable without plugins, but says so.
    let plugin_count = match registry.scan().await {
        Ok(n) => n,
        Err(e) => {
            tracing::error!(error = %e, "Could not scan the plugins directory; no plugins will be loaded");
            0
        }
    };
    tracing::info!(plugins = plugin_count, "Plugins scanned");

    // Initialize storage (PostgreSQL or SQLite based on URL)
    let url = db_url.unwrap_or_else(|| sqlite_url(data_dir));
    let queue_mode = ManualQueueMode::parse(
        std::env::var("Z8_MANUAL_QUEUE").ok().as_deref(),
        url.starts_with("postgres"),
    )?;
    if matches!(queue_mode, ManualQueueMode::Api | ManualQueueMode::Worker)
        && std::env::var("Z8_VAULT_SECRET").map_or(true, |secret| secret.is_empty())
    {
        anyhow::bail!("Separate queue roles require the same explicit Z8_VAULT_SECRET");
    }

    // Secrets: from the environment, or generated on first start and kept in
    // the data directory so sessions and the vault survive restarts.
    let is_production_db = url.starts_with("postgres") || url.starts_with("mysql");
    if is_production_db && std::env::var("Z8_JWT_SECRET").map_or(true, |s| s.is_empty()) {
        // Several instances may share this database; each would generate its
        // own key, so production secrets must come from the environment.
        anyhow::bail!(
            "Z8_JWT_SECRET is required when using PostgreSQL or MySQL. \
             Generate one with: openssl rand -base64 32"
        );
    }
    let secrets::Secrets {
        jwt: jwt_secret,
        jwt_source,
        vault: vault_secret,
        vault_source,
    } = secrets::resolve(std::path::Path::new(data_dir))?;
    tracing::info!(jwt = ?jwt_source, vault = ?vault_source, "Secrets loaded");

    // Reject known-weak/default secrets before startup.
    // Production databases (PostgreSQL/MySQL) hard-fail; SQLite (dev) only warns.
    if is_production_db {
        validate_production_secret("Z8_JWT_SECRET", &jwt_secret)?;
        validate_production_secret("Z8_VAULT_SECRET", &vault_secret)?;
    } else {
        if is_weak_secret(&jwt_secret) {
            tracing::warn!(
                "Z8_JWT_SECRET is a known default or too short (< 16 chars); this is insecure. \
                 Set a strong secret before deploying. Generate with: openssl rand -base64 32"
            );
        }
        if is_weak_secret(&vault_secret) {
            tracing::warn!(
                "Z8_VAULT_SECRET is a known default or too short (< 16 chars); this is insecure. \
                 Set a strong secret before deploying. Generate with: openssl rand -base64 32"
            );
        }
    }

    let (storage, user_storage, executions, vault, jobs): Backends = if url.starts_with("postgres")
    {
        tracing::info!(url = %mask_db_url(&url), "Connecting to PostgreSQL");
        let pg = z8run_storage::postgres::PgStorage::new(&url).await?;
        pg.migrate().await?;
        tracing::info!("PostgreSQL ready");
        let pg_arc = Arc::new(pg);
        let jobs = Arc::new(z8run_storage::job_queue::PgJobQueue(pg_arc.pool().clone()));
        let vault_pg = Arc::new(z8run_storage::credential_vault::PgCredentialVault::new(
            pg_arc.pool().clone(),
            &vault_secret,
        ));
        (
            pg_arc.clone() as Arc<dyn z8run_storage::repository::FlowRepository>,
            pg_arc.clone() as Arc<dyn z8run_storage::repository::UserRepository>,
            pg_arc as Arc<dyn z8run_storage::repository::ExecutionRepository>,
            vault_pg as Arc<dyn z8run_storage::credential_vault::CredentialVault>,
            jobs as Arc<dyn z8run_storage::job_queue::JobQueue>,
        )
    } else {
        tracing::info!(url = %mask_db_url(&url), "Connecting to SQLite");
        let sqlite = z8run_storage::sqlite::SqliteStorage::new(&url).await?;
        sqlite.migrate().await?;
        tracing::info!("SQLite ready");
        let sqlite_arc = Arc::new(sqlite);
        let jobs = Arc::new(z8run_storage::job_queue::SqliteJobQueue(
            sqlite_arc.pool().clone(),
        ));
        let vault_sqlite = Arc::new(z8run_storage::credential_vault::SqliteCredentialVault::new(
            sqlite_arc.pool().clone(),
            &vault_secret,
        ));
        (
            sqlite_arc.clone() as Arc<dyn z8run_storage::repository::FlowRepository>,
            sqlite_arc.clone() as Arc<dyn z8run_storage::repository::UserRepository>,
            sqlite_arc as Arc<dyn z8run_storage::repository::ExecutionRepository>,
            vault_sqlite as Arc<dyn z8run_storage::credential_vault::CredentialVault>,
            jobs as Arc<dyn z8run_storage::job_queue::JobQueue>,
        )
    };
    tracing::info!("Credential vault initialized");

    // A worker does not own HTTP/manual executions in another process.
    // PostgreSQL queue-linked history is reconciled by the database lease
    // sweeper, not by starting or restarting an API process.
    if queue_mode != ManualQueueMode::Worker {
        match executions
            .interrupt_running(
                chrono::Utc::now(),
                "Interrupted: the server stopped while this run was in progress",
            )
            .await
        {
            Ok(0) => {}
            Ok(n) => tracing::warn!(
                executions = n,
                "Closed runs interrupted by a previous shutdown"
            ),
            Err(e) => tracing::warn!(error = %e, "Could not reconcile interrupted runs"),
        }
    }

    let state =
        z8run_api::state::AppState::new(storage, user_storage, executions, vault, jwt_secret, port);
    let state = if queue_mode != ManualQueueMode::Disabled {
        state.with_job_queue(jobs)
    } else {
        state
    };
    let state = if queue_mode == ManualQueueMode::Worker {
        state
    } else {
        if std::env::var("Z8_DRAFT_MODEL_ENABLE").as_deref() == Ok("1") {
            tracing::warn!("Shared AI draft credentials are no longer used; configure each account in Settings → AI");
        }
        let limit =
            z8run_api::draft_model::DraftConcurrency::from_env().map_err(anyhow::Error::msg)?;
        let timeout = z8run_api::draft_model::timeout_from_env().map_err(anyhow::Error::msg)?;
        state
            .with_draft_concurrency(limit)
            .with_draft_timeout(timeout)
    };
    let state = Arc::new(state);

    // Register built-in node executors
    z8run_core::nodes::register_builtin_nodes(&state.engine).await;
    tracing::info!("Built-in nodes registered");

    // Hand the scanned plugins to the engine.
    //
    // `registry.scan()` earlier only populates the plugin REGISTRY; it does not
    // tell the engine anything. `register_plugins` already existed and did the
    // whole job — it was simply never called, so every installed plugin was
    // discovered at startup and then unusable, and any flow referencing one was
    // rejected with "unsupported node types".
    match z8run_runtime::register_plugins(&state.engine, &registry).await {
        Ok(registered) => {
            tracing::info!(plugins = registered.len(), "Plugins registered with engine");
            // The editor lists these in its node palette.
            state.set_plugin_nodes(registered);
        }
        Err(e) => tracing::warn!(error = %e, "Plugin registration with engine failed"),
    }

    if matches!(queue_mode, ManualQueueMode::Local | ManualQueueMode::Worker) {
        state.start_job_worker();
    }
    if queue_mode == ManualQueueMode::Worker {
        tracing::info!("PostgreSQL manual workflow worker ready (no HTTP listener)");
        std::future::pending::<()>().await;
        return Ok(());
    }

    // Build router
    let app = z8run_api::build_router(state);

    // Start server
    let addr = format!("{}:{}", bind, port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(address = %addr, "Server ready");
    if z8run_api::ui::is_embedded() {
        let url = format!("http://{}:{}", display_host(&bind), port);
        tracing::info!("Editor: {url}");
        if open_browser {
            desktop::open_browser(&url);
        }
    } else {
        tracing::info!("API only: this build does not include the web editor (feature embed-ui)");
    }

    // Serve with connection info so per-IP rate limiting can read the real TCP
    // peer address (see z8run_api::rate_limit) instead of trusting spoofable
    // forwarded headers.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;

    Ok(())
}

/// Run database migrations.
async fn cmd_migrate(db_url: Option<String>, data_dir: &str) -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let url = db_url.unwrap_or_else(|| sqlite_url(data_dir));
    tracing::info!(url = %mask_db_url(&url), "Running migrations...");

    if url.starts_with("postgres") {
        let pg = z8run_storage::postgres::PgStorage::new(&url).await?;
        pg.migrate().await.map_err(|e| anyhow::anyhow!(e))?;
    } else {
        let sqlite = z8run_storage::sqlite::SqliteStorage::new(&url).await?;
        sqlite.migrate().await.map_err(|e| anyhow::anyhow!(e))?;
    }

    tracing::info!("Migrations completed");
    Ok(())
}

/// Plugin management.
async fn cmd_plugin(action: PluginAction, data_dir: &str) -> anyhow::Result<()> {
    let registry = z8run_runtime::registry::PluginRegistry::new(format!("{}/plugins", data_dir));

    match action {
        PluginAction::List => {
            registry.scan().await?;
            let mut plugins = registry.list().await;
            plugins.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
            if plugins.is_empty() {
                println!("No plugins installed.");
            } else {
                println!("{:<20} {:<10} DESCRIPTION", "NAME", "VERSION");
                println!("{}", "-".repeat(60));
                for p in plugins {
                    println!(
                        "{:<20} {:<10} {}",
                        p.manifest.name, p.manifest.version, p.manifest.description
                    );
                }
            }
        }
        PluginAction::Install { source } => {
            let source_path = std::path::Path::new(&source);
            println!("Installing plugin from: {}", source);
            // Built-in node names can't be taken by a plugin.
            let engine = z8run_core::FlowEngine::new();
            z8run_core::nodes::register_builtin_nodes(&engine).await;
            let reserved = engine.registered_node_types().await;
            match registry.install_local(source_path, &reserved).await {
                Ok(name) => {
                    println!("✓ Plugin '{}' installed successfully", name);
                    println!("  Restart z8run to load it.");
                }
                Err(e) => {
                    eprintln!("✗ Failed to install plugin: {}", e);
                    std::process::exit(1);
                }
            }
        }
        PluginAction::Remove { name } => {
            registry.scan().await?;
            println!("Removing plugin: {}", name);
            match registry.remove(&name).await {
                Ok(()) => {
                    println!("✓ Plugin '{}' removed successfully", name);
                    println!("  Restart z8run to unload it.");
                }
                Err(e) => {
                    eprintln!("✗ Failed to remove plugin: {}", e);
                    std::process::exit(1);
                }
            }
        }
        PluginAction::Scan => {
            let count = registry.scan().await?;
            println!("{} plugins found and registered", count);
        }
    }

    Ok(())
}

/// Show system information.
fn cmd_info() {
    println!("z8run v{}", env!("CARGO_PKG_VERSION"));
    println!("Next Generation Visual Flow Engine");
    println!();
    println!("License:     Apache-2.0 / MIT");
    println!("Repository:  https://github.com/z8run/z8run");
    println!("Web:         https://z8run.org");
    println!();
    println!("Runtime:     Rust + Tokio (async multi-thread)");
    println!("Plugins:     WebAssembly (wasmtime)");
    println!("Protocol:    Binary over WebSockets");
}

/// Validate a JSON flow file.
async fn cmd_validate(file: &str) -> anyhow::Result<()> {
    let content = std::fs::read_to_string(file)?;
    let mut flow: z8run_core::Flow = serde_json::from_str(&content)?;
    let mut ids = std::collections::HashSet::new();
    anyhow::ensure!(
        flow.nodes.iter().all(|node| ids.insert(node.id)),
        "Duplicate node ID"
    );
    for edge in std::mem::take(&mut flow.edges) {
        flow.connect(edge.from_node, edge.from_port, edge.to_node, edge.to_port)?;
    }
    let order = flow.topological_order()?;

    println!("Flow: {} ({})", flow.name, flow.id);
    println!("Nodes: {}", flow.nodes.len());
    println!("Edges: {}", flow.edges.len());
    println!("✓ Valid graph (DAG without cycles)");
    println!("✓ Execution order:");
    for (i, node_id) in order.iter().enumerate() {
        if let Some(node) = flow.find_node(*node_id) {
            println!("  {}. {} ({})", i + 1, node.name, node.node_type);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_url_survives_special_characters_in_the_path() {
        use std::str::FromStr;
        for dir in [
            "/Users/ana/Library/Application Support/z8run",
            "C:\\Users\\ana#1\\AppData\\Roaming\\z8run",
            "/home/100%?/z8run",
        ] {
            let opts = sqlx::sqlite::SqliteConnectOptions::from_str(&sqlite_url(dir)).unwrap();
            assert_eq!(
                opts.get_filename(),
                std::path::Path::new(&format!("{dir}/z8run.db")),
                "{dir}"
            );
        }
    }

    #[test]
    fn mask_db_url_masks_password() {
        assert_eq!(
            mask_db_url("postgres://user:secret@localhost:5432/z8run"),
            "postgres://user:***@localhost:5432/z8run"
        );
        assert_eq!(
            mask_db_url("mysql://root:p%40ss@db:3306/app"),
            "mysql://root:***@db:3306/app"
        );
    }

    #[test]
    fn mask_db_url_leaves_credential_free_urls_unchanged() {
        // No userinfo -> unchanged.
        assert_eq!(
            mask_db_url("postgres://localhost:5432/z8run"),
            "postgres://localhost:5432/z8run"
        );
        // SQLite file paths have no "://" userinfo and are returned as-is.
        assert_eq!(
            mask_db_url("sqlite://./data/z8run.db?mode=rwc"),
            "sqlite://./data/z8run.db?mode=rwc"
        );
    }

    #[test]
    fn is_weak_secret_flags_placeholder_and_short_values() {
        assert!(is_weak_secret("change-me-in-production"));
        assert!(is_weak_secret("short"));
        assert!(!is_weak_secret("a-sufficiently-long-strong-secret-value"));
    }
}
