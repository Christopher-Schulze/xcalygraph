use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "git")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
#[command(rename_all = "snake_case")]
enum Commands {
    Stash(StashArgs),
    HTTPServer,
    Sync(u32),
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Args)]
struct StashArgs {
    #[command(subcommand)]
    command: StashCommands,
}

#[derive(Subcommand)]
enum StashCommands {
    Push { message: String },
}

fn describe(command: &Commands) {
    match command {
        Commands::Sync(depth) => explain(*depth),
        _ => {}
    }
}

fn main() {
    match Cli::parse().command {
        Commands::Stash(stash) => match stash.command {
            StashCommands::Push { message } => push(message),
        },
        Commands::HTTPServer => serve(),
        Commands::Sync(depth) => sync(depth),
        Commands::External(_) => {}
    }
}

fn push(message: String) {}
fn serve() {}
fn sync(depth: u32) {}
fn explain(depth: u32) {}
