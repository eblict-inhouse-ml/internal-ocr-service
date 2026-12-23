//! Runtime configuration (design D12).
//!
//! Every setting comes from the environment and has a documented default. A
//! secret is read either from `NAME` or from the file named by `NAME_FILE`
//! (both set is an error; one trailing newline is trimmed). Secrets are held in
//! `secrecy` types, so `Debug` output shows a redaction marker. Validation
//! errors name the variable and never include its value.

use std::{fmt, net::SocketAddr, str::FromStr, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use ipnetwork::IpNetwork;
use secrecy::{ExposeSecret, SecretBox, SecretString};
use url::Url;
use zeroize::Zeroizing;

/// One missing or invalid setting. `reason` never contains the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    pub var: String,
    pub reason: String,
}

/// Every problem found while loading the configuration.
#[derive(Debug, thiserror::Error)]
pub struct ConfigError(pub Vec<ConfigIssue>);

impl ConfigError {
    /// True when one of the issues is about `var`.
    pub fn names(&self, var: &str) -> bool {
        self.0.iter().any(|i| i.var == var)
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid configuration:")?;
        for issue in &self.0 {
            write!(f, "\n  {}: {}", issue.var, issue.reason)?;
        }
        Ok(())
    }
}

/// Reads variables through `lookup` and collects issues instead of stopping at
/// the first one, so the operator sees every problem at once.
pub(crate) struct Env<'a> {
    lookup: &'a dyn Fn(&str) -> Option<String>,
    issues: Vec<ConfigIssue>,
}

impl<'a> Env<'a> {
    pub(crate) fn new(lookup: &'a dyn Fn(&str) -> Option<String>) -> Self {
        Self {
            lookup,
            issues: Vec::new(),
        }
    }

    pub(crate) fn finish(self) -> Result<(), ConfigError> {
        if self.issues.is_empty() {
            Ok(())
        } else {
            Err(ConfigError(self.issues))
        }
    }

    fn fail(&mut self, var: &str, reason: impl Into<String>) {
        self.issues.push(ConfigIssue {
            var: var.to_owned(),
            reason: reason.into(),
        });
    }

    /// A non-secret value, trimmed; empty counts as unset.
    fn raw(&self, name: &str) -> Option<String> {
        (self.lookup)(name)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }

    fn string(&mut self, name: &str, default: &str) -> String {
        self.raw(name).unwrap_or_else(|| default.to_owned())
    }

    fn number<T>(&mut self, name: &str, default: T, min: T) -> T
    where
        T: FromStr + PartialOrd + Copy + fmt::Display,
    {
        match self.raw(name) {
            None => default,
            Some(v) => match v.parse::<T>() {
                Ok(n) if n >= min => n,
                _ => {
                    self.fail(name, format!("must be an integer >= {min}"));
                    default
                }
            },
        }
    }

    fn secs(&mut self, name: &str, default: u64) -> Duration {
        Duration::from_secs(self.number(name, default, 1))
    }

    fn boolean(&mut self, name: &str, default: bool) -> bool {
        match self.raw(name).map(|v| v.to_ascii_lowercase()) {
            None => default,
            Some(v) => match v.as_str() {
                "true" | "1" | "yes" | "on" => true,
                "false" | "0" | "no" | "off" => false,
                _ => {
                    self.fail(name, "must be true or false");
                    default
                }
            },
        }
    }

    fn socket_addr(&mut self, name: &str, default: &str) -> SocketAddr {
        let fallback = SocketAddr::from(([0, 0, 0, 0], 0));
        let value = self.string(name, default);
        value.parse().unwrap_or_else(|_| {
            self.fail(name, "must be an address like 0.0.0.0:8080");
            fallback
        })
    }

    fn cidr_list(&mut self, name: &str) -> Vec<IpNetwork> {
        let Some(value) = self.raw(name) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.parse::<IpNetwork>() {
                Ok(net) => out.push(net),
                Err(_) => {
                    self.fail(name, "must be a comma-separated list of CIDRs");
                    return Vec::new();
                }
            }
        }
        out
    }

    /// A field or parameter name sent to the gateway.
    fn token(&mut self, name: &str, default: &str) -> String {
        let value = self.string(name, default);
        let ok = !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if ok {
            value
        } else {
            self.fail(name, "must be 1-64 characters of [A-Za-z0-9_-]");
            default.to_owned()
        }
    }

    /// A secret from `NAME` or `NAME_FILE`.
    fn secret(&mut self, name: &str, required: bool) -> Option<SecretString> {
        let file_var = format!("{name}_FILE");
        let direct = (self.lookup)(name).filter(|v| !v.is_empty());
        let path = self.raw(&file_var);
        let value = match (direct, path) {
            (Some(_), Some(_)) => {
                self.fail(name, format!("set either {name} or {file_var}, not both"));
                return None;
            }
            (Some(v), None) => Zeroizing::new(v),
            (None, Some(path)) => match std::fs::read_to_string(&path) {
                Ok(contents) => Zeroizing::new(contents),
                Err(e) => {
                    self.fail(&file_var, format!("cannot read the file ({})", e.kind()));
                    return None;
                }
            },
            (None, None) => {
                if required {
                    self.fail(name, format!("is required (set {name} or {file_var})"));
                }
                return None;
            }
        };
        let trimmed = strip_trailing_newline(&value);
        if trimmed.is_empty() {
            if required {
                self.fail(name, "is empty");
            }
            return None;
        }
        if trimmed == "CHANGE_ME" {
            self.fail(name, "still holds the .env.example placeholder");
            return None;
        }
        Some(SecretString::from(trimmed.to_owned()))
    }
}

fn strip_trailing_newline(s: &str) -> &str {
    let s = s.strip_suffix('\n').unwrap_or(s);
    s.strip_suffix('\r').unwrap_or(s)
}

fn empty_secret() -> SecretString {
    SecretString::from(String::new())
}

/// The complete runtime configuration of the `serve` command.
#[derive(Debug)]
pub struct Config {
    /// Exact browser origin (`scheme://host[:port]`), used for CSRF checks.
    pub public_origin: String,
    /// URL path prefix everything is served under (e.g. `/intOCR`), or empty for the root.
    pub base_path: String,
    pub bind_addr: SocketAddr,
    pub metrics_bind_addr: SocketAddr,
    /// Peers whose `X-Forwarded-For` is honored.
    pub trusted_proxies: Vec<IpNetwork>,
    /// `tracing` filter directive.
    pub log_level: String,
    pub http: HttpConfig,
    pub database: DatabaseConfig,
    pub gateway: GatewayConfig,
    pub limits: OcrLimits,
    pub retention: RetentionConfig,
    pub master_key: MasterKey,
    pub session: SessionConfig,
    pub password: PasswordConfig,
    pub machine: MachineConfig,
    pub webhook: WebhookConfig,
}

#[derive(Debug, Clone)]
pub struct HttpConfig {
    /// Global request body cap: the upload limit plus multipart overhead.
    pub body_limit_bytes: usize,
    /// Timeout for non-streaming requests.
    pub request_timeout: Duration,
    pub max_concurrent_requests: usize,
}

#[derive(Debug)]
pub struct DatabaseConfig {
    /// Full DSN, with `DATABASE_PASSWORD` injected when that is set.
    pub url: SecretString,
    pub auto_migrate: bool,
    pub max_connections: u32,
}

#[derive(Debug)]
pub struct GatewayConfig {
    /// Base URL without a trailing slash, e.g. `https://ocr.bangla.gov.bd/dev`.
    pub base_url: Url,
    pub api_key: SecretString,
    pub api_secret: SecretString,
    /// `username:password` for HTTP Basic auth demanded by a proxy in front of
    /// the gateway (e.g. nginx `auth_basic`). Sent in addition to the signature.
    pub basic_auth: Option<SecretString>,
    /// Include the base URL's path prefix in the signed path.
    pub sign_base_path: bool,
    pub upload_file_field: String,
    /// Download query parameter that carries `txt`/`docx` (doc V3.0: `outputFileType`).
    pub download_format_param: String,
    /// `layoutAlgorithm` sent on every download (doc V3.0: required, `1` or `2`).
    pub layout_algorithm: u8,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub upload_timeout: Duration,
    /// Longest silence tolerated on the gateway SSE stream.
    pub sse_idle_timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct OcrLimits {
    pub max_pages: u32,
    pub max_upload_bytes: u64,
    pub max_image_pixels: u64,
    pub max_active_jobs_per_principal: u32,
    pub max_concurrent_uploads: u32,
    pub progress_poll_interval: Duration,
    pub max_tracking: Duration,
}

#[derive(Debug, Clone)]
pub struct RetentionConfig {
    pub job_retention_days: u32,
    pub audit_retention_days: u32,
}

/// 32-byte key that encrypts machine-client secrets at rest.
#[derive(Debug)]
pub struct MasterKey(SecretBox<[u8; 32]>);

impl MasterKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(SecretBox::new(Box::new(bytes)))
    }

    pub fn expose(&self) -> &[u8; 32] {
        self.0.expose_secret()
    }
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub idle_timeout: Duration,
    pub absolute_timeout: Duration,
    pub login_max_failures: u32,
}

/// Argon2id cost parameters (design D5: OWASP baseline m=19 MiB, t=2, p=1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordConfig {
    pub memory_kib: u32,
    pub time_cost: u32,
    pub parallelism: u32,
}

impl PasswordConfig {
    fn load(env: &mut Env<'_>) -> Self {
        let parallelism = env.number("ARGON2_PARALLELISM", 1u32, 1);
        Self {
            // Argon2 requires at least 8 KiB per lane.
            memory_kib: env.number("ARGON2_MEMORY_KIB", 19_456u32, 8 * parallelism.max(1)),
            time_cost: env.number("ARGON2_TIME_COST", 2u32, 1),
            parallelism,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MachineConfig {
    pub sig_window: Duration,
    pub rotation_grace: Duration,
    pub default_rate_limit_per_min: u32,
}

#[derive(Debug, Clone)]
pub struct WebhookConfig {
    pub enabled: bool,
    pub max_body_bytes: usize,
    pub tolerance: Duration,
    pub delivery_poll_interval: Duration,
}

/// Room for multipart boundaries and part headers on top of the file itself.
const MULTIPART_OVERHEAD_BYTES: u64 = 64 * 1024;

impl Config {
    /// Loads the configuration from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    /// Loads the configuration through `lookup` (the environment, or a map in tests).
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let mut env = Env::new(lookup);

        let public_origin = load_origin(&mut env);
        let base_path = load_base_path(&mut env);
        let bind_addr = env.socket_addr("BIND_ADDR", "0.0.0.0:8080");
        let metrics_bind_addr = env.socket_addr("METRICS_BIND_ADDR", "0.0.0.0:9090");
        let trusted_proxies = env.cidr_list("TRUSTED_PROXIES");
        let log_level = load_log_filter(&mut env);
        let database = DatabaseConfig::load(&mut env);
        let gateway = GatewayConfig::load(&mut env);
        let limits = OcrLimits::load(&mut env);
        let http = HttpConfig::load(&mut env, &limits, &gateway);
        let retention = RetentionConfig {
            job_retention_days: env.number("JOB_RETENTION_DAYS", 30, 1),
            audit_retention_days: env.number("AUDIT_RETENTION_DAYS", 365, 1),
        };
        let master_key = load_master_key(&mut env);
        let session = SessionConfig {
            idle_timeout: Duration::from_secs(
                60 * u64::from(env.number("SESSION_IDLE_TIMEOUT_MINS", 30u32, 1)),
            ),
            absolute_timeout: Duration::from_secs(
                3600 * u64::from(env.number("SESSION_ABSOLUTE_TIMEOUT_HOURS", 12u32, 1)),
            ),
            login_max_failures: env.number("LOGIN_MAX_FAILURES", 5, 1),
        };
        let password = PasswordConfig::load(&mut env);
        let machine = MachineConfig {
            sig_window: env.secs("MACHINE_SIG_WINDOW_SECS", 300),
            rotation_grace: Duration::from_secs(
                3600 * u64::from(env.number("MACHINE_SECRET_ROTATION_GRACE_HOURS", 24u32, 0)),
            ),
            default_rate_limit_per_min: env.number("MACHINE_DEFAULT_RATE_LIMIT_PER_MIN", 60, 1),
        };
        let webhook = WebhookConfig {
            enabled: env.boolean("OCR_WEBHOOK_ENABLED", false),
            max_body_bytes: env.number("OCR_WEBHOOK_MAX_BODY_BYTES", 65_536usize, 1),
            tolerance: env.secs("OCR_WEBHOOK_TOLERANCE_SECS", 300),
            delivery_poll_interval: env.secs("OCR_WEBHOOK_DELIVERY_POLL_SECS", 300),
        };

        env.finish()?;
        Ok(Self {
            public_origin,
            base_path,
            bind_addr,
            metrics_bind_addr,
            trusted_proxies,
            log_level,
            http,
            database,
            gateway,
            limits,
            retention,
            master_key,
            session,
            password,
            machine,
            webhook,
        })
    }
}

/// `OCR_BASE_PATH`: empty, or `/segment[/segment…]` of letters, digits, `-`, `_`, `.` with no trailing slash.
pub fn parse_base_path(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value == "/" {
        return Some(String::new());
    }
    let ok = value.starts_with('/')
        && !value.ends_with('/')
        && value[1..].split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        });
    ok.then(|| value.to_owned())
}

fn load_base_path(env: &mut Env<'_>) -> String {
    const VAR: &str = "OCR_BASE_PATH";
    match env.raw(VAR) {
        None => String::new(),
        Some(v) => parse_base_path(&v).unwrap_or_else(|| {
            env.fail(
                VAR,
                "must be empty or a path like /intOCR (no trailing slash)",
            );
            String::new()
        }),
    }
}

fn load_origin(env: &mut Env<'_>) -> String {
    const VAR: &str = "PUBLIC_ORIGIN";
    let Some(value) = env.raw(VAR) else {
        env.fail(VAR, "is required, e.g. https://ocr.example.gov.bd");
        return String::new();
    };
    let parsed = Url::parse(&value).ok().filter(|u| {
        matches!(u.scheme(), "https" | "http")
            && u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.path() == "/"
            && u.query().is_none()
            && u.fragment().is_none()
    });
    match parsed {
        Some(u) => u.origin().ascii_serialization(),
        None => {
            env.fail(
                VAR,
                "must be an origin (scheme://host[:port]) with no path, e.g. https://ocr.example.gov.bd",
            );
            String::new()
        }
    }
}

fn load_log_filter(env: &mut Env<'_>) -> String {
    let value = env.string("LOG_LEVEL", "info");
    if tracing_subscriber::EnvFilter::try_new(&value).is_err() {
        env.fail(
            "LOG_LEVEL",
            "is not a valid tracing filter (e.g. info, debug)",
        );
        return "info".to_owned();
    }
    value
}

fn load_master_key(env: &mut Env<'_>) -> MasterKey {
    load_master_key_named(env, "APP_MASTER_KEY")
}

fn load_master_key_named(env: &mut Env<'_>, var: &str) -> MasterKey {
    let zero = || MasterKey::from_bytes([0; 32]);
    let Some(secret) = env.secret(var, true) else {
        return zero();
    };
    let decoded = Zeroizing::new(
        STANDARD
            .decode(secret.expose_secret().trim())
            .unwrap_or_default(),
    );
    match <[u8; 32]>::try_from(decoded.as_slice()) {
        Ok(bytes) => MasterKey::from_bytes(bytes),
        Err(_) => {
            env.fail(
                var,
                "must be 32 random bytes, base64-encoded (openssl rand -base64 32)",
            );
            zero()
        }
    }
}

impl DatabaseConfig {
    fn load(env: &mut Env<'_>) -> Self {
        Self {
            url: load_db_url(env, "DATABASE_URL", "DATABASE_PASSWORD"),
            auto_migrate: env.boolean("DB_AUTO_MIGRATE", false),
            max_connections: env.number("DATABASE_MAX_CONNECTIONS", 20, 1),
        }
    }
}

/// Reads the DSN in `url_var` and, when `password_var` is set, injects that
/// password into it, so the URL itself can live in plain configuration.
fn load_db_url(env: &mut Env<'_>, url_var: &str, password_var: &str) -> SecretString {
    let url = env.secret(url_var, true);
    let password = env.secret(password_var, false);
    let Some(url) = url else {
        return empty_secret();
    };
    let Some(mut parsed) = Url::parse(url.expose_secret())
        .ok()
        .filter(|u| matches!(u.scheme(), "postgres" | "postgresql") && u.has_host())
    else {
        env.fail(url_var, "must be a postgres:// URL");
        return empty_secret();
    };
    let Some(password) = password else {
        return url;
    };
    if parsed.password().is_some() {
        env.fail(
            url_var,
            format!("already contains a password; remove it or unset {password_var}"),
        );
        return empty_secret();
    }
    if parsed.set_password(Some(password.expose_secret())).is_err() {
        env.fail(url_var, "cannot take a password (is a user name set?)");
        return empty_secret();
    }
    let full = Zeroizing::new(String::from(parsed));
    SecretString::from(full.as_str().to_owned())
}

/// Configuration of the one-shot `migrate` command. It connects as the owner
/// role and needs none of the gateway or crypto secrets.
#[derive(Debug)]
pub struct MigrateConfig {
    /// Owner-role DSN (`MIGRATE_DATABASE_URL`, password from `POSTGRES_PASSWORD`).
    pub url: SecretString,
    /// When set, the password given to the runtime role `ocr_app`.
    pub app_password: Option<SecretString>,
    pub log_level: String,
}

impl MigrateConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let mut env = Env::new(lookup);
        let url = load_db_url(&mut env, "MIGRATE_DATABASE_URL", "POSTGRES_PASSWORD");
        let app_password = env.secret("DATABASE_PASSWORD", false);
        if let Some(pw) = &app_password {
            if !pw.expose_secret().is_ascii() {
                env.fail(
                    "DATABASE_PASSWORD",
                    "must be ASCII (use openssl rand -base64 24)",
                );
            }
        }
        let log_level = load_log_filter(&mut env);
        env.finish()?;
        Ok(Self {
            url,
            app_password,
            log_level,
        })
    }
}

/// Configuration of the `create-admin` command: the runtime database and the
/// password hashing cost; none of the gateway or crypto secrets.
#[derive(Debug)]
pub struct AdminCliConfig {
    pub database_url: SecretString,
    pub password: PasswordConfig,
    pub log_level: String,
}

impl AdminCliConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let mut env = Env::new(lookup);
        let database_url = load_db_url(&mut env, "DATABASE_URL", "DATABASE_PASSWORD");
        let password = PasswordConfig::load(&mut env);
        let log_level = load_log_filter(&mut env);
        env.finish()?;
        Ok(Self {
            database_url,
            password,
            log_level,
        })
    }
}

/// Configuration of the `rekey` command: the runtime database, the key the
/// secrets are encrypted under now (`APP_MASTER_KEY_OLD`), and the key to move to
/// (`APP_MASTER_KEY`).
#[derive(Debug)]
pub struct RekeyConfig {
    pub database_url: SecretString,
    pub old_key: MasterKey,
    pub new_key: MasterKey,
}

impl RekeyConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let mut env = Env::new(lookup);
        let database_url = load_db_url(&mut env, "DATABASE_URL", "DATABASE_PASSWORD");
        let old_key = load_master_key_named(&mut env, "APP_MASTER_KEY_OLD");
        let new_key = load_master_key_named(&mut env, "APP_MASTER_KEY");
        if old_key.expose() == new_key.expose() {
            env.fail("APP_MASTER_KEY", "must differ from APP_MASTER_KEY_OLD");
        }
        env.finish()?;
        Ok(Self {
            database_url,
            old_key,
            new_key,
        })
    }
}

impl GatewayConfig {
    /// Only the gateway settings (for `check-gateway`).
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let mut env = Env::new(lookup);
        let cfg = Self::load(&mut env);
        env.finish()?;
        Ok(cfg)
    }

    fn load(env: &mut Env<'_>) -> Self {
        Self {
            base_url: load_gateway_url(env),
            api_key: env
                .secret("OCR_GATEWAY_API_KEY", true)
                .unwrap_or_else(empty_secret),
            api_secret: env
                .secret("OCR_GATEWAY_API_SECRET", true)
                .unwrap_or_else(empty_secret),
            basic_auth: load_basic_auth(env),
            sign_base_path: env.boolean("OCR_GATEWAY_SIGN_BASE_PATH", false),
            upload_file_field: env.token("OCR_GATEWAY_UPLOAD_FILE_FIELD", "file"),
            download_format_param: env.token("OCR_GATEWAY_DOWNLOAD_FORMAT_PARAM", "outputFileType"),
            layout_algorithm: load_layout_algorithm(env),
            connect_timeout: env.secs("OCR_GATEWAY_CONNECT_TIMEOUT_SECS", 10),
            request_timeout: env.secs("OCR_GATEWAY_REQUEST_TIMEOUT_SECS", 60),
            upload_timeout: env.secs("OCR_GATEWAY_UPLOAD_TIMEOUT_SECS", 120),
            sse_idle_timeout: env.secs("OCR_GATEWAY_SSE_IDLE_TIMEOUT_SECS", 90),
        }
    }
}

/// `OCR_GATEWAY_LAYOUT_ALGORITHM`: `1` (default) or `2`, the only values the
/// gateway's download API accepts.
fn load_layout_algorithm(env: &mut Env<'_>) -> u8 {
    const VAR: &str = "OCR_GATEWAY_LAYOUT_ALGORITHM";
    match env.raw(VAR).as_deref() {
        None | Some("1") => 1,
        Some("2") => 2,
        Some(_) => {
            env.fail(VAR, "must be 1 or 2");
            1
        }
    }
}

/// `OCR_GATEWAY_BASIC_AUTH`(`_FILE`): optional `username:password`. Unset or
/// empty (the compose default is an empty secret file) turns Basic auth off.
fn load_basic_auth(env: &mut Env<'_>) -> Option<SecretString> {
    const VAR: &str = "OCR_GATEWAY_BASIC_AUTH";
    let credential = env.secret(VAR, false)?;
    let value = credential.expose_secret();
    let valid = !value.chars().any(char::is_control)
        && value
            .split_once(':')
            .is_some_and(|(user, password)| !user.is_empty() && !password.is_empty());
    if valid {
        Some(credential)
    } else {
        env.fail(VAR, "must be one line of username:password, both non-empty");
        None
    }
}

const DEFAULT_GATEWAY_URL: &str = "https://ocr.bangla.gov.bd/dev";

fn load_gateway_url(env: &mut Env<'_>) -> Url {
    const VAR: &str = "OCR_GATEWAY_BASE_URL";
    let fallback = || Url::parse(DEFAULT_GATEWAY_URL).unwrap_or_else(|_| unreachable!());
    let value = env.string(VAR, DEFAULT_GATEWAY_URL);
    // Plain http:// is only for the e2e profile's fake gateway, and only when asked for.
    let allow_http = env.boolean("OCR_GATEWAY_ALLOW_INSECURE", false);
    let parsed = Url::parse(&value).ok().filter(|u| {
        (u.scheme() == "https" || (allow_http && u.scheme() == "http"))
            && u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
    });
    match parsed {
        Some(mut url) => {
            let path = url.path().trim_end_matches('/').to_owned();
            url.set_path(&path);
            url
        }
        None => {
            env.fail(VAR, "must be an https:// URL with no query or credentials");
            fallback()
        }
    }
}

impl OcrLimits {
    fn load(env: &mut Env<'_>) -> Self {
        Self {
            max_pages: env.number("OCR_MAX_PAGES", 20, 1),
            max_upload_bytes: env.number("OCR_MAX_UPLOAD_BYTES", 26_214_400, 1),
            max_image_pixels: env.number("OCR_MAX_IMAGE_PIXELS", 60_000_000, 1),
            max_active_jobs_per_principal: env.number("OCR_MAX_ACTIVE_JOBS_PER_PRINCIPAL", 5, 1),
            max_concurrent_uploads: env.number("OCR_MAX_CONCURRENT_UPLOADS", 4, 1),
            progress_poll_interval: env.secs("OCR_PROGRESS_POLL_INTERVAL_SECS", 10),
            max_tracking: env.secs("OCR_MAX_TRACKING_SECS", 10_800),
        }
    }
}

impl HttpConfig {
    fn load(env: &mut Env<'_>, limits: &OcrLimits, gateway: &GatewayConfig) -> Self {
        const TIMEOUT_VAR: &str = "HTTP_REQUEST_TIMEOUT_SECS";
        let request_timeout = env.secs(TIMEOUT_VAR, 180);
        if request_timeout <= gateway.upload_timeout {
            env.fail(
                TIMEOUT_VAR,
                "must be larger than OCR_GATEWAY_UPLOAD_TIMEOUT_SECS (uploads run inline)",
            );
        }
        let body_limit = limits
            .max_upload_bytes
            .saturating_add(MULTIPART_OVERHEAD_BYTES);
        Self {
            body_limit_bytes: usize::try_from(body_limit).unwrap_or(usize::MAX),
            request_timeout,
            max_concurrent_requests: env.number("HTTP_MAX_CONCURRENT_REQUESTS", 1024, 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, io::Write};

    use super::*;

    const KEY: &str = "unit-test-api-key-0001";
    const SECRET: &str = "unit-test-api-secret-0001";
    // base64 of 32 bytes of 0x07
    const MASTER: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

    fn base() -> HashMap<String, String> {
        [
            ("PUBLIC_ORIGIN", "https://ocr.test"),
            ("DATABASE_URL", "postgres://ocr_app@db:5432/ocr"),
            ("DATABASE_PASSWORD", "unit-test-db-password"),
            ("OCR_GATEWAY_API_KEY", KEY),
            ("OCR_GATEWAY_API_SECRET", SECRET),
            ("APP_MASTER_KEY", MASTER),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
    }

    fn load(vars: &HashMap<String, String>) -> Result<Config, ConfigError> {
        Config::from_lookup(&|name| vars.get(name).cloned())
    }

    fn with(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        let mut vars = base();
        for (k, v) in pairs {
            vars.insert((*k).to_owned(), (*v).to_owned());
        }
        vars
    }

    #[test]
    fn defaults_load() {
        let cfg = load(&base()).unwrap();
        assert_eq!(cfg.public_origin, "https://ocr.test");
        assert_eq!(cfg.gateway.base_url.as_str(), DEFAULT_GATEWAY_URL);
        assert_eq!(cfg.gateway.upload_file_field, "file");
        assert_eq!(cfg.gateway.download_format_param, "outputFileType");
        assert_eq!(cfg.gateway.layout_algorithm, 1);
        assert_eq!(cfg.limits.max_upload_bytes, 26_214_400);
        assert!(!cfg.webhook.enabled);
        assert_eq!(cfg.master_key.expose(), &[7u8; 32]);
        assert_eq!(
            cfg.database.url.expose_secret(),
            "postgres://ocr_app:unit-test-db-password@db:5432/ocr"
        );
    }

    #[test]
    fn max_pages_unset_defaults_to_20() {
        assert_eq!(load(&base()).unwrap().limits.max_pages, 20);
    }

    #[test]
    fn max_pages_from_env() {
        let cfg = load(&with(&[("OCR_MAX_PAGES", "5")])).unwrap();
        assert_eq!(cfg.limits.max_pages, 5);
    }

    #[test]
    fn max_pages_invalid_is_a_startup_error_naming_it() {
        for bad in ["0", "abc", "-3", "2.5"] {
            let err = load(&with(&[("OCR_MAX_PAGES", bad)])).unwrap_err();
            assert!(err.names("OCR_MAX_PAGES"), "{bad}: {err}");
            assert!(err.to_string().contains("OCR_MAX_PAGES"));
        }
    }

    #[test]
    fn missing_gateway_secret_is_named() {
        let mut vars = base();
        vars.remove("OCR_GATEWAY_API_SECRET");
        let err = load(&vars).unwrap_err();
        assert!(err.names("OCR_GATEWAY_API_SECRET"), "{err}");
    }

    #[test]
    fn placeholder_secret_rejected() {
        let err = load(&with(&[("OCR_GATEWAY_API_KEY", "CHANGE_ME")])).unwrap_err();
        assert!(err.names("OCR_GATEWAY_API_KEY"), "{err}");
    }

    #[test]
    fn secret_from_file_trims_trailing_newline() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"secret-from-file-0001\r\n").unwrap();
        let mut vars = base();
        vars.remove("OCR_GATEWAY_API_SECRET");
        vars.insert(
            "OCR_GATEWAY_API_SECRET_FILE".into(),
            file.path().display().to_string(),
        );
        let cfg = load(&vars).unwrap();
        assert_eq!(
            cfg.gateway.api_secret.expose_secret(),
            "secret-from-file-0001"
        );
    }

    #[test]
    fn layout_algorithm_accepts_only_1_or_2() {
        for (value, want) in [("1", 1), ("2", 2), (" 2 ", 2)] {
            let cfg = load(&with(&[("OCR_GATEWAY_LAYOUT_ALGORITHM", value)])).unwrap();
            assert_eq!(cfg.gateway.layout_algorithm, want, "{value:?}");
        }
        for bad in ["0", "3", "one", "1.0"] {
            let err = load(&with(&[("OCR_GATEWAY_LAYOUT_ALGORITHM", bad)])).unwrap_err();
            assert!(err.names("OCR_GATEWAY_LAYOUT_ALGORITHM"), "{bad}: {err}");
        }
    }

    #[test]
    fn basic_auth_is_off_by_default_and_when_its_file_is_empty() {
        assert!(load(&base()).unwrap().gateway.basic_auth.is_none());
        let empty = tempfile::NamedTempFile::new().unwrap();
        let cfg = load(&with(&[(
            "OCR_GATEWAY_BASIC_AUTH_FILE",
            &empty.path().display().to_string(),
        )]))
        .unwrap();
        assert!(cfg.gateway.basic_auth.is_none());
    }

    #[test]
    fn basic_auth_from_file_keeps_colons_in_the_password() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"proxy-user:pa:ss-0001\n").unwrap();
        let cfg = load(&with(&[(
            "OCR_GATEWAY_BASIC_AUTH_FILE",
            &file.path().display().to_string(),
        )]))
        .unwrap();
        assert_eq!(
            cfg.gateway.basic_auth.unwrap().expose_secret(),
            "proxy-user:pa:ss-0001"
        );
    }

    #[test]
    fn malformed_basic_auth_is_named_without_its_value() {
        for bad in [
            "nocolonvalue-0001",
            ":lonepass-0001",
            "loneuser-0001:",
            "user-0001:pass\nsecondline",
        ] {
            let err = load(&with(&[("OCR_GATEWAY_BASIC_AUTH", bad)])).unwrap_err();
            assert!(err.names("OCR_GATEWAY_BASIC_AUTH"), "{bad}: {err}");
            assert!(!err.to_string().contains("0001"), "{err}");
        }
    }

    #[test]
    fn secret_and_file_both_set_is_an_error() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().display().to_string();
        let err = load(&with(&[("OCR_GATEWAY_API_SECRET_FILE", &path)])).unwrap_err();
        assert!(err.names("OCR_GATEWAY_API_SECRET"), "{err}");
    }

    #[test]
    fn unreadable_secret_file_is_named() {
        let mut vars = base();
        vars.remove("APP_MASTER_KEY");
        vars.insert("APP_MASTER_KEY_FILE".into(), "/nonexistent/key".into());
        let err = load(&vars).unwrap_err();
        assert!(err.names("APP_MASTER_KEY_FILE"), "{err}");
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let cfg = load(&base()).unwrap();
        let dump = format!("{cfg:?}");
        for value in [KEY, SECRET, MASTER, "unit-test-db-password"] {
            assert!(!dump.contains(value), "Debug leaked a secret value");
        }
        assert!(dump.contains("REDACTED"));
    }

    #[test]
    fn invalid_secret_error_does_not_include_value() {
        let bad = "definitely-not-a-32-byte-key";
        let err = load(&with(&[("APP_MASTER_KEY", bad)])).unwrap_err();
        assert!(err.names("APP_MASTER_KEY"));
        assert!(!err.to_string().contains(bad));
        assert!(!format!("{err:?}").contains(bad));
    }

    #[test]
    fn non_https_gateway_url_rejected() {
        let err = load(&with(&[(
            "OCR_GATEWAY_BASE_URL",
            "http://ocr.bangla.gov.bd/dev",
        )]))
        .unwrap_err();
        assert!(err.names("OCR_GATEWAY_BASE_URL"), "{err}");
    }

    #[test]
    fn plain_http_needs_the_explicit_e2e_flag_and_nothing_else_relaxes() {
        let url = ("OCR_GATEWAY_BASE_URL", "http://fake-gateway:8080/dev");
        let cfg = load(&with(&[url, ("OCR_GATEWAY_ALLOW_INSECURE", "true")])).unwrap();
        assert_eq!(
            cfg.gateway.base_url.as_str(),
            "http://fake-gateway:8080/dev"
        );
        assert!(load(&with(&[url, ("OCR_GATEWAY_ALLOW_INSECURE", "false")])).is_err());
        // The flag allows http only; other schemes and credentials stay refused.
        for bad in [
            "ftp://gw.test/dev",
            "http://user:pw@gw.test/dev",
            "http://gw.test/dev?x=1",
        ] {
            let err = load(&with(&[
                ("OCR_GATEWAY_BASE_URL", bad),
                ("OCR_GATEWAY_ALLOW_INSECURE", "true"),
            ]))
            .unwrap_err();
            assert!(err.names("OCR_GATEWAY_BASE_URL"), "{bad}");
        }
    }

    #[test]
    fn base_path_rules() {
        assert_eq!(load(&base()).unwrap().base_path, "");
        assert_eq!(
            load(&with(&[("OCR_BASE_PATH", "/intOCR")]))
                .unwrap()
                .base_path,
            "/intOCR"
        );
        assert_eq!(
            load(&with(&[("OCR_BASE_PATH", "/")])).unwrap().base_path,
            ""
        );
        assert_eq!(
            load(&with(&[("OCR_BASE_PATH", "/a/b-c_d.e")]))
                .unwrap()
                .base_path,
            "/a/b-c_d.e"
        );
        for bad in [
            "intOCR",
            "/intOCR/",
            "//x",
            "/a//b",
            "/../x",
            "/a b",
            "/a?x=1",
            "/ö",
            "https://x/y",
        ] {
            let err = load(&with(&[("OCR_BASE_PATH", bad)])).unwrap_err();
            assert!(err.names("OCR_BASE_PATH"), "{bad}");
        }
    }

    #[test]
    fn gateway_url_trailing_slash_trimmed() {
        let cfg = load(&with(&[("OCR_GATEWAY_BASE_URL", "https://gw.test/dev/")])).unwrap();
        assert_eq!(cfg.gateway.base_url.path(), "/dev");
    }

    #[test]
    fn public_origin_must_be_an_origin() {
        for bad in ["ocr.test", "https://ocr.test/app", "ftp://ocr.test"] {
            let err = load(&with(&[("PUBLIC_ORIGIN", bad)])).unwrap_err();
            assert!(err.names("PUBLIC_ORIGIN"), "{bad}");
        }
        let cfg = load(&with(&[("PUBLIC_ORIGIN", "https://ocr.test:8443/")])).unwrap();
        assert_eq!(cfg.public_origin, "https://ocr.test:8443");
    }

    #[test]
    fn trusted_proxies_parse() {
        let cfg = load(&with(&[(
            "TRUSTED_PROXIES",
            "172.20.151.0/27, 10.0.0.1/32",
        )]))
        .unwrap();
        assert_eq!(cfg.trusted_proxies.len(), 2);
        let err = load(&with(&[("TRUSTED_PROXIES", "not-a-cidr")])).unwrap_err();
        assert!(err.names("TRUSTED_PROXIES"));
    }

    #[test]
    fn request_timeout_must_exceed_upload_timeout() {
        let err = load(&with(&[("HTTP_REQUEST_TIMEOUT_SECS", "60")])).unwrap_err();
        assert!(err.names("HTTP_REQUEST_TIMEOUT_SECS"));
    }

    #[test]
    fn database_password_conflicts_with_url_password() {
        let err = load(&with(&[("DATABASE_URL", "postgres://u:inline@db/ocr")])).unwrap_err();
        assert!(err.names("DATABASE_URL"));
        assert!(!err.to_string().contains("inline"));
    }

    #[test]
    fn migrate_config_injects_owner_password() {
        let vars: HashMap<String, String> = [
            (
                "MIGRATE_DATABASE_URL",
                "postgres://ocr_migrator@db:5432/ocr",
            ),
            ("POSTGRES_PASSWORD", "owner-pw-0001"),
            ("DATABASE_PASSWORD", "app-pw-0001"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let cfg = MigrateConfig::from_lookup(&|n| vars.get(n).cloned()).unwrap();
        assert_eq!(
            cfg.url.expose_secret(),
            "postgres://ocr_migrator:owner-pw-0001@db:5432/ocr"
        );
        assert_eq!(cfg.app_password.unwrap().expose_secret(), "app-pw-0001");
        let err = MigrateConfig::from_lookup(&|_| None).unwrap_err();
        assert!(err.names("MIGRATE_DATABASE_URL"));
    }

    #[test]
    fn all_issues_reported_together() {
        let err = load(&with(&[("OCR_MAX_PAGES", "0"), ("LOG_LEVEL", "[[[")])).unwrap_err();
        assert!(
            err.names("OCR_MAX_PAGES") && err.names("LOG_LEVEL"),
            "{err}"
        );
    }
}
