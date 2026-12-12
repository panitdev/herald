//! `herald-api mail ...`: the directory domain's mail records and checks.
use clap::{Args, Subcommand};

use super::context;
use crate::mail_domains::SystemDns;
use crate::units::{DkimRecord, RecordsInput};

#[derive(Debug, Subcommand)]
pub enum MailCommand {
    /// The expected DNS records of the directory's domain.
    #[command(subcommand)]
    Records(RecordsCommand),
    /// Read the directory's domain from Pyratite, check its mail DNS now, and
    /// report what decides whether its receiver and sender are live.
    Check(DirectoryArg),
}

#[derive(Debug, Subcommand)]
pub enum RecordsCommand {
    /// Replace the whole record set, then check it. MX, SPF and DMARC names
    /// follow from the domain; DKIM names are given in full.
    Set(SetArgs),
    /// Show the records and their last check.
    Show(DirectoryArg),
}

#[derive(Debug, Args)]
pub struct DirectoryArg {
    /// The Pyratite directory; its verified domain is read from Pyratite.
    pub directory_id: uuid::Uuid,
}

#[derive(Debug, Args)]
#[command(group(
    clap::ArgGroup::new("records")
        .required(true)
        .multiple(true)
        .args(["mx", "spf", "dkim_cname", "dkim_txt", "dmarc"])
))]
pub struct SetArgs {
    pub directory_id: uuid::Uuid,
    /// MX value, e.g. "10 inbound.example.net." Repeatable. Diagnostic only.
    #[arg(long)]
    pub mx: Vec<String>,
    /// The SPF TXT value at the domain, e.g. "v=spf1 include:example.net -all".
    #[arg(long)]
    pub spf: Option<String>,
    /// A DKIM CNAME as NAME=TARGET, e.g. sel._domainkey.example.com=sel.dkim.example.net. Repeatable.
    #[arg(long, value_parser = parse_pair)]
    pub dkim_cname: Vec<(String, String)>,
    /// A DKIM or provider identity TXT as NAME=VALUE, e.g.
    /// _amazonses.example.com=token. Repeatable.
    #[arg(long, value_parser = parse_pair)]
    pub dkim_txt: Vec<(String, String)>,
    /// The DMARC TXT value at _dmarc.<domain>, e.g. "v=DMARC1; p=reject".
    #[arg(long)]
    pub dmarc: Option<String>,
}

/// NAME=VALUE, split at the first `=` (DNS names contain none; values may).
fn parse_pair(input: &str) -> Result<(String, String), String> {
    match input.split_once('=') {
        Some((name, value)) if !name.trim().is_empty() && !value.trim().is_empty() => {
            Ok((name.trim().to_owned(), value.trim().to_owned()))
        }
        _ => Err("expected NAME=VALUE".into()),
    }
}

impl SetArgs {
    fn records(self) -> RecordsInput {
        let dkim = |record_type: &str, (name, value): (String, String)| DkimRecord {
            name,
            record_type: record_type.into(),
            value,
        };
        RecordsInput {
            mx: self.mx,
            spf: self.spf,
            dkim: self
                .dkim_cname
                .into_iter()
                .map(|pair| dkim("CNAME", pair))
                .chain(self.dkim_txt.into_iter().map(|pair| dkim("TXT", pair)))
                .collect(),
            dmarc: self.dmarc,
        }
    }
}

pub async fn run(command: MailCommand) -> anyhow::Result<()> {
    let units = context::units().await?;
    match command {
        MailCommand::Records(RecordsCommand::Set(args)) => {
            let directory_id = args.directory_id;
            let status = units
                .set_records(directory_id, args.records(), &SystemDns::new())
                .await?;
            context::print_json(&status)
        }
        MailCommand::Records(RecordsCommand::Show(args)) => {
            context::print_json(&units.show_records(args.directory_id).await?)
        }
        MailCommand::Check(args) => context::print_json(
            &units
                .check_mail(args.directory_id, &SystemDns::new())
                .await?,
        ),
    }
}
