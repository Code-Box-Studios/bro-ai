use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "bro", about = "Offline voice assistant daemon")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the voice assistant daemon
    Run {
        /// Feed a WAV file instead of the microphone
        #[arg(long)]
        input_wav: Option<PathBuf>,
    },
    /// Execute a single text command
    Do {
        /// Command text
        text: String,
        /// Suppress spoken output
        #[arg(long)]
        quiet: bool,
    },
    /// Set up bro or an integration
    Setup {
        /// Integration to set up
        #[arg(value_enum)]
        target: Option<SetupTarget>,
    },
}

#[derive(Clone, clap::ValueEnum)]
enum SetupTarget {
    Spotify,
}

fn main() {
    let _cli = Cli::parse();
    eprintln!("not implemented yet");
    std::process::exit(1);
}
