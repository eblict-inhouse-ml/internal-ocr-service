use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ocr_backend::{
    app,
    auth::{clients, password::Passwords, users},
    config::{AdminCliConfig, Config, GatewayConfig, MigrateConfig, RekeyConfig},
    db,
    gateway::{check::CheckOutcome, GatewayClient},
    telemetry,
};

/// Secure internal gateway in front of the Bangla OCR Gateway.
#[derive(Parser)]
#[command(name = "ocr-backend", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the API and metrics listeners (the default).
    Serve,
    /// Apply database migrations as the owner role (MIGRATE_DATABASE_URL), then
    /// set the runtime role's password from DATABASE_PASSWORD when it is set.
    Migrate,
    /// Make one signed read-only call to the OCR gateway and print only
    /// OK, AUTH, NETWORK, TLS, or HTTP <code>.
    CheckGateway,
    /// Probe this instance's own /readyz (or --path) for container health
    /// checks; exits 0 only on HTTP 200. Reads BIND_ADDR for the port.
    Healthcheck {
        #[arg(long, default_value = "/readyz")]
        path: String,
    },
    /// Print the machine API's OpenAPI document (JSON) to stdout.
    Openapi,
    /// Re-encrypt all machine-client secrets from APP_MASTER_KEY_OLD to
    /// APP_MASTER_KEY (master-key rotation). Stop the backend first.
    Rekey,
    /// Create an admin account, or reset the password of an existing user and
    /// make it an active admin. The password is read from the terminal (no
    /// echo) or from --password-file, never from the command line.
    CreateAdmin {
        #[arg(long)]
        username: String,
        /// File whose contents (without the trailing newline) are the password.
        #[arg(long, value_name = "PATH")]
        password_file: Option<std::path::PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("cannot start the async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => runtime.block_on(serve()),
        Command::Migrate => runtime.block_on(migrate()),
        Command::CheckGateway => runtime.block_on(check_gateway()),
        Command::Healthcheck { path } => runtime.block_on(healthcheck(path)),
        Command::Openapi => print_openapi(),
        Command::Rekey => runtime.block_on(rekey()),
        Command::CreateAdmin {
            username,
            password_file,
        } => runtime.block_on(create_admin(username, password_file)),
    }
}

fn print_openapi() -> ExitCode {
    match ocr_backend::http::v1::openapi_json() {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("cannot render the OpenAPI document: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> ExitCode {
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };
    telemetry::init(&config.log_level);
    match app::serve(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %format!("{err:#}"), "fatal");
            ExitCode::FAILURE
        }
    }
}

async fn migrate() -> ExitCode {
    let config = match MigrateConfig::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };
    telemetry::init(&config.log_level);
    match db::migrate(&config).await {
        Ok(report) => {
            println!(
                "applied {} migration(s); the schema is up to date",
                report.applied
            );
            if report.app_password_set {
                println!("set the password of role {}", db::APP_ROLE);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("migrate failed: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn read_password(file: Option<&std::path::Path>) -> anyhow::Result<String> {
    use std::io::IsTerminal as _;
    if let Some(path) = file {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("cannot read --password-file: {e}"))?;
        return Ok(raw
            .strip_suffix('\n')
            .map_or(raw.as_str(), |r| r.strip_suffix('\r').unwrap_or(r))
            .to_owned());
    }
    anyhow::ensure!(
        std::io::stdin().is_terminal(),
        "no terminal to read the password from; use --password-file"
    );
    let first = rpassword::prompt_password("Password: ")?;
    let again = rpassword::prompt_password("Repeat password: ")?;
    anyhow::ensure!(first == again, "the passwords do not match");
    Ok(first)
}

async fn create_admin(username: String, password_file: Option<std::path::PathBuf>) -> ExitCode {
    let config = match AdminCliConfig::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };
    // No logger: the command prints one line, like check-gateway.
    let run = async {
        let password = read_password(password_file.as_deref())?;
        let passwords = std::sync::Arc::new(Passwords::new(&config.password)?);
        let pool = app::pool_for(&config.database_url, 2)?;
        db::wait_until_reachable(&pool, std::time::Duration::from_secs(15)).await?;
        let user = users::bootstrap_admin(&pool, &passwords, &username, &password)
            .await
            .map_err(|e| anyhow::anyhow!("{}", e.message()))?;
        anyhow::Ok(user)
    };
    match run.await {
        Ok(user) => {
            println!("admin account \"{}\" is ready", user.username);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("create-admin failed: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn rekey() -> ExitCode {
    let config = match RekeyConfig::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };
    let run = async {
        let pool = app::pool_for(&config.database_url, 2)?;
        db::wait_until_reachable(&pool, std::time::Duration::from_secs(15)).await?;
        clients::rekey(&pool, &config.old_key, &config.new_key)
            .await
            .map_err(|e| anyhow::anyhow!("{}", e.message()))
    };
    match run.await {
        Ok(report) => {
            println!(
                "re-encrypted {} secret(s); {} already under the new key",
                report.rekeyed, report.already_current
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("rekey failed: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn healthcheck(path: String) -> ExitCode {
    let port = std::env::var("BIND_ADDR")
        .ok()
        .and_then(|a| a.parse::<std::net::SocketAddr>().ok())
        .map_or(8080, |a| a.port());
    let base = std::env::var("OCR_BASE_PATH")
        .ok()
        .and_then(|v| ocr_backend::config::parse_base_path(&v))
        .unwrap_or_default();
    if ocr_backend::ops::health::probe(port, &format!("{base}{path}")).await {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Prints a single word; never the key, the secret, or upstream bodies.
async fn check_gateway() -> ExitCode {
    let config = match GatewayConfig::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };
    let outcome = match GatewayClient::new(&config) {
        Ok(client) => client.check().await,
        Err(_) => CheckOutcome::Tls,
    };
    println!("{outcome}");
    if outcome == CheckOutcome::Ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
