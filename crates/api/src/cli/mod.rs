//! herald-api's command line, modelled on pyratite-server's: `serve` runs the
//! server, and each admin command lives in its own module and sets up only
//! what it needs (see `context`).
use clap::Parser;

mod context;
mod mail_cmd;
mod migrate_cmd;
mod receiver_cmd;
mod sender_cmd;
mod serve_cmd;

pub use migrate_cmd::migrate;
pub use serve_cmd::{serve, ServeArgs};

/// Unit commands address a directory by its Pyratite UUID, never by domain, and
/// read secrets from stdin, never argv. They print JSON on stdout.
#[derive(Debug, Parser)]
#[command(name = "herald-api", about = "Herald mail API server")]
pub enum Cli {
    /// Apply pending migrations, then serve the HTTP API and background jobs.
    Serve(ServeArgs),
    /// Apply pending database migrations and exit. Needs only DATABASE_URL.
    Migrate,
    /// Manage a directory's inbound receiver.
    #[command(subcommand)]
    Receiver(receiver_cmd::ReceiverCommand),
    /// Manage a directory's outbound sender.
    #[command(subcommand)]
    Sender(sender_cmd::SenderCommand),
    /// Manage and check the mail DNS records of a directory's domain.
    #[command(subcommand)]
    Mail(mail_cmd::MailCommand),
}

impl Cli {
    /// Admin commands log to stderr so their JSON on stdout stays clean.
    pub fn logs_to_stderr(&self) -> bool {
        !matches!(self, Cli::Serve(_))
    }
}

pub async fn run(cli: Cli) -> anyhow::Result<()> {
    let mut stdin = std::io::stdin();
    match cli {
        Cli::Serve(args) => serve(args).await,
        Cli::Migrate => migrate().await,
        Cli::Receiver(command) => receiver_cmd::run(command, &mut stdin).await,
        Cli::Sender(command) => sender_cmd::run(command, &mut stdin).await,
        Cli::Mail(command) => mail_cmd::run(command).await,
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

    const DIRECTORY: &str = "00000000-0000-0000-0000-000000000001";

    fn parses(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("herald-api").chain(args.iter().copied()))
            .unwrap_or_else(|err| panic!("{args:?}: {err}"))
    }

    fn refused(args: &[&str]) {
        assert!(
            Cli::try_parse_from(std::iter::once("herald-api").chain(args.iter().copied())).is_err(),
            "accepted {args:?}"
        );
    }

    #[test]
    fn parses_receiver_commands() {
        use receiver_cmd::ReceiverCommand as R;
        match parses(&[
            "receiver",
            "create",
            DIRECTORY,
            "--worker-url",
            "https://w.test",
            "--name",
            "Main",
            "--token-stdin",
        ]) {
            Cli::Receiver(R::Create(args)) => {
                assert_eq!(args.directory_id.to_string(), DIRECTORY);
                assert_eq!(args.worker_url, "https://w.test");
                assert_eq!(args.name.as_deref(), Some("Main"));
                assert!(args.token_stdin);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parses(&["receiver", "create", DIRECTORY, "--worker-url", "https://w.test"]),
            Cli::Receiver(R::Create(args)) if !args.token_stdin && args.name.is_none()
        ));
        assert!(matches!(
            parses(&["receiver", "list"]),
            Cli::Receiver(R::List(args)) if args.directory.is_none()
        ));
        assert!(matches!(
            parses(&["receiver", "list", "--directory", DIRECTORY]),
            Cli::Receiver(R::List(args)) if args.directory.is_some()
        ));
        assert!(matches!(
            parses(&["receiver", "rotate-token", DIRECTORY, "--token-stdin"]),
            Cli::Receiver(R::RotateToken(args)) if args.token_stdin
        ));
        assert!(matches!(
            parses(&["receiver", "enable", DIRECTORY]),
            Cli::Receiver(R::Enable(_))
        ));
        assert!(matches!(
            parses(&["receiver", "disable", DIRECTORY]),
            Cli::Receiver(R::Disable(_))
        ));
        assert!(matches!(
            parses(&["receiver", "delete", DIRECTORY, "--allow-unreachable-worker"]),
            Cli::Receiver(R::Delete(args)) if args.allow_unreachable_worker
        ));
        // The worker URL is required, and a directory is a UUID, never a domain.
        refused(&["receiver", "create", DIRECTORY]);
        refused(&[
            "receiver",
            "create",
            "panit.dev",
            "--worker-url",
            "https://w.test",
        ]);
        refused(&["receiver", "enable", "panit.dev"]);
    }

    #[test]
    fn parses_sender_commands() {
        use sender_cmd::{ProviderArgs as P, SenderCommand as S};
        assert!(matches!(
            parses(&["sender", "set", DIRECTORY, "resend", "--api-key-stdin"]),
            Cli::Sender(S::Set(args)) if matches!(args.provider, P::Resend { api_key_stdin: true })
        ));
        match parses(&[
            "sender",
            "set",
            DIRECTORY,
            "--name",
            "Out",
            "ses",
            "--region",
            "us-east-1",
            "--access-key-id",
            "AKIA",
            "--secret-stdin",
        ]) {
            Cli::Sender(S::Set(args)) => {
                assert_eq!(args.name.as_deref(), Some("Out"));
                assert!(matches!(
                    args.provider,
                    P::Ses { region, access_key_id, secret_stdin: true }
                        if region == "us-east-1" && access_key_id == "AKIA"
                ));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parses(&["sender", "list"]),
            Cli::Sender(S::List(_))
        ));
        assert!(matches!(
            parses(&["sender", "enable", DIRECTORY]),
            Cli::Sender(S::Enable(_))
        ));
        assert!(matches!(
            parses(&["sender", "disable", DIRECTORY]),
            Cli::Sender(S::Disable(_))
        ));
        assert!(matches!(
            parses(&["sender", "delete", DIRECTORY]),
            Cli::Sender(S::Delete(_))
        ));
        // SES needs its region and key ID.
        refused(&["sender", "set", DIRECTORY, "ses", "--secret-stdin"]);
        refused(&["sender", "set", DIRECTORY, "smtp"]);
    }

    #[test]
    fn parses_mail_commands() {
        use mail_cmd::{MailCommand as M, RecordsCommand as R};
        match parses(&[
            "mail",
            "records",
            "set",
            DIRECTORY,
            "--mx",
            "10 mx.a.test.",
            "--mx",
            "20 mx.b.test.",
            "--spf",
            "v=spf1 -all",
            "--dkim-cname",
            "s1._domainkey.d.test=s1.dkim.test.",
            "--dkim-txt",
            "_amazonses.d.test=abc=",
            "--dmarc",
            "v=DMARC1; p=reject",
        ]) {
            Cli::Mail(M::Records(R::Set(args))) => {
                assert_eq!(args.mx, ["10 mx.a.test.", "20 mx.b.test."]);
                assert_eq!(args.spf.as_deref(), Some("v=spf1 -all"));
                assert_eq!(
                    args.dkim_cname,
                    [(
                        "s1._domainkey.d.test".to_owned(),
                        "s1.dkim.test.".to_owned()
                    )]
                );
                // Split at the first `=`: values may contain more.
                assert_eq!(
                    args.dkim_txt,
                    [("_amazonses.d.test".to_owned(), "abc=".to_owned())]
                );
                assert_eq!(args.dmarc.as_deref(), Some("v=DMARC1; p=reject"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parses(&["mail", "records", "show", DIRECTORY]),
            Cli::Mail(M::Records(R::Show(_)))
        ));
        assert!(matches!(
            parses(&["mail", "check", DIRECTORY]),
            Cli::Mail(M::Check(_))
        ));
        // At least one record, and DKIM as NAME=VALUE.
        refused(&["mail", "records", "set", DIRECTORY]);
        refused(&[
            "mail",
            "records",
            "set",
            DIRECTORY,
            "--dkim-cname",
            "no-value",
        ]);
        refused(&["mail", "check", "panit.dev"]);
    }

    #[test]
    fn secrets_are_never_accepted_as_argv() {
        for args in [
            // No flag takes a secret value...
            &[
                "receiver",
                "create",
                DIRECTORY,
                "--worker-url",
                "https://w.test",
                "--token",
                "t",
            ][..],
            &[
                "receiver",
                "create",
                DIRECTORY,
                "--worker-url",
                "https://w.test",
                "--token-stdin",
                "t",
            ],
            &[
                "receiver",
                "create",
                DIRECTORY,
                "--worker-url",
                "https://w.test",
                "--token-stdin=t",
            ],
            &["receiver", "rotate-token", DIRECTORY, "--token", "t"],
            &["receiver", "rotate-token", DIRECTORY, "t"],
            &["sender", "set", DIRECTORY, "resend", "--api-key", "re_key"],
            &[
                "sender",
                "set",
                DIRECTORY,
                "resend",
                "--api-key-stdin",
                "re_key",
            ],
            &["sender", "set", DIRECTORY, "resend", "re_key"],
            &[
                "sender",
                "set",
                DIRECTORY,
                "ses",
                "--region",
                "r",
                "--access-key-id",
                "k",
                "--secret",
                "s",
            ],
            &[
                "sender",
                "set",
                DIRECTORY,
                "ses",
                "--region",
                "r",
                "--access-key-id",
                "k",
                "--secret-access-key",
                "s",
            ],
            &[
                "sender",
                "set",
                DIRECTORY,
                "ses",
                "--region",
                "r",
                "--access-key-id",
                "k",
                "--secret-stdin",
                "s",
            ],
            // ...and the stdin flags are required where a secret is needed.
            &["sender", "set", DIRECTORY, "resend"],
            &[
                "sender",
                "set",
                DIRECTORY,
                "ses",
                "--region",
                "r",
                "--access-key-id",
                "k",
            ],
        ] {
            refused(args);
        }
    }

    #[test]
    fn secrets_are_read_as_one_trimmed_line() {
        assert_eq!(
            context::read_secret(&mut "  token\n".as_bytes(), "token").unwrap(),
            "token"
        );
        assert!(context::read_secret(&mut "".as_bytes(), "token").is_err());
        assert!(context::read_secret(&mut " \n".as_bytes(), "token").is_err());
        assert!(context::read_secret(&mut "one\ntwo\n".as_bytes(), "token").is_err());
    }
}
