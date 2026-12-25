use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "shop")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Task {
        #[command(subcommand)]
        action: TaskAction,
    },
    #[command(name = "sync", visible_alias = "s")]
    SyncAll(SyncArgs),
}

#[derive(Subcommand)]
enum TaskAction {
    CancelNow { id: u32 },
}

#[derive(Args)]
struct SyncArgs {
    #[arg(short, long)]
    force: bool,
}

fn main() {
    match Cli::parse().command {
        Commands::Task { action } => match action {
            TaskAction::CancelNow { id } => cancel(id),
        },
        Commands::SyncAll(args) => sync(args),
    }
}

fn cancel(id: u32) {}
fn sync(args: SyncArgs) {}
