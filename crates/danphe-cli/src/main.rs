use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "danphe", version, about = "Full-duplex voice front-desk agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the deterministic full-duplex simulation.
    Selftest,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Selftest => {
            println!("selftest placeholder: pipeline lands in M4");
        }
    }
    Ok(())
}
