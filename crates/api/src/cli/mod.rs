//! herald-api's command line, modelled on surge-server's: `serve` runs the
//! server, and each admin command lives in its own module and sets up only
//! what it needs (see `context`).
use clap::Parser;

mod context;
mod migrate_cmd;
mod serve_cmd;

pub use migrate_cmd::migrate;
pub use serve_cmd::{serve, ServeArgs};

#[derive(Debug, Parser)]
#[command(name = "herald-api", about = "Herald mail API server")]
pub enum Cli {
    /// Apply pending migrations, then serve the HTTP API and background jobs.
    Serve(ServeArgs),
    /// Apply pending database migrations and exit. Needs only DATABASE_URL.
    Migrate,
}

pub async fn run(cli: Cli) -> anyhow::Result<()> {
    match cli {
        Cli::Serve(args) => serve(args).await,
        Cli::Migrate => migrate().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_subcommands() {
        assert!(matches!(
            Cli::try_parse_from(["herald-api", "serve"]).unwrap(),
            Cli::Serve(ServeArgs {})
        ));
        assert!(matches!(
            Cli::try_parse_from(["herald-api", "migrate"]).unwrap(),
            Cli::Migrate
        ));
    }

    #[test]
    fn requires_a_known_subcommand() {
        // Bare invocation prints help instead of starting a server.
        let bare = Cli::try_parse_from(["herald-api"]).unwrap_err();
        assert_eq!(
            bare.kind(),
            clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
        // The removed operator command must not fall through to serve.
        assert!(Cli::try_parse_from(["herald-api", "bind-mail-domain", "example.test"]).is_err());
        assert!(Cli::try_parse_from(["herald-api", "migrate", "--unknown"]).is_err());
        assert!(Cli::try_parse_from(["herald-api", "serve", "extra"]).is_err());
    }
}
