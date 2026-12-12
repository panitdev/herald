use std::env;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub database_url: String,
    pub pyratite_mode: PyratiteMode,
    pub pyratite_cookie_domain: String,
    /// Session lifetime handed to the browser router. Embedded mode also uses
    /// it as the engine's session TTL; in remote mode the upstream
    /// pyratite-server owns expiry and this only describes it.
    pub pyratite_session_ttl_hours: u64,
    pub blob_store_root: PathBuf,
    pub api_port: u16,
    pub cors_origins: Vec<String>,
    pub snowflake_machine_id: i32,
    pub snowflake_node_id: i32,
}

#[derive(Clone, Debug)]
pub enum PyratiteMode {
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

impl PyratiteMode {
    /// Reads only the Pyratite variables, so admin commands can reach Pyratite
    /// without the server's full configuration.
    pub fn from_env() -> Self {
        Self::try_from_env().unwrap_or_else(|err| panic!("{err}"))
    }

    /// `from_env` as an error rather than a panic, for admin commands.
    pub fn try_from_env() -> Result<Self, String> {
        #[cfg(feature = "test-provider")]
        if env::var("PYRATITE_TEST_PROVIDER").as_deref() == Ok("true") {
            return Ok(Self::Test);
        }

        Ok(match env::var("PYRATITE_MODE").as_deref() {
            Ok("embedded") => Self::Embedded {
                pepper: env::var("PYRATITE_PEPPER")
                    .map_err(|_| "PYRATITE_PEPPER must be set in embedded mode".to_owned())?,
            },
            _ => Self::Remote {
                url: env::var("PYRATITE_URL")
                    .unwrap_or_else(|_| "http://localhost:3000".to_owned()),
                service_token: env::var("PYRATITE_SERVICE_TOKEN")
                    .map_err(|_| "PYRATITE_SERVICE_TOKEN must be set in remote mode".to_owned())?,
            },
        })
    }
}

/// The test provider's fixture: its session directory, which also owns its
/// fixed domain, is Herald's default directory, so the migrated deployment
/// units serve test sessions. Auth and domain reads share this one fixture.
#[cfg(feature = "test-provider")]
pub fn pyratite_test_config() -> pyratite::TestConfig {
    pyratite::TestConfig {
        directory_id: crate::directories::DEFAULT_DIRECTORY_ID,
        ..pyratite::TestConfig::default()
    }
}

/// Session lifetime in hours: `PYRATITE_SESSION_TTL_HOURS`, default 30 days.
pub fn pyratite_session_ttl_hours() -> u64 {
    env::var("PYRATITE_SESSION_TTL_HOURS")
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
            pyratite_mode: PyratiteMode::from_env(),
            pyratite_cookie_domain: env::var("PYRATITE_COOKIE_DOMAIN")
                .unwrap_or_else(|_| ".panit.dev".to_owned()),
            pyratite_session_ttl_hours: pyratite_session_ttl_hours(),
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
