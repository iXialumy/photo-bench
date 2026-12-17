use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use photo_bench::benchmark::{AggregateEvaluation, BenchmarkOutcome, run_benchmark};
use photo_bench::config::{AppConfig, AppPaths};
use photo_bench::conversion::{ConversionOptions, convert_collection, write_report_files};
use photo_bench::db::BenchmarkDatabase;
use photo_bench::input::{InputInventory, scan_collection_with_progress};
use photo_bench::pipeline::ToolPaths;
use photo_bench::profile::{QualityProfile, validate_profile_name};
use photo_bench::profile_editor::{ProfilePickOutcome, edit_profile, pick_profile};
use photo_bench::progress::{Progress, ProgressLevel};
use photo_bench::tools::{ToolSource, detect_tools, install_missing, missing_tools};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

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
    /// Acceptable codecs for the guided workflow, comma-separated
    #[arg(long, value_delimiter = ',')]
    codecs: Vec<String>,
    /// Quality profile for the guided workflow
    #[arg(long)]
    profile: Option<String>,
    /// Copy unsupported files in the guided workflow
    #[arg(long)]
    copy_unsupported: bool,
    /// Fail conversion on required-metadata loss
    #[arg(long)]
    strict_metadata: bool,
    /// Remove GPS metadata from converted outputs
    #[arg(long)]
    remove_gps: bool,
    /// Progress detail level
    #[arg(long, global = true, value_enum, default_value_t)]
    progress: ProgressLevel,
    /// Hide all progress output
    #[arg(long, global = true)]
    quiet: bool,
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
    /// Scan an input collection and summarize supported files
    Scan { input: PathBuf },
    /// Run codec benchmarking and print the recommendation
    Benchmark {
        input: PathBuf,
        /// Working directory for references, state, and measurements
        workdir: PathBuf,
        #[arg(long)]
        profile: Option<String>,
        /// Acceptable codecs, comma-separated
        #[arg(long, value_delimiter = ',')]
        codecs: Vec<String>,
    },
    /// Convert a collection using a benchmark winner or explicit codec settings
    Convert {
        input: PathBuf,
        output: PathBuf,
        /// Benchmark workdir containing benchmark-summary.json
        #[arg(long)]
        benchmark: Option<PathBuf>,
        /// Codec when no benchmark summary is used
        #[arg(long)]
        codec: Option<String>,
        /// Codec settings as a JSON object when no benchmark summary is used
        #[arg(long)]
        settings: Option<String>,
        #[arg(long)]
        profile: Option<String>,
        /// Copy unsupported files instead of skipping and reporting them
        #[arg(long)]
        copy_unsupported: bool,
        /// Permit conversion with a different encoder version than the benchmark
        #[arg(long)]
        allow_tool_version_drift: bool,
        /// Fail conversion on required-metadata loss
        #[arg(long)]
        strict_metadata: bool,
        /// Remove GPS metadata from converted outputs
        #[arg(long)]
        remove_gps: bool,
    },
    /// Inspect, edit, or delete quality profiles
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
    /// Create or edit a quality profile interactively
    Edit {
        /// Profile name (omit to pick interactively)
        name: Option<String>,
    },
    /// Delete a saved quality profile
    Delete {
        /// Profile name to delete
        name: String,
    },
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
    let progress = &Progress::new(cli.progress, cli.quiet);
    match cli.command {
        Some(Commands::Tools { action }) => run_tools(&paths, action, progress),
        Some(Commands::Config { action }) => run_config(&paths, action),
        Some(Commands::Scan { input }) => run_scan(&input, progress),
        Some(Commands::Benchmark {
            input,
            workdir,
            profile,
            codecs,
        }) => {
            let outcome = execute_benchmark(
                &paths,
                &input,
                &workdir,
                profile.as_deref(),
                codecs,
                None,
                progress,
            )?;
            print_benchmark_outcome(&outcome);
            Ok(())
        }
        Some(Commands::Convert {
            input,
            output,
            benchmark,
            codec,
            settings,
            profile,
            copy_unsupported,
            allow_tool_version_drift,
            strict_metadata,
            remove_gps,
        }) => run_convert_command(
            &paths,
            &input,
            &output,
            benchmark,
            codec,
            settings,
            profile.as_deref(),
            copy_unsupported,
            allow_tool_version_drift,
            strict_metadata,
            remove_gps,
            progress,
        ),
        Some(Commands::Profile { action }) => run_profile(&paths, action),
        None => guided_workflow(
            &paths,
            cli.input,
            cli.output,
            cli.auto,
            cli.codecs,
            cli.profile.as_deref(),
            cli.copy_unsupported,
            cli.strict_metadata,
            cli.remove_gps,
            progress,
        ),
    }
}

fn run_tools(paths: &AppPaths, action: ToolsAction, progress: &Progress) -> Result<()> {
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
            let installed = install_missing(paths, &statuses, progress)?;
            println!("installed: {}", installed.join(", "));
        }
    }
    Ok(())
}

fn run_config(paths: &AppPaths, action: ConfigAction) -> Result<()> {
    match action {
        ConfigAction::Show => println!("{}", toml::to_string_pretty(&AppConfig::load(paths)?)?),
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
        ProfileAction::Edit { name } => {
            if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                bail!("`photo-bench profile edit` requires an interactive terminal (TTY)");
            }
            let (target, create_only) = match name {
                Some(name) => {
                    validate_profile_name(&name)?;
                    (name, false)
                }
                None => {
                    let profiles = QualityProfile::list_profile_names(&paths.profiles_dir)?;
                    let default_name = AppConfig::load(paths)?.general.default_profile;
                    match map_tui_result(
                        pick_profile(&profiles, &default_name, false),
                        "profile selection cancelled",
                    )? {
                        ProfilePickOutcome::Edit(selected) | ProfilePickOutcome::Use(selected) => {
                            (selected, false)
                        }
                        ProfilePickOutcome::Create(selected) => (selected, true),
                        ProfilePickOutcome::Cancel => return Ok(()),
                    }
                }
            };
            let (initial, target_path) = load_or_init_profile(paths, &target, create_only)?;
            let outcome = map_tui_result(
                edit_profile(initial, &paths.profiles_dir, target_path),
                "profile editor cancelled",
            )?;
            if let Some(saved_path) = outcome.saved_path {
                println!("saved profile: {}", saved_path.display());
            }
        }
        ProfileAction::Delete { name } => {
            validate_profile_name(&name)?;
            let config = AppConfig::load(paths)?;
            let target_path = paths.profiles_dir.join(format!("{name}.kdl"));
            if (config.general.default_profile == name && name != "default")
                || Path::new(&config.general.default_profile) == target_path
            {
                bail!(
                    "cannot delete `{name}` because it is configured as `default_profile` in {}",
                    paths.config_file.display()
                );
            }
            let deleted = QualityProfile::delete_profile(&paths.profiles_dir, &name)?;
            println!("deleted profile: {}", deleted.display());
        }
    }
    Ok(())
}

fn load_or_init_profile(
    paths: &AppPaths,
    name: &str,
    create_only: bool,
) -> Result<(QualityProfile, Option<PathBuf>)> {
    if create_only {
        validate_profile_name(name)?;
        return Ok((QualityProfile::default_named(name), None));
    }

    let existing_path = if !name.contains(['/', '\\'])
        && !name.contains("..")
        && paths.profiles_dir.join(format!("{name}.kdl")).is_file()
    {
        Some(paths.profiles_dir.join(format!("{name}.kdl")))
    } else if (name.contains('/') || name.contains('\\') || name.ends_with(".kdl"))
        && Path::new(name).is_file()
    {
        Some(PathBuf::from(name))
    } else {
        None
    };

    if let Some(path) = existing_path {
        let mut profile = QualityProfile::load(&path)?;
        if validate_profile_name(name).is_ok() {
            profile.name = name.to_string();
        }
        Ok((profile, Some(path)))
    } else {
        validate_profile_name(name)?;
        Ok((QualityProfile::default_named(name), None))
    }
}

fn map_tui_result<T>(result: io::Result<T>, cancel_message: &str) -> Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => bail!("{cancel_message}"),
        Err(error) => Err(error.into()),
    }
}

fn run_scan(input: &Path, progress: &Progress) -> Result<()> {
    let inventory = scan_collection_with_progress(input, &[], progress)?;
    print_scan_summary(&inventory);
    Ok(())
}

fn print_scan_summary(inventory: &InputInventory) {
    println!("supported images: {}", inventory.images.len());
    println!("sidecars: {}", inventory.sidecars.len());
    println!("unsupported files: {}", inventory.unsupported.len());
    for (chroma, count) in photo_bench::input::source_chroma_summary(&inventory.images) {
        println!("source chroma {chroma}: {count}");
    }
}

fn load_profile(paths: &AppPaths, profile_name: &str) -> Result<QualityProfile> {
    let saved_path = paths.profiles_dir.join(format!("{profile_name}.kdl"));
    let profile_path = if saved_path.is_file() {
        saved_path
    } else if Path::new(profile_name).is_file() {
        PathBuf::from(profile_name)
    } else {
        saved_path
    };
    if profile_path.is_file() {
        QualityProfile::load(&profile_path)
    } else if profile_name == "default" {
        QualityProfile::parse(QualityProfile::default_text())
    } else {
        bail!("quality profile {} not found", profile_path.display());
    }
}

fn tool_versions_json(
    statuses: &[photo_bench::tools::ToolStatus],
    required_tools: &std::collections::BTreeSet<&str>,
) -> Result<String> {
    let versions: std::collections::BTreeMap<_, _> = statuses
        .iter()
        .filter(|status| required_tools.contains(status.name.as_str()))
        .map(|status| {
            (
                status.name.clone(),
                status.version.clone().unwrap_or_default(),
            )
        })
        .collect();
    Ok(serde_json::to_string(&versions)?)
}

fn execute_benchmark(
    paths: &AppPaths,
    input: &Path,
    workdir: &Path,
    profile_name: Option<&str>,
    codecs: Vec<String>,
    pre_scanned: Option<InputInventory>,
    progress: &Progress,
) -> Result<BenchmarkOutcome> {
    let mut config = AppConfig::load(paths)?;
    if !codecs.is_empty() {
        config.codecs.allowlist = codecs;
    }
    let profile_name = profile_name.unwrap_or(&config.general.default_profile);
    let profile = load_profile(paths, profile_name)?;
    let input = input.canonicalize()?;
    fs::create_dir_all(workdir)?;
    let workdir = &workdir.canonicalize()?;
    let inventory = match pre_scanned {
        Some(inventory) => inventory,
        None => scan_collection_with_progress(&input, std::slice::from_ref(workdir), progress)?,
    };
    let required_tools =
        benchmark_required_tools(&input, &config.codecs.allowlist, &inventory, &profile)?;
    let statuses = checked_tool_statuses(paths, &required_tools)?;
    let tools = ToolPaths::from_statuses(&statuses);
    let tool_versions_json = tool_versions_json(&statuses, &required_tools)?;
    let private_dir = workdir.join(".photo-bench-private");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        if let Err(error) = builder.create(&private_dir)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(&private_dir)?;
    let private_metadata = fs::symlink_metadata(&private_dir)?;
    if private_metadata.file_type().is_symlink() || !private_metadata.is_dir() {
        bail!(
            "benchmark private directory is not a real directory: {}",
            private_dir.display()
        );
    }
    let database_path = private_dir.join("photo-bench.sqlite3");
    if fs::symlink_metadata(&database_path)
        .ok()
        .is_some_and(|metadata| metadata.file_type().is_symlink())
    {
        bail!(
            "benchmark database path is a symlink: {}",
            database_path.display()
        );
    }
    let database = BenchmarkDatabase::open(&database_path)?;
    let cached = database.load_reusable_measurements(&input, workdir, &tool_versions_json)?;
    let run_id = database.insert_run(
        &input,
        workdir,
        &profile.name,
        &serde_json::to_string(&profile)?,
        &tool_versions_json,
    )?;
    let database = std::sync::Mutex::new(database);
    let persistence_errors = std::sync::Mutex::new(Vec::new());
    let sink = |measurement: &photo_bench::benchmark::VariantMeasurement| {
        let result = database
            .lock()
            .expect("benchmark database mutex poisoned")
            .insert_measurements(run_id, std::slice::from_ref(measurement));
        if let Err(error) = result {
            persistence_errors
                .lock()
                .expect("persistence error mutex poisoned")
                .push(error.to_string());
        }
    };
    let outcome = run_benchmark(
        &input,
        workdir,
        inventory,
        &config,
        &profile,
        &tools,
        &cached,
        Some(&sink),
        progress,
    )?;
    let persistence_errors = persistence_errors
        .into_inner()
        .expect("persistence error mutex poisoned");
    if !persistence_errors.is_empty() {
        bail!(
            "benchmark measurement persistence failed: {}",
            persistence_errors.join("; ")
        );
    }
    write_benchmark_summary(workdir, &outcome, &statuses)?;
    Ok(outcome)
}

fn write_benchmark_summary(
    workdir: &Path,
    outcome: &BenchmarkOutcome,
    statuses: &[photo_bench::tools::ToolStatus],
) -> Result<()> {
    std::fs::create_dir_all(workdir)?;
    let summary_json = serde_json::to_string_pretty(&serde_json::json!({
        "winner": outcome.winner,
        "validation_evaluations": outcome.validation_evaluations,
        "screening_evaluations": outcome.screening_evaluations,
        "exhaustive": outcome.exhaustive,
        "tool_versions": statuses.iter().filter_map(|status| {
            status.version.clone().map(|version| (status.name.clone(), version))
        }).collect::<std::collections::BTreeMap<_, _>>(),
    }))?;
    photo_bench::conversion::write_file_atomically(
        &workdir.join("benchmark-summary.json"),
        summary_json.as_bytes(),
    )?;
    let mut csv = String::from(
        "codec,fidelity,settings,average_output_size,average_encode_ms,ssim_mean,ssim_p05,butteraugli_max,passes\n",
    );
    for evaluation in &outcome.validation_evaluations {
        csv.push_str(&format!(
            "{},{},\"{}\",{:.0},{:.0},{:.3},{:.3},{:.4},{}\n",
            evaluation.codec,
            evaluation.fidelity,
            serde_json::to_string(&evaluation.settings)?.replace('"', "\"\""),
            evaluation.average_output_size,
            evaluation.average_encode_ms,
            evaluation.ssimulacra2_mean,
            evaluation.ssimulacra2_p05,
            evaluation.butteraugli_max,
            evaluation.passes
        ));
    }
    photo_bench::conversion::write_file_atomically(
        &workdir.join("benchmark-report.csv"),
        csv.as_bytes(),
    )?;
    let rows = outcome
        .validation_evaluations
        .iter()
        .map(|evaluation| {
            format!(
                "<tr><td>{}</td><td>{}</td><td><code>{}</code></td><td>{:.0}</td><td>{:.0}</td><td>{:.2}</td><td>{:.2}</td><td>{:.3}</td><td>{}</td></tr>",
                evaluation.codec,
                evaluation.fidelity,
                photo_bench::conversion::html_escape(
                    &serde_json::to_string(&evaluation.settings).unwrap_or_default(),
                ),
                evaluation.average_output_size,
                evaluation.average_encode_ms,
                evaluation.ssimulacra2_mean,
                evaluation.ssimulacra2_p05,
                evaluation.butteraugli_max,
                evaluation.passes
            )
        })
        .collect::<String>();
    photo_bench::conversion::write_file_atomically(
        &workdir.join("benchmark-report.html"),
        format!(
            "<!doctype html><meta charset=utf-8><title>photo-bench benchmark report</title><h1>photo-bench benchmark report</h1><table border=1><tr><th>codec</th><th>fidelity</th><th>settings</th><th>avg bytes</th><th>avg encode ms</th><th>ssim mean</th><th>ssim p05</th><th>butter max</th><th>pass</th></tr>{rows}</table>"
        )
        .as_bytes(),
    )?;
    Ok(())
}

fn print_benchmark_outcome(outcome: &BenchmarkOutcome) {
    println!("measurements: {}", outcome.measurements.len());
    println!("exhaustive: {}", outcome.exhaustive);
    println!(
        "codec      fidelity       size/avg   enc-ms/avg  ssim-mean  ssim-p05  butter-max  pass"
    );
    for evaluation in &outcome.validation_evaluations {
        println!(
            "{:<10} {:<13} {:>10.0} {:>11.0} {:>10.2} {:>9.2} {:>11.3}  {}",
            evaluation.codec,
            evaluation.fidelity,
            evaluation.average_output_size,
            evaluation.average_encode_ms,
            evaluation.ssimulacra2_mean,
            evaluation.ssimulacra2_p05,
            evaluation.butteraugli_max,
            evaluation.passes
        );
    }
    match &outcome.winner {
        Some(winner) => println!(
            "winner: {} {} size={:.0} settings={}",
            winner.codec,
            winner.fidelity,
            winner.average_output_size,
            serde_json::to_string(&winner.settings).unwrap_or_default()
        ),
        None => println!("winner: none (no configuration passed validation)"),
    }
}

fn checked_tool_statuses(
    paths: &AppPaths,
    required_tools: &std::collections::BTreeSet<&str>,
) -> Result<Vec<photo_bench::tools::ToolStatus>> {
    let statuses = detect_tools(paths);
    let missing: Vec<_> = missing_tools(&statuses)
        .into_iter()
        .filter(|tool| required_tools.contains(tool.as_str()))
        .collect();
    if !missing.is_empty() {
        bail!(
            "missing tools: {}; run `photo-bench tools install`",
            missing.join(", ")
        );
    }
    Ok(statuses)
}

fn checked_tools(
    paths: &AppPaths,
    required_tools: &std::collections::BTreeSet<&str>,
) -> Result<ToolPaths> {
    Ok(ToolPaths::from_statuses(&checked_tool_statuses(
        paths,
        required_tools,
    )?))
}

fn benchmark_required_tools(
    input: &Path,
    codecs: &[String],
    inventory: &photo_bench::input::InputInventory,
    profile: &photo_bench::profile::QualityProfile,
) -> Result<std::collections::BTreeSet<&'static str>> {
    let mut required = std::collections::BTreeSet::from(["ssimulacra2", "butteraugli_main"]);
    for codec in codecs {
        let codec = codec.parse::<photo_bench::codec::CodecKind>()?;
        if !codec_has_benchmark_seed(codec, inventory, profile) {
            continue;
        }
        required.insert(encoder_tool_name(codec));
        required.insert(decoder_tool_name(codec));
    }
    if input_has_avif(input) {
        required.insert("avifdec");
    }
    Ok(required)
}

fn codec_has_benchmark_seed(
    codec: photo_bench::codec::CodecKind,
    inventory: &photo_bench::input::InputInventory,
    profile: &photo_bench::profile::QualityProfile,
) -> bool {
    let seeds = photo_bench::benchmark::input_eligible_seeds(
        photo_bench::codec::default_encoder_seeds(),
        inventory,
        profile,
    );
    seeds.iter().any(|seed| seed.codec == codec)
}

fn conversion_required_tools(
    input: &Path,
    codec: photo_bench::codec::CodecKind,
) -> std::collections::BTreeSet<&'static str> {
    let mut required = std::collections::BTreeSet::from([
        encoder_tool_name(codec),
        decoder_tool_name(codec),
        "exiftool",
    ]);
    if codec == photo_bench::codec::CodecKind::Jxl {
        required.insert("jxlinfo");
    }
    if input_has_avif(input) {
        required.insert("avifdec");
    }
    required
}

fn input_has_avif(input: &Path) -> bool {
    walkdir::WalkDir::new(input)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .any(|entry| {
            entry.file_type().is_file()
                && entry
                    .path()
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("avif"))
                && !photo_bench::input::avif_is_animated(entry.path())
        })
}

fn decoder_tool_name(codec: photo_bench::codec::CodecKind) -> &'static str {
    match codec {
        photo_bench::codec::CodecKind::Jxl => "djxl",
        photo_bench::codec::CodecKind::Avif => "avifdec",
        photo_bench::codec::CodecKind::WebP => "dwebp",
        photo_bench::codec::CodecKind::MozJpeg => "djpeg",
    }
}

fn explicit_winner(codec: Option<String>, settings: Option<String>) -> Result<AggregateEvaluation> {
    let codec: photo_bench::codec::CodecKind = codec
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("pass --benchmark or --codec"))?
        .parse()?;
    let settings: std::collections::BTreeMap<String, serde_json::Value> =
        serde_json::from_str(settings.as_deref().unwrap_or("{}"))?;
    Ok(AggregateEvaluation {
        codec,
        fidelity: photo_bench::codec::FidelityClass::FullChroma,
        settings,
        approximation: false,
        image_count: 0,
        error_count: 0,
        average_output_size: 0.0,
        total_output_size: 0,
        average_encode_ms: 0.0,
        ssimulacra2_mean: 0.0,
        ssimulacra2_p05: 0.0,
        butteraugli_max: 0.0,
        butteraugli_pnorm_mean: 0.0,
        weighted_score: None,
        passes: true,
    })
}

fn winner_from_benchmark(
    path: &Path,
    paths: &AppPaths,
    allow_tool_version_drift: bool,
) -> Result<AggregateEvaluation> {
    let summary: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(
        path.join("benchmark-summary.json"),
    )?)?;
    let winner: AggregateEvaluation = serde_json::from_value(
        summary
            .get("winner")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("benchmark summary has no winner"))?,
    )?;
    if !allow_tool_version_drift {
        let encoder = encoder_tool_name(winner.codec);
        if let Some(benchmarked) = summary
            .get("tool_versions")
            .and_then(|versions| versions.get(encoder))
            .and_then(|version| version.as_str())
        {
            let current = detect_tools(paths)
                .into_iter()
                .find(|status| status.name == encoder)
                .and_then(|status| status.version);
            if current.as_deref() != Some(benchmarked) {
                bail!(
                    "encoder version drift for {encoder}: benchmarked `{benchmarked}`, current `{}`; pass --allow-tool-version-drift to override",
                    current.unwrap_or_else(|| "unknown".to_string())
                );
            }
        }
    }
    Ok(winner)
}

fn encoder_tool_name(codec: photo_bench::codec::CodecKind) -> &'static str {
    match codec {
        photo_bench::codec::CodecKind::Jxl => "cjxl",
        photo_bench::codec::CodecKind::Avif => "avifenc",
        photo_bench::codec::CodecKind::WebP => "cwebp",
        photo_bench::codec::CodecKind::MozJpeg => "cjpeg",
    }
}

#[allow(clippy::too_many_arguments)]
fn convert_with_winner(
    paths: &AppPaths,
    input: &Path,
    output: &Path,
    winner: &AggregateEvaluation,
    profile_name: Option<&str>,
    copy_unsupported: bool,
    strict_metadata: bool,
    remove_gps: bool,
    excluded_roots: &[PathBuf],
    progress: &Progress,
) -> Result<()> {
    let config = AppConfig::load(paths)?;
    let profile_name = profile_name.unwrap_or(&config.general.default_profile);
    let profile = load_profile(paths, profile_name)?;
    let encoder = encoder_tool_name(winner.codec);
    let required_tools = conversion_required_tools(input, winner.codec);
    let tools = checked_tools(paths, &required_tools)?;
    let encoder_version = detect_tools(paths)
        .into_iter()
        .find(|status| status.name == encoder)
        .and_then(|status| status.version)
        .unwrap_or_default();
    let report = convert_collection(
        input,
        output,
        winner,
        &profile,
        &tools,
        ConversionOptions {
            copy_unsupported: copy_unsupported || config.general.copy_unsupported,
            strict_metadata: strict_metadata || config.general.strict_metadata,
            remove_gps: remove_gps || config.general.remove_gps,
        },
        &encoder_version,
        excluded_roots,
        progress,
    )?;
    let report_dir = output.join("photo-bench-report");
    write_report_files(&report, &report_dir)?;
    println!("files: {}", report.files.len());
    println!(
        "converted: {}",
        report
            .files
            .iter()
            .filter(|file| file.action == "converted")
            .count()
    );
    println!(
        "original-copy fallbacks: {}",
        report
            .files
            .iter()
            .filter(|file| file.action == "copied-original")
            .count()
    );
    println!("reports: {}", report_dir.display());
    if !report.source_hashes_stable {
        bail!("source file hashes changed during conversion");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_convert_command(
    paths: &AppPaths,
    input: &Path,
    output: &Path,
    benchmark: Option<PathBuf>,
    codec: Option<String>,
    settings: Option<String>,
    profile_name: Option<&str>,
    copy_unsupported: bool,
    allow_tool_version_drift: bool,
    strict_metadata: bool,
    remove_gps: bool,
    progress: &Progress,
) -> Result<()> {
    let excluded_roots: Vec<PathBuf> = benchmark
        .as_ref()
        .and_then(|path| path.canonicalize().ok())
        .into_iter()
        .collect();
    let winner = if let Some(benchmark) = benchmark {
        winner_from_benchmark(
            &benchmark,
            paths,
            allow_tool_version_drift || AppConfig::load(paths)?.general.allow_tool_version_drift,
        )?
    } else {
        explicit_winner(codec, settings)?
    };
    convert_with_winner(
        paths,
        input,
        output,
        &winner,
        profile_name,
        copy_unsupported,
        strict_metadata,
        remove_gps,
        &excluded_roots,
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn guided_workflow(
    paths: &AppPaths,
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    auto: bool,
    mut codecs: Vec<String>,
    profile: Option<&str>,
    copy_unsupported: bool,
    strict_metadata: bool,
    remove_gps: bool,
    progress: &Progress,
) -> Result<()> {
    let (Some(input), Some(output)) = (input, output) else {
        bail!("usage: photo-bench <input> <output> or photo-bench <command>; see --help");
    };
    fs::create_dir_all(&output)?;
    let input_canonical = input.canonicalize()?;
    let output_canonical = output.canonicalize()?;
    if input_canonical.starts_with(&output_canonical)
        || output_canonical.starts_with(&input_canonical)
    {
        bail!("input and output directories must not overlap");
    }
    let workdir = benchmark_workdir_for_output(&output);
    let excluded: Vec<PathBuf> = workdir.canonicalize().ok().into_iter().collect();
    let inventory = scan_collection_with_progress(&input_canonical, &excluded, progress)?;
    print_scan_summary(&inventory);
    let config = AppConfig::load(paths)?;
    if codecs.is_empty() {
        codecs = config.codecs.allowlist;
    }
    let selected_profile = if let Some(explicit) = profile {
        Some(explicit.to_string())
    } else if !auto {
        Some(choose_profile_interactively(
            paths,
            &config.general.default_profile,
        )?)
    } else {
        None
    };
    if !auto {
        print!("acceptable codecs [{}]: ", codecs.join(","));
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        let answer = answer.trim();
        if !answer.is_empty() {
            codecs = answer
                .split(',')
                .map(|codec| codec.trim().to_string())
                .collect();
        }
    }
    println!("benchmark workdir: {}", workdir.display());
    let outcome = execute_benchmark(
        paths,
        &input,
        &workdir,
        selected_profile.as_deref(),
        codecs,
        Some(inventory),
        progress,
    )?;
    print_benchmark_outcome(&outcome);
    let Some(automatic_winner) = outcome.winner.clone() else {
        bail!("no codec configuration passed validation");
    };
    let winner = if auto {
        automatic_winner
    } else {
        choose_interactively(&outcome, automatic_winner)?
    };
    println!(
        "selected: {} {} settings={}",
        winner.codec,
        winner.fidelity,
        serde_json::to_string(&winner.settings).unwrap_or_default()
    );
    convert_with_winner(
        paths,
        &input,
        &output,
        &winner,
        selected_profile.as_deref(),
        copy_unsupported,
        strict_metadata,
        remove_gps,
        &workdir.canonicalize().ok().into_iter().collect::<Vec<_>>(),
        progress,
    )
}

fn choose_profile_interactively(paths: &AppPaths, default_name: &str) -> Result<String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(default_name.to_string());
    }
    let mut profiles = QualityProfile::list_profile_names(&paths.profiles_dir)?;
    if !profiles.iter().any(|name| name == "default") {
        profiles.insert(0, "default".to_string());
    }
    let pick = map_tui_result(
        pick_profile(&profiles, default_name, true),
        "profile selection cancelled",
    )?;
    let is_create = matches!(pick, ProfilePickOutcome::Create(_));
    match pick {
        ProfilePickOutcome::Use(name) => Ok(resolve_picked_profile(paths, &name)),
        ProfilePickOutcome::Edit(name) | ProfilePickOutcome::Create(name) => {
            let (initial, target_path) = load_or_init_profile(paths, &name, is_create)?;
            let outcome = map_tui_result(
                edit_profile(initial, &paths.profiles_dir, target_path),
                "profile editor cancelled",
            )?;
            if let Some(saved_path) = outcome.saved_path {
                return Ok(saved_path.to_string_lossy().into_owned());
            }
            if !is_create {
                return Ok(resolve_picked_profile(paths, &name));
            }
            let final_name = outcome.profile.name;
            let file_exists = paths
                .profiles_dir
                .join(format!("{final_name}.kdl"))
                .is_file();
            if !file_exists && final_name != "default" {
                bail!("new quality profile `{final_name}` was not saved");
            }
            Ok(resolve_picked_profile(paths, &final_name))
        }
        ProfilePickOutcome::Cancel => bail!("profile selection cancelled"),
    }
}

fn resolve_picked_profile(paths: &AppPaths, name: &str) -> String {
    let saved = paths.profiles_dir.join(format!("{name}.kdl"));
    if saved.is_file() {
        saved.to_string_lossy().into_owned()
    } else {
        name.to_string()
    }
}

fn choose_interactively(
    outcome: &BenchmarkOutcome,
    automatic_winner: AggregateEvaluation,
) -> Result<AggregateEvaluation> {
    let passing: Vec<_> = outcome
        .validation_evaluations
        .iter()
        .filter(|evaluation| evaluation.passes)
        .collect();
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        let candidates: Vec<_> = passing
            .iter()
            .map(|evaluation| (*evaluation).clone())
            .collect();
        match photo_bench::ui::pick_candidate(&candidates) {
            Ok(Some(index)) => return Ok(candidates[index].clone()),
            Ok(None) => return Ok(automatic_winner),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                bail!("interactive selection cancelled")
            }
            Err(error) => return Err(error.into()),
        }
    }
    println!("passing candidates:");
    for (index, evaluation) in passing.iter().enumerate() {
        println!(
            "  {}. {} {} size={:.0} encode-ms={:.0} ssim-p05={:.2} butter-max={:.3}{}",
            index + 1,
            evaluation.codec,
            evaluation.fidelity,
            evaluation.average_output_size,
            evaluation.average_encode_ms,
            evaluation.ssimulacra2_p05,
            evaluation.butteraugli_max,
            if evaluation.approximation {
                " approximation"
            } else {
                ""
            }
        );
    }
    print!("choose candidate [automatic winner]: ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let answer = answer.trim();
    if answer.is_empty() {
        return Ok(automatic_winner);
    }
    let index: usize = answer
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid candidate number"))?;
    passing
        .get(index.saturating_sub(1))
        .filter(|_| index > 0)
        .map(|evaluation| (*evaluation).clone())
        .ok_or_else(|| anyhow::anyhow!("candidate number out of range"))
}

fn benchmark_workdir_for_output(output: &Path) -> PathBuf {
    let name = output
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "photo-bench-output".to_string());
    output
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("{name}.photo-bench"))
}
