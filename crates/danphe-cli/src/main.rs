mod audio_io;
mod config;
mod conversation;
mod playback;
mod runtime;
mod selftest;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use crossbeam_channel::{bounded, unbounded};
use tracing_subscriber::EnvFilter;

use crate::audio_io::{AudioEngine, SharedEchoCanceller};
use crate::config::RunConfig;
use crate::conversation::{ConversationConfig, ConversationEngine};
use crate::runtime::Runtime;

#[derive(Debug, Parser)]
#[command(name = "danphe", version, about = "Full-duplex voice front-desk agent")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the always-on voice agent.
    Run {
        /// Path to the TOML configuration file.
        #[arg(short, long, default_value = "config/default.toml")]
        config: PathBuf,
        /// Use deterministic mock providers instead of network adapters.
        #[arg(long)]
        mock: bool,
        /// Disable the built-in AEC, for example when an external canceller is active.
        #[arg(long)]
        no_aec: bool,
        /// Enable barge-in even when the config disables it.
        #[arg(long)]
        barge_in: bool,
    },
    /// List audio devices known to the platform.
    Devices,
    /// Run hardware-free full-duplex checks.
    Selftest,
}

fn main() -> Result<()> {
    init_tracing();
    let cli = Cli::parse();
    match cli.command {
        Command::Run {
            config,
            mock,
            no_aec,
            barge_in,
        } => run_agent(config, mock, no_aec, barge_in),
        Command::Devices => list_audio_devices(),
        Command::Selftest => selftest::run().map_err(anyhow::Error::msg),
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}

fn run_agent(config_path: PathBuf, mock: bool, no_aec: bool, barge_in: bool) -> Result<()> {
    let mut config = RunConfig::load(&config_path)
        .with_context(|| format!("loading config {}", config_path.display()))?;
    if no_aec {
        config.full_duplex.echo_cancellation_enabled = false;
    }
    if barge_in {
        config.full_duplex.barge_in_enabled = true;
    }
    let providers = config
        .build_providers_with_mock(mock)
        .context("building providers")?;
    let conversation_config = ConversationConfig {
        system_prompt: config.agent.system_prompt.clone(),
        temperature: config.agent.temperature,
        max_tokens: config.agent.max_tokens,
        max_history_messages: config.agent.max_history_messages,
    };
    let engine = ConversationEngine::new(providers, conversation_config);

    let aec = SharedEchoCanceller::new(
        config.full_duplex.echo_cancellation_enabled,
        config.full_duplex.echo_filter_ms,
        config.full_duplex.echo_delay_ms,
        config.audio.sample_rate,
    );
    let (mic_tx, mic_rx) = unbounded();
    let (turn_tx, turn_rx) = unbounded();
    let (shutdown_tx, shutdown_rx) = bounded(1);
    ctrlc::set_handler(move || {
        let _ = shutdown_tx.try_send(());
    })
    .context("installing Ctrl-C handler")?;

    let (audio, playback, playback_rx) =
        AudioEngine::start(&config.audio, aec, mic_tx).context("starting audio engine")?;

    tracing::info!(
        agent = %config.agent.name,
        mock,
        input_rate = audio.input_rate,
        output_rate = audio.output_rate,
        "Danphe Voice ready; press Ctrl-C to stop"
    );

    let runtime = Runtime::new(&config, engine, playback, turn_tx);
    runtime.run(mic_rx, turn_rx, playback_rx, shutdown_rx);
    drop(audio);
    tracing::info!("Danphe Voice stopped");
    Ok(())
}

fn list_audio_devices() -> Result<()> {
    let devices = audio_io::list_devices().context("enumerating audio devices")?;
    if devices.is_empty() {
        println!("no audio devices found");
        return Ok(());
    }
    for device in devices {
        let directions = match (device.input, device.output) {
            (true, true) => "in/out",
            (true, false) => "input",
            (false, true) => "output",
            (false, false) => "none",
        };
        let mut defaults = Vec::new();
        if device.default_input {
            defaults.push("default input");
        }
        if device.default_output {
            defaults.push("default output");
        }
        let default = if defaults.is_empty() {
            String::new()
        } else {
            format!(" ({})", defaults.join(", "))
        };
        println!("{:<40} {:<8}{}", device.name, directions, default);
    }
    Ok(())
}
