//! `herald-api receiver ...`: a directory's one inbound receiver.
use clap::{Args, Subcommand};
use serde_json::json;
use uuid::Uuid;

use super::context;
use crate::units::{TokenSource, Units};

#[derive(Debug, Subcommand)]
pub enum ReceiverCommand {
    /// Create the directory's receiver. Prints a generated token once; the
    /// worker must hold the same token.
    Create(CreateArgs),
    /// List receivers, with computed liveness and undelivered mail.
    List(ListArgs),
    /// Replace the receiver's token. Give the worker the new token next.
    RotateToken(RotateArgs),
    /// Point the receiver at another worker, keeping its token. Refused while
    /// the current worker stages mail.
    SetWorkerUrl(SetWorkerUrlArgs),
    /// Let the receiver accept and deliver mail again.
    Enable(DirectoryArg),
    /// Refuse inbound mail (the worker stages it) and hold accepted mail.
    Disable(DirectoryArg),
    /// Delete the receiver. Refused while it holds undelivered or staged mail.
    Delete(DeleteArgs),
}

#[derive(Debug, Args)]
pub struct DirectoryArg {
    /// The Pyratite directory that owns the receiver.
    pub directory_id: Uuid,
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    /// The Pyratite directory; its verified domain is read from Pyratite.
    pub directory_id: Uuid,
    /// The worker's base URL, where Herald drains staged mail.
    #[arg(long)]
    pub worker_url: String,
    /// Display name. Defaults to "<domain> receiver".
    #[arg(long)]
    pub name: Option<String>,
    /// Read an existing token from stdin instead of generating one, e.g. to
    /// keep a deployed worker's current token.
    #[arg(long)]
    pub token_stdin: bool,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Only this directory's receiver.
    #[arg(long)]
    pub directory: Option<Uuid>,
}

#[derive(Debug, Args)]
pub struct RotateArgs {
    pub directory_id: Uuid,
    /// Read the new token from stdin instead of generating one.
    #[arg(long)]
    pub token_stdin: bool,
}

#[derive(Debug, Args)]
pub struct SetWorkerUrlArgs {
    pub directory_id: Uuid,
    /// The new worker's base URL. The worker must hold the receiver's token.
    pub worker_url: String,
    /// Change even when the current worker's staging cannot be read. Mail it
    /// still stages is then not recovered unless the receiver is pointed back.
    #[arg(long)]
    pub allow_unreachable_worker: bool,
}

#[derive(Debug, Args)]
pub struct DeleteArgs {
    pub directory_id: Uuid,
    /// Delete even when the worker's staging cannot be read. Mail it still
    /// stages is then not recovered unless a receiver with the same worker
    /// and token is created again.
    #[arg(long)]
    pub allow_unreachable_worker: bool,
}

fn token_source(from_stdin: bool, stdin: &mut dyn std::io::Read) -> anyhow::Result<TokenSource> {
    Ok(if from_stdin {
        TokenSource::Existing(context::read_secret(stdin, "receiver token")?)
    } else {
        TokenSource::Generate
    })
}

fn print_with_token(
    receiver: crate::units::ReceiverView,
    token: Option<String>,
) -> anyhow::Result<()> {
    if token.is_some() {
        eprintln!("The token is shown only now. Store it as the worker's HERALD_RECEIVER_TOKEN.");
    }
    context::print_json(&json!({ "receiver": receiver, "token": token }))
}

pub async fn run(command: ReceiverCommand, stdin: &mut dyn std::io::Read) -> anyhow::Result<()> {
    // Read secrets before connecting anywhere.
    let token = match &command {
        ReceiverCommand::Create(args) => Some(token_source(args.token_stdin, stdin)?),
        ReceiverCommand::RotateToken(args) => Some(token_source(args.token_stdin, stdin)?),
        _ => None,
    };
    let units = context::units().await?;
    execute(&units, command, token).await
}

async fn execute(
    units: &Units,
    command: ReceiverCommand,
    token: Option<TokenSource>,
) -> anyhow::Result<()> {
    match command {
        ReceiverCommand::Create(args) => {
            let (receiver, token) = units
                .create_receiver(
                    args.directory_id,
                    &args.worker_url,
                    args.name.as_deref(),
                    token.unwrap_or(TokenSource::Generate),
                )
                .await?;
            print_with_token(receiver, token)
        }
        ReceiverCommand::List(args) => {
            context::print_json(&units.list_receivers(args.directory).await?)
        }
        ReceiverCommand::RotateToken(args) => {
            let (receiver, token) = units
                .rotate_receiver_token(args.directory_id, token.unwrap_or(TokenSource::Generate))
                .await?;
            print_with_token(receiver, token)
        }
        ReceiverCommand::SetWorkerUrl(args) => context::print_json(
            &units
                .set_receiver_worker_url(
                    args.directory_id,
                    &args.worker_url,
                    args.allow_unreachable_worker,
                )
                .await?,
        ),
        ReceiverCommand::Enable(args) => {
            context::print_json(&units.set_receiver_enabled(args.directory_id, true).await?)
        }
        ReceiverCommand::Disable(args) => {
            context::print_json(&units.set_receiver_enabled(args.directory_id, false).await?)
        }
        ReceiverCommand::Delete(args) => context::print_json(&json!({
            "deleted": units
                .delete_receiver(args.directory_id, args.allow_unreachable_worker)
                .await?
        })),
    }
}
