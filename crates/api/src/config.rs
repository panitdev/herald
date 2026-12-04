use std::env;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub database_url: String,
    pub internal_secret: String,
    pub worker_url: String,
    pub surge_mode: SurgeMode,
    pub surge_cookie_domain: String,
    /// Session lifetime handed to the browser router. Embedded mode also uses
    /// it as the engine's session TTL; in remote mode the upstream
    /// surge-server owns expiry and this only describes it.
    pub surge_session_ttl_hours: u64,
    pub system_receiver_domain: String,
    pub system_directory_id: uuid::Uuid,
    pub blob_store_root: PathBuf,
    pub api_port: u16,
    pub cors_origins: Vec<String>,
    pub snowflake_machine_id: i32,
    pub snowflake_node_id: i32,
}

#[derive(Clone, Debug)]
pub enum SurgeMode {
    #[cfg(feature = "test-provider")]
    Test,
    Remote {
        url: String,
        service_token: String,
    },
    Embedded {
        pepper: String,
    },
}

impl SurgeMode {
    /// Reads only the Surge variables, so admin commands can reach Surge
    /// without the server's full configuration.
    pub fn from_env() -> Self {
        #[cfg(feature = "test-provider")]
        if env::var("SURGE_TEST_PROVIDER").as_deref() == Ok("true") {
            return Self::Test;
        }

        match env::var("SURGE_MODE").as_deref() {
            Ok("embedded") => Self::Embedded {
                pepper: env::var("SURGE_PEPPER")
                    .expect("SURGE_PEPPER must be set in embedded mode"),
            },
            _ => Self::Remote {
                url: env::var("SURGE_URL").unwrap_or_else(|_| "http://localhost:3000".to_owned()),
                service_token: env::var("SURGE_SERVICE_TOKEN")
                    .expect("SURGE_SERVICE_TOKEN must be set in remote mode"),
            },
        }
    }
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            database_url: env::var("DATABASE_URL").expect("DATABASE_URL must be set"),
            internal_secret: env::var("HERALD_INTERNAL_SECRET")
                .expect("HERALD_INTERNAL_SECRET must be set"),
            worker_url: env::var("HERALD_WORKER_URL").expect("HERALD_WORKER_URL must be set"),
            surge_mode: SurgeMode::from_env(),
            surge_cookie_domain: env::var("SURGE_COOKIE_DOMAIN")
                .unwrap_or_else(|_| ".panit.dev".to_owned()),
            surge_session_ttl_hours: env::var("SURGE_SESSION_TTL_HOURS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(720),
            system_directory_id: env::var("SYSTEM_DIRECTORY_ID")
                .map(|value| value.parse().expect("SYSTEM_DIRECTORY_ID must be a UUID"))
                .unwrap_or(crate::directories::DEFAULT_DIRECTORY_ID),
            system_receiver_domain: env::var("SYSTEM_RECEIVER_DOMAIN")
                .unwrap_or_else(|_| "panit.dev".to_owned()),
            blob_store_root: env::var("BLOB_STORE_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("./data/blobs")),
            api_port: env::var("API_PORT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3001),
            cors_origins: env::var("CORS_ORIGIN")
                .ok()
                .map(|value| {
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            snowflake_machine_id: env::var("SNOWFLAKE_MACHINE_ID")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1),
            snowflake_node_id: env::var("SNOWFLAKE_NODE_ID")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1),
        }
    }
}
