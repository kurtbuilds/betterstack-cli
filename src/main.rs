mod alerts;
mod api;
mod logs;
mod output;
mod time;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

use api::{Api, Config};
use output::Out;

/// Search Better Stack logs and manage log alerts.
///
/// Reads the API token from ~/.config/betterstack.toml (`api_token = "..."`,
/// optional `source = "name-or-id"` and `team_id = "t123"`) or
/// BETTERSTACK_API_TOKEN.
#[derive(Parser)]
#[command(name = "betterstack", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Source name or id [default: config `source`, or the only source].
    #[arg(long, global = true, value_name = "NAME|ID")]
    source: Option<String>,
    /// Output format.
    #[arg(long, global = true, value_enum, default_value = "human")]
    format: Format,
    /// Same as --format jsonl.
    #[arg(long, global = true)]
    json: bool,
    /// Don't truncate long values; in log lines, also show journald fields.
    #[arg(long, global = true)]
    full: bool,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    Human,
    Jsonl,
}

#[derive(Subcommand)]
enum Command {
    /// Search logs. The window searched and the row count go to stderr.
    #[command(after_help = "\
Examples:
  betterstack logs -u api -l warn --since 7d
  betterstack logs timeout --around 2026-12-08T21:05 --window 2m
  betterstack logs -f status=500 -c message --per 1d --since 14d
  betterstack logs sql --since 3d 'SELECT ... FROM {{source}} WHERE ...'")]
    Logs(Box<logs::LogsCmd>),
    /// List alerts, or show, create, pause and resume one.
    #[command(visible_alias = "alerts")]
    Alert(alerts::AlertCmd),
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let config = Config::load()?;
    let api = Api::new(&config)?;
    let out = Out::new(cli.json || cli.format == Format::Jsonl, cli.full);
    let source = cli.source.as_deref().or(config.source.as_deref());
    match cli.command {
        Command::Logs(cmd) => logs::run(&api, source, &out, *cmd),
        Command::Alert(cmd) => alerts::run(&api, source, &out, cmd),
    }
}
