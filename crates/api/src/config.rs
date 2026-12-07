use std::env;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub database_url: String,
    pub surge_mode: SurgeMode,
    pub surge_cookie_domain: String,
    /// Session lifetime handed to the browser router. Embedded mode also uses
    /// it as the engine's session TTL; in remote mode the upstream
    /// surge-server owns expiry and this only describes it.
    pub surge_session_ttl_hours: u64,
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
        Self::try_from_env().unwrap_or_else(|err| panic!("{err}"))
    }

    /// `from_env` as an error rather than a panic, for admin commands.
    pub fn try_from_env() -> Result<Self, String> {
        #[cfg(feature = "test-provider")]
        if env::var("SURGE_TEST_PROVIDER").as_deref() == Ok("true") {
            return Ok(Self::Test);
        }

        Ok(match env::var("SURGE_MODE").as_deref() {
            Ok("embedded") => Self::Embedded {
                pepper: env::var("SURGE_PEPPER")
                    .map_err(|_| "SURGE_PEPPER must be set in embedded mode".to_owned())?,
            },
            _ => Self::Remote {
                url: env::var("SURGE_URL").unwrap_or_else(|_| "http://localhost:3000".to_owned()),
                service_token: env::var("SURGE_SERVICE_TOKEN")
                    .map_err(|_| "SURGE_SERVICE_TOKEN must be set in remote mode".to_owned())?,
            },
        })
    }
}

/// The test provider's fixture: its session directory, which also owns its
/// fixed domain, is Herald's default directory, so the migrated deployment
/// units serve test sessions. Auth and domain reads share this one fixture.
#[cfg(feature = "test-provider")]
pub fn surge_test_config() -> surge::TestConfig {
    surge::TestConfig {
        directory_id: crate::directories::DEFAULT_DIRECTORY_ID,
        ..surge::TestConfig::default()
    }
}

/// Session lifetime in hours: `SURGE_SESSION_TTL_HOURS`, default 30 days.
pub fn surge_session_ttl_hours() -> u64 {
    env::var("SURGE_SESSION_TTL_HOURS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(720)
}

/// Snowflake node identity: `SNOWFLAKE_MACHINE_ID` and `SNOWFLAKE_NODE_ID`.
pub fn snowflake_ids() -> (i32, i32) {
    let read = |name: &str| {
        env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1)
    };
    (read("SNOWFLAKE_MACHINE_ID"), read("SNOWFLAKE_NODE_ID"))
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            database_url: env::var("DATABASE_URL").expect("DATABASE_URL must be set"),
            surge_mode: SurgeMode::from_env(),
            surge_cookie_domain: env::var("SURGE_COOKIE_DOMAIN")
                .unwrap_or_else(|_| ".panit.dev".to_owned()),
            surge_session_ttl_hours: surge_session_ttl_hours(),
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
            snowflake_machine_id: snowflake_ids().0,
            snowflake_node_id: snowflake_ids().1,
        }
    }
}
