//! `herald-api sender ...`: a directory's one outbound sender.
use clap::{Args, Subcommand};
use serde_json::json;
use uuid::Uuid;

use super::context;
use crate::units::SenderConfig;

#[derive(Debug, Subcommand)]
pub enum SenderCommand {
    /// Create the directory's sender, or replace its provider and credentials
    /// (keeping its ID and enabled switch). The secret is read from stdin.
    Set(SetArgs),
    /// List senders, with computed liveness. Never shows credentials.
    List(ListArgs),
    /// Let the sender send again.
    Enable(DirectoryArg),
    /// Stop the directory from sending.
    Disable(DirectoryArg),
    /// Delete the sender; the directory cannot send until one is set again.
    Delete(DirectoryArg),
}

#[derive(Debug, Args)]
pub struct DirectoryArg {
    /// The Pyratite directory that owns the sender.
    pub directory_id: Uuid,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Only this directory's sender.
    #[arg(long)]
    pub directory: Option<Uuid>,
}

#[derive(Debug, Args)]
pub struct SetArgs {
    /// The Pyratite directory; its verified domain is read from Pyratite.
    pub directory_id: Uuid,
    /// Display name. Kept on replace when omitted.
    #[arg(long)]
    pub name: Option<String>,
    #[command(subcommand)]
    pub provider: ProviderArgs,
}

#[derive(Debug, Subcommand)]
pub enum ProviderArgs {
    /// Resend. The API key is read from stdin.
    Resend {
        /// Read the API key from stdin (required: secrets never come from argv).
        #[arg(long, required = true)]
        api_key_stdin: bool,
    },
    /// Amazon SES. The secret access key is read from stdin.
    Ses {
        /// AWS region, e.g. us-east-1.
        #[arg(long)]
        region: String,
        /// The access key ID (not secret).
        #[arg(long)]
        access_key_id: String,
        /// Read the secret access key from stdin (required).
        #[arg(long, required = true)]
        secret_stdin: bool,
    },
}

fn sender_config(
    provider: ProviderArgs,
    stdin: &mut dyn std::io::Read,
) -> anyhow::Result<SenderConfig> {
    Ok(match provider {
        ProviderArgs::Resend { .. } => SenderConfig::Resend {
            api_key: context::read_secret(stdin, "Resend API key")?,
        },
        ProviderArgs::Ses {
            region,
            access_key_id,
            ..
        } => SenderConfig::Ses {
            region,
            access_key_id,
            secret_access_key: context::read_secret(stdin, "SES secret access key")?,
        },
    })
}

pub async fn run(command: SenderCommand, stdin: &mut dyn std::io::Read) -> anyhow::Result<()> {
    match command {
        SenderCommand::Set(args) => {
            // Read the secret before connecting anywhere.
            let config = sender_config(args.provider, stdin)?;
            let units = context::units().await?;
            let (sender, created) = units
                .set_sender(args.directory_id, config, args.name.as_deref())
                .await?;
            context::print_json(&json!({ "sender": sender, "created": created }))
        }
        SenderCommand::List(args) => {
            let units = context::units().await?;
            context::print_json(&units.list_senders(args.directory).await?)
        }
        SenderCommand::Enable(args) => {
            let units = context::units().await?;
            context::print_json(&units.set_sender_enabled(args.directory_id, true).await?)
        }
        SenderCommand::Disable(args) => {
            let units = context::units().await?;
            context::print_json(&units.set_sender_enabled(args.directory_id, false).await?)
        }
        SenderCommand::Delete(args) => {
            let units = context::units().await?;
            context::print_json(
                &json!({ "deleted": units.delete_sender(args.directory_id).await? }),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_come_from_stdin() {
        let resend = sender_config(
            ProviderArgs::Resend {
                api_key_stdin: true,
            },
            &mut "re_key\n".as_bytes(),
        )
        .unwrap();
        assert!(matches!(resend, SenderConfig::Resend { api_key } if api_key == "re_key"));
        let ses = sender_config(
            ProviderArgs::Ses {
                region: "us-east-1".into(),
                access_key_id: "AKIA".into(),
                secret_stdin: true,
            },
            &mut "  secret \r\n".as_bytes(),
        )
        .unwrap();
        assert!(matches!(
            ses,
            SenderConfig::Ses { region, access_key_id, secret_access_key }
                if region == "us-east-1" && access_key_id == "AKIA" && secret_access_key == "secret"
        ));
        assert!(sender_config(
            ProviderArgs::Resend {
                api_key_stdin: true
            },
            &mut "".as_bytes()
        )
        .is_err());
    }
}
