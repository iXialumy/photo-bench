use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use photo_bench::config::{AppConfig, AppPaths};
use photo_bench::profile::QualityProfile;
use photo_bench::tools::{ToolSource, detect_tools, install_missing, missing_tools};
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "photo-bench",
    version,
    about = "Benchmark image codecs and safely convert photo collections"
)]
struct Cli {
    /// Input image collection for the guided workflow
    input: Option<PathBuf>,
    /// Output directory for the guided workflow
    output: Option<PathBuf>,
    /// Choose the best codec automatically instead of asking interactively
    #[arg(long)]
    auto: bool,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect or install external tools
    Tools {
        #[command(subcommand)]
        action: ToolsAction,
    },
    /// Inspect or initialize persistent configuration
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Inspect quality profiles
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
}

#[derive(Subcommand)]
enum ToolsAction {
    /// Show detected, missing, and versioned tools
    Status,
    /// Install missing tools into the user-local managed cache
    Install {
        /// Do not ask for confirmation
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Show the effective configuration
    Show,
    /// Create the default configuration and profile files
    Init,
}

#[derive(Subcommand)]
enum ProfileAction {
    /// List available quality profiles
    List,
    /// Print the default quality profile
    Default,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let paths = AppPaths::discover()?;
    match cli.command {
        Some(Commands::Tools { action }) => run_tools(&paths, action),
        Some(Commands::Config { action }) => run_config(&paths, action),
        Some(Commands::Profile { action }) => run_profile(&paths, action),
        None => guided_placeholder(cli.input, cli.output, cli.auto),
    }
}

fn run_tools(paths: &AppPaths, action: ToolsAction) -> Result<()> {
    match action {
        ToolsAction::Status => {
            for tool in detect_tools(paths) {
                let source = match tool.source {
                    ToolSource::System => "system",
                    ToolSource::Managed => "managed",
                    ToolSource::Missing => "missing",
                };
                let version = tool.version.unwrap_or_else(|| "-".to_string());
                let path = tool
                    .path
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string());
                println!("{:<16} {:<8} {:<32} {}", tool.name, source, version, path);
            }
        }
        ToolsAction::Install { yes } => {
            let statuses = detect_tools(paths);
            let missing = missing_tools(&statuses);
            if missing.is_empty() {
                println!("all required tools are available");
                return Ok(());
            }
            println!("missing tools: {}", missing.join(", "));
            if !yes {
                print!(
                    "install missing tools into {}? [y/N] ",
                    paths.tool_cache.display()
                );
                io::stdout().flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    bail!("installation cancelled");
                }
            }
            let installed = install_missing(paths, &statuses)?;
            println!("installed: {}", installed.join(", "));
        }
    }
    Ok(())
}

fn run_config(paths: &AppPaths, action: ConfigAction) -> Result<()> {
    match action {
        ConfigAction::Show => {
            let config = AppConfig::load(paths)?;
            println!("{}", toml::to_string_pretty(&config)?);
        }
        ConfigAction::Init => {
            AppConfig::write_default(paths)?;
            let profile = paths.profiles_dir.join("default.kdl");
            if !profile.exists() {
                std::fs::write(profile, QualityProfile::default_text())?;
            }
            println!("initialized {}", paths.config_file.display());
        }
    }
    Ok(())
}

fn run_profile(paths: &AppPaths, action: ProfileAction) -> Result<()> {
    match action {
        ProfileAction::List => {
            if !paths.profiles_dir.is_dir() {
                println!("no profiles directory; run `photo-bench config init`");
                return Ok(());
            }
            for entry in std::fs::read_dir(&paths.profiles_dir)? {
                let entry = entry?;
                if entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "kdl")
                {
                    println!("{}", entry.path().display());
                }
            }
        }
        ProfileAction::Default => print!("{}", QualityProfile::default_text()),
    }
    Ok(())
}

fn guided_placeholder(input: Option<PathBuf>, output: Option<PathBuf>, auto: bool) -> Result<()> {
    match (input, output) {
        (Some(input), Some(output)) => bail!(
            "guided workflow implementation is in progress for {} -> {} (auto={})",
            input.display(),
            output.display(),
            auto
        ),
        _ => bail!("usage: photo-bench <input> <output> or photo-bench <command>; see --help"),
    }
}
