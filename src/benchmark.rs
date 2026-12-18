use crate::codec::{CodecKind, EncoderSeed, FidelityClass};
use crate::config::AppConfig;
use crate::input::{
    InputImage, InputInventory, decode_source_image, select_benchmark_images,
    write_decoded_canonical_png,
};
use crate::metrics::measure;
use crate::pipeline::{
    ToolPaths, decode_for_metric, encode_image, encoder_input_mode,
    prepare_intermediate_with_reference, source_has_orientation_transform,
};
use crate::profile::{MetricStat, QualityProfile, RequirementStrength};
use crate::progress::{Bar, Progress, format_duration};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const FALLBACK_TOTAL_MEMORY: u64 = 8 * GIB;
const LIVE_MEMORY_POLL_INTERVAL: Duration = Duration::from_millis(250);

const TOTAL_TEMPLATE: &str =
    "{spinner} {msg:<22} [{wide_bar}] {pos}/{len} encodes  {encode_rate}  eta {avg_eta}  {elapsed}";
const FIDELITY_TEMPLATE: &str =
    "  {prefix:<20} [{bar:24}] {pos}/{len}  {encode_rate}  eta {avg_eta}";
const REFERENCES_TEMPLATE: &str =
    "{spinner} {msg:<22} [{wide_bar}] {pos}/{len} images  eta {avg_eta}  {elapsed}";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VariantMeasurement {
    pub image_sha256: String,
    pub image_path: PathBuf,
    pub stage: Stage,
    pub codec: CodecKind,
    pub fidelity: FidelityClass,
    pub settings: BTreeMap<String, Value>,
    pub approximation: bool,
    pub encode_ms: u64,
    pub output_size: u64,
    pub ssimulacra2: f64,
    pub butteraugli_max: f64,
    pub butteraugli_pnorm: f64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Screening,
    Validation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AggregateEvaluation {
    pub codec: CodecKind,
    pub fidelity: FidelityClass,
    pub settings: BTreeMap<String, Value>,
    #[serde(default)]
    pub approximation: bool,
    pub image_count: usize,
    pub error_count: usize,
    pub average_output_size: f64,
    pub total_output_size: u64,
    pub average_encode_ms: f64,
    pub ssimulacra2_mean: f64,
    pub ssimulacra2_p05: f64,
    pub butteraugli_max: f64,
    pub butteraugli_pnorm_mean: f64,
    #[serde(default)]
    pub weighted_score: Option<f64>,
    pub passes: bool,
}

#[derive(Debug, Clone)]
pub struct BenchmarkOutcome {
    pub measurements: Vec<VariantMeasurement>,
    pub screening_evaluations: Vec<AggregateEvaluation>,
    pub validation_evaluations: Vec<AggregateEvaluation>,
    pub winner: Option<AggregateEvaluation>,
    pub exhaustive: bool,
}

pub type MeasurementSink<'a> = dyn Fn(&VariantMeasurement) + Send + Sync + 'a;

#[allow(clippy::too_many_arguments)]
pub fn run_benchmark(
    input_root: &Path,
    workdir: &Path,
    inventory: InputInventory,
    config: &AppConfig,
    profile: &QualityProfile,
    tools: &ToolPaths,
    cached: &[VariantMeasurement],
    sink: Option<&MeasurementSink<'_>>,
    progress: &Progress,
) -> Result<BenchmarkOutcome> {
    fs::create_dir_all(workdir)?;
    let input_root = input_root.canonicalize()?;
    let mut inventory = inventory;
    let workdir_canonical = workdir.canonicalize()?;
    if input_root.starts_with(&workdir_canonical) {
        bail!(
            "benchmark workdir {} must not contain the input directory {}",
            workdir_canonical.display(),
            input_root.display()
        );
    }
    inventory
        .images
        .retain(|image| !image.path.starts_with(&workdir_canonical));
    inventory
        .unsupported
        .retain(|file| !file.path.starts_with(&workdir_canonical));
    inventory
        .sidecars
        .retain(|file| !file.path.starts_with(&workdir_canonical));
    if inventory.images.is_empty() {
        bail!(
            "no supported input images found in {}",
            input_root.display()
        );
    }
    let PreparedSamples {
        screening,
        validation,
        exhaustive,
        references,
    } = select_and_prepare_references(
        &mut inventory.images,
        config.benchmark.exhaustive_threshold,
        config.benchmark.sampled_total,
        config.benchmark.screening_images,
        config.benchmark.validation_images,
        workdir,
        progress,
    )?;
    let mut seeds = crate::codec::default_encoder_seeds();
    filter_codecs(&mut seeds, &config.codecs.allowlist)?;
    let seeds = input_eligible_seeds(seeds, &inventory, profile);

    let total = progress.bar(0, TOTAL_TEMPLATE);
    let passes = PassProgress {
        progress,
        total: &total,
    };
    let memory_gate = MemoryGate::for_system();
    let variants_guard = RunScratchDir::new(&workdir_canonical)?;
    let variants_root = variants_guard.path();
    let screening_started = Instant::now();
    let mut measurements = evaluate_seeds(
        &seeds,
        &screening,
        Stage::Screening,
        "screening",
        &references,
        variants_root,
        tools,
        cached,
        sink,
        &memory_gate,
        &passes,
    )?;
    let mut screening_evaluations =
        evaluate_configurations(&measurements, Stage::Screening, profile);

    let refinement_seeds =
        choose_refinement_seeds(&screening_evaluations, config.benchmark.refinement_budget);
    if !refinement_seeds.is_empty() {
        let refined = evaluate_seeds(
            &refinement_seeds,
            &screening,
            Stage::Screening,
            "screening · refine 1",
            &references,
            variants_root,
            tools,
            cached,
            sink,
            &memory_gate,
            &passes,
        )?;
        measurements.extend(refined);
        screening_evaluations = evaluate_configurations(&measurements, Stage::Screening, profile);
    }
    progress.log(format!(
        "✓ screening  {} encodes  {}",
        measurements.len(),
        format_duration(screening_started.elapsed())
    ));

    let validation_started = Instant::now();
    let reused_screening = if exhaustive { measurements.len() } else { 0 };
    let mut validation_measurements = if exhaustive {
        measurements
            .iter()
            .map(|measurement| VariantMeasurement {
                image_sha256: measurement.image_sha256.clone(),
                image_path: measurement.image_path.clone(),
                stage: Stage::Validation,
                codec: measurement.codec,
                fidelity: measurement.fidelity,
                settings: measurement.settings.clone(),
                approximation: measurement.approximation,
                encode_ms: measurement.encode_ms,
                output_size: measurement.output_size,
                ssimulacra2: measurement.ssimulacra2,
                butteraugli_max: measurement.butteraugli_max,
                butteraugli_pnorm: measurement.butteraugli_pnorm,
                error: measurement.error.clone(),
            })
            .collect()
    } else {
        let validation_candidates = choose_validation_candidates(&screening_evaluations);
        evaluate_seeds(
            &validation_candidates,
            &validation,
            Stage::Validation,
            "validation",
            &references,
            variants_root,
            tools,
            cached,
            sink,
            &memory_gate,
            &passes,
        )?
    };
    let mut validation_evaluations =
        evaluate_configurations(&validation_measurements, Stage::Validation, profile);

    let mut remaining_refinements = config
        .benchmark
        .refinement_budget
        .saturating_sub(refinement_seeds.len());
    let mut validation_pass = 0;
    loop {
        let validation_refinements =
            choose_validation_refinements(&validation_evaluations, remaining_refinements);
        if validation_refinements.is_empty() {
            break;
        }
        remaining_refinements = remaining_refinements.saturating_sub(validation_refinements.len());
        validation_pass += 1;
        let refined = evaluate_seeds(
            &validation_refinements,
            &validation,
            Stage::Validation,
            &format!("validation · refine {validation_pass}"),
            &references,
            variants_root,
            tools,
            cached,
            sink,
            &memory_gate,
            &passes,
        )?;
        validation_measurements.extend(refined);
        validation_evaluations =
            evaluate_configurations(&validation_measurements, Stage::Validation, profile);
        if remaining_refinements == 0 {
            break;
        }
    }
    drop(variants_guard);
    total.finish_and_clear();
    progress.log(format!(
        "✓ validation  {} encodes{}  {}",
        validation_measurements.len(),
        if exhaustive {
            format!(" ({reused_screening} reused from screening)")
        } else {
            String::new()
        },
        format_duration(validation_started.elapsed())
    ));
    measurements.extend(validation_measurements);

    let winner = choose_winner(&validation_evaluations, config.selection.near_tie_percent);
    Ok(BenchmarkOutcome {
        measurements,
        screening_evaluations,
        validation_evaluations,
        winner,
        exhaustive,
    })
}

struct PreparedSamples {
    screening: Vec<InputImage>,
    validation: Vec<InputImage>,
    exhaustive: bool,
    references: HashMap<String, PathBuf>,
}

fn select_and_prepare_references(
    candidates: &mut Vec<InputImage>,
    exhaustive_threshold: usize,
    sampled_total: usize,
    screening_images: usize,
    validation_images: usize,
    workdir: &Path,
    progress: &Progress,
) -> Result<PreparedSamples> {
    let initial_len = candidates.len();
    let mut references = HashMap::new();
    loop {
        let (screening, validation, exhaustive) = select_benchmark_images(
            candidates,
            exhaustive_threshold,
            sampled_total,
            screening_images,
            validation_images,
        );
        if screening.is_empty() {
            if candidates.len() < initial_len {
                bail!("no decodable input images available for benchmarking");
            }
            bail!("no input images are large enough for SSIMULACRA2 (minimum 8x8)");
        }
        let undecodable_paths =
            prepare_references_into(&screening, &validation, workdir, progress, &mut references)?;
        if undecodable_paths.is_empty() {
            return Ok(PreparedSamples {
                screening,
                validation,
                exhaustive,
                references,
            });
        }
        candidates.retain(|image| !undecodable_paths.contains(&image.path));
    }
}

#[cfg(test)]
fn prepare_references(
    screening: &[InputImage],
    validation: &[InputImage],
    workdir: &Path,
    progress: &Progress,
) -> Result<HashMap<String, PathBuf>> {
    let mut references = HashMap::new();
    prepare_references_into(screening, validation, workdir, progress, &mut references)?;
    Ok(references)
}

fn prepare_references_into(
    screening: &[InputImage],
    validation: &[InputImage],
    workdir: &Path,
    progress: &Progress,
    references: &mut HashMap<String, PathBuf>,
) -> Result<std::collections::HashSet<PathBuf>> {
    let started = Instant::now();
    let pending: std::collections::HashSet<_> = screening
        .iter()
        .chain(validation.iter())
        .filter(|image| !references.contains_key(&image.sha256))
        .map(|image| &image.sha256)
        .collect();
    let bar = progress.bar(pending.len() as u64, REFERENCES_TEMPLATE);
    bar.set_message("references");
    let mut seen = std::collections::HashSet::new();
    let mut undecodable = std::collections::HashSet::new();
    let mut created = 0usize;
    for image in screening.iter().chain(validation.iter()) {
        if references.contains_key(&image.sha256) || !seen.insert(image.sha256.as_str()) {
            continue;
        }
        let current_sha256 = crate::input::hash_file(&image.path)
            .with_context(|| format!("hashing source image {}", image.path.display()))?;
        if current_sha256 != image.sha256 {
            bail!(
                "source image {} changed since scan; re-run benchmark",
                image.path.display()
            );
        }
        let output = workdir
            .join("references")
            .join(format!("{}.png", image.sha256));
        let (decoded, icc, _) = match decode_source_image(&image.path) {
            Ok(decoded) => decoded,
            Err(error) => {
                progress.log(format!(
                    "! skipping undecodable image {}: {error:#}",
                    image.relative_path.display()
                ));
                undecodable.insert(image.path.clone());
                bar.inc(1);
                continue;
            }
        };
        write_decoded_canonical_png(&decoded, icc, &output).with_context(|| {
            format!("creating canonical reference for {}", image.path.display())
        })?;
        references.insert(image.sha256.clone(), output);
        created += 1;
        bar.inc(1);
    }
    bar.finish_and_clear();
    if created > 0 {
        progress.log(format!(
            "✓ references  {} images  {}",
            references.len(),
            format_duration(started.elapsed())
        ));
    }
    Ok(undecodable)
}

fn filter_codecs(seeds: &mut Vec<EncoderSeed>, allowlist: &[String]) -> Result<()> {
    let codecs: Vec<CodecKind> = allowlist
        .iter()
        .map(|codec| codec.parse())
        .collect::<Result<_>>()?;
    seeds.retain(|seed| codecs.contains(&seed.codec));
    if seeds.is_empty() {
        bail!("codec allowlist does not contain any benchmarkable codec");
    }
    Ok(())
}

struct PassProgress<'a> {
    progress: &'a Progress,
    total: &'a Bar,
}

#[derive(Default)]
struct CodecPass {
    encodes: u64,
    cached: u64,
    remaining: u64,
    failed: u64,
    started: Option<Instant>,
    /// Encode count and cached count per fidelity class.
    fidelity: BTreeMap<FidelityClass, (u64, u64)>,
    bars: BTreeMap<FidelityClass, Bar>,
}

impl CodecPass {
    fn summary(&self, codec: CodecKind, pass: &str) -> String {
        let cached = if self.cached > 0 {
            format!(" ({} cached)", self.cached)
        } else {
            String::new()
        };
        let failed = if self.failed > 0 {
            format!("  {} failed", self.failed)
        } else {
            String::new()
        };
        let elapsed = self
            .started
            .map(|started| started.elapsed())
            .unwrap_or_default();
        format!(
            "✓ {:<8} {pass}  {} encodes{cached}{failed}  {}",
            codec.to_string(),
            self.encodes,
            format_duration(elapsed)
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_seeds(
    seeds: &[EncoderSeed],
    images: &[InputImage],
    stage: Stage,
    pass: &str,
    references: &HashMap<String, PathBuf>,
    variants_root: &Path,
    tools: &ToolPaths,
    cached: &[VariantMeasurement],
    sink: Option<&MeasurementSink<'_>>,
    memory_gate: &MemoryGate,
    passes: &PassProgress<'_>,
) -> Result<Vec<VariantMeasurement>> {
    let mut reused = Vec::new();
    let mut tasks = Vec::new();
    let mut codecs: BTreeMap<CodecKind, CodecPass> = BTreeMap::new();
    for seed in seeds {
        for image in images {
            let settings_json = serde_json::to_string(&seed.settings.values).unwrap_or_default();
            let codec = codecs.entry(seed.codec).or_default();
            let fidelity = codec.fidelity.entry(seed.fidelity).or_default();
            codec.encodes += 1;
            fidelity.0 += 1;
            if let Some(found) = cached.iter().find(|measurement| {
                measurement.stage == stage
                    && measurement.codec == seed.codec
                    && measurement.fidelity == seed.fidelity
                    && measurement.image_sha256 == image.sha256
                    && measurement.image_path == image.path
                    && serde_json::to_string(&measurement.settings).unwrap_or_default()
                        == settings_json
                    && measurement.error.is_none()
            }) {
                codec.cached += 1;
                fidelity.1 += 1;
                reused.push(found.clone());
            } else {
                codec.remaining += 1;
                tasks.push((seed.clone(), image.clone()));
            }
        }
    }
    let PassProgress { progress, total } = *passes;
    total.set_message(pass.to_string());
    total.inc_length((tasks.len() + reused.len()) as u64);
    total.skip(reused.len() as u64);
    for (codec, state) in &codecs {
        if state.remaining == 0 {
            progress.log(state.summary(*codec, pass));
        }
    }
    let codecs = Mutex::new(codecs);
    let mut measured: Vec<_> = tasks
        .par_iter()
        .map(|(seed, image)| {
            let _permit = memory_gate.acquire(estimate_task_memory(seed, image));
            {
                let mut codecs = codecs.lock().expect("codec progress mutex poisoned");
                let codec = codecs
                    .get_mut(&seed.codec)
                    .expect("codec has progress state");
                if codec.started.is_none() {
                    codec.started = Some(Instant::now());
                    for (fidelity, (encodes, cached)) in &codec.fidelity {
                        let bar = progress.detail_bar(*encodes, FIDELITY_TEMPLATE, total);
                        bar.set_prefix(format!("{} {fidelity}", seed.codec));
                        bar.skip(*cached);
                        codec.bars.insert(*fidelity, bar);
                    }
                }
            }
            let result = evaluate_one(seed, image, stage, references, variants_root, tools);
            if let Some(sink) = sink {
                sink(&result);
            }
            total.inc(1);
            let mut codecs = codecs.lock().expect("codec progress mutex poisoned");
            let codec = codecs
                .get_mut(&seed.codec)
                .expect("codec has progress state");
            codec.bars[&seed.fidelity].inc(1);
            codec.remaining -= 1;
            if result.error.is_some() {
                codec.failed += 1;
            }
            if codec.remaining == 0 {
                for bar in codec.bars.values() {
                    bar.finish_and_clear();
                }
                progress.log(codec.summary(seed.codec, pass));
            }
            result
        })
        .collect();
    measured.extend(reused);
    Ok(measured)
}

struct RunScratchDir(PathBuf);

impl RunScratchDir {
    fn new(workdir: &Path) -> Result<Self> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let private_root = workdir.join(".photo-bench-private");
        prune_stale_scratch_dirs(&private_root, |pid| {
            Path::new(&format!("/proc/{pid}")).exists()
        });
        let path = private_root.join(format!("variants-{}-{nanos}-{seq}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

fn prune_stale_scratch_dirs(private_root: &Path, is_pid_alive: impl Fn(u32) -> bool) {
    if !Path::new("/proc").is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(private_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix("variants-") else {
            continue;
        };
        let Some(pid_str) = rest.split('-').next() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if !is_pid_alive(pid) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

impl Drop for RunScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct MemoryGateState {
    in_flight: usize,
    reserved: u64,
}

/// Limits concurrent benchmark tasks by estimated peak memory and live OS availability.
struct MemoryGate {
    budget: u64,
    headroom: u64,
    available_memory: Box<dyn Fn() -> Option<u64> + Send + Sync>,
    state: Mutex<MemoryGateState>,
    changed: Condvar,
}

struct MemoryPermit<'a> {
    gate: &'a MemoryGate,
    bytes: u64,
}

impl MemoryGate {
    fn for_system() -> Self {
        let total = system_total_memory_bytes().unwrap_or(FALLBACK_TOTAL_MEMORY);
        Self::new(total, Box::new(system_available_memory_bytes))
    }

    fn new(total_bytes: u64, available_memory: Box<dyn Fn() -> Option<u64> + Send + Sync>) -> Self {
        let budget = (total_bytes * 70 / 100)
            .min(total_bytes.saturating_sub(2 * GIB))
            .max(512 * MIB);
        let headroom = (total_bytes * 15 / 100).clamp(GIB, 4 * GIB);
        Self {
            budget,
            headroom,
            available_memory,
            state: Mutex::new(MemoryGateState {
                in_flight: 0,
                reserved: 0,
            }),
            changed: Condvar::new(),
        }
    }

    fn acquire(&self, bytes: u64) -> MemoryPermit<'_> {
        let mut state = self.state.lock().expect("memory gate mutex poisoned");
        loop {
            // Always allow at least one task so huge images or low-RAM machines never deadlock.
            if state.in_flight == 0 {
                state.in_flight = 1;
                state.reserved = bytes;
                return MemoryPermit { gate: self, bytes };
            }
            let next_reserved = state.reserved.saturating_add(bytes);
            if next_reserved <= self.budget {
                let live_ok = (self.available_memory)().is_none_or(|available| {
                    available >= next_reserved.saturating_add(self.headroom)
                });
                if live_ok {
                    state.in_flight += 1;
                    state.reserved = next_reserved;
                    return MemoryPermit { gate: self, bytes };
                }
                let (next_state, _) = self
                    .changed
                    .wait_timeout(state, LIVE_MEMORY_POLL_INTERVAL)
                    .expect("memory gate mutex poisoned");
                state = next_state;
            } else {
                state = self
                    .changed
                    .wait(state)
                    .expect("memory gate mutex poisoned");
            }
        }
    }
}

impl Drop for MemoryPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().expect("memory gate mutex poisoned");
        state.in_flight = state.in_flight.saturating_sub(1);
        state.reserved = state.reserved.saturating_sub(self.bytes);
        self.gate.changed.notify_all();
    }
}

fn estimate_task_memory(seed: &EncoderSeed, image: &InputImage) -> u64 {
    let pixels = u64::from(image.width).saturating_mul(u64::from(image.height));
    if seed.settings.boolean("lossless_jpeg") == Some(true) {
        128 * MIB + pixels.saturating_mul(32)
    } else {
        // Peak across encode, decode, and libjxl butteraugli/ssimulacra2 float pyramids.
        256 * MIB + pixels.saturating_mul(240)
    }
}

fn parse_meminfo_bytes(content: &str, key: &str) -> Option<u64> {
    content.lines().find_map(|line| {
        let rest = line.strip_prefix(key)?;
        let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
        Some(kib.saturating_mul(1024))
    })
}

fn parse_cgroup_v2_path(proc_self_cgroup: &str) -> Option<&str> {
    proc_self_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
}

fn parse_cgroup_memory_stat_bytes(content: &str, key: &str) -> Option<u64> {
    content.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        if parts.next()? == key {
            parts.next()?.parse().ok()
        } else {
            None
        }
    })
}

fn cgroup_v2_limits_in_hierarchy(mount: &Path, relative_path: &str) -> Option<(u64, Option<u64>)> {
    let mut current_dir = mount.to_path_buf();
    let trimmed = relative_path.trim_start_matches('/');
    if !trimmed.is_empty() {
        current_dir.push(trimmed);
    }
    let mut min_max: Option<u64> = None;
    let mut min_available: Option<u64> = None;
    loop {
        if let Ok(max_text) = fs::read_to_string(current_dir.join("memory.max"))
            && let Ok(max) = max_text.trim().parse::<u64>()
        {
            min_max = Some(min_max.map_or(max, |prev| prev.min(max)));
            if let Ok(cur_text) = fs::read_to_string(current_dir.join("memory.current"))
                && let Ok(cur) = cur_text.trim().parse::<u64>()
            {
                let reclaimable = fs::read_to_string(current_dir.join("memory.stat"))
                    .ok()
                    .and_then(|stat| parse_cgroup_memory_stat_bytes(&stat, "inactive_file"))
                    .unwrap_or(0);
                let avail = max.saturating_sub(cur.saturating_sub(reclaimable));
                min_available = Some(min_available.map_or(avail, |prev| prev.min(avail)));
            }
        }
        if current_dir == mount {
            break;
        }
        if !current_dir.pop() || !current_dir.starts_with(mount) {
            break;
        }
    }
    min_max.map(|max| (max, min_available))
}

fn cgroup_v2_memory_limits() -> Option<(u64, Option<u64>)> {
    let proc_cgroup = fs::read_to_string("/proc/self/cgroup").ok();
    let rel = proc_cgroup
        .as_deref()
        .and_then(parse_cgroup_v2_path)
        .unwrap_or("/");
    cgroup_v2_limits_in_hierarchy(Path::new("/sys/fs/cgroup"), rel)
}

fn system_total_memory_bytes() -> Option<u64> {
    let host_total = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|content| parse_meminfo_bytes(&content, "MemTotal:"));
    let cgroup_total = cgroup_v2_memory_limits().map(|(max, _)| max);
    match (host_total, cgroup_total) {
        (Some(host), Some(cgroup)) => Some(host.min(cgroup)),
        (Some(host), None) => Some(host),
        (None, Some(cgroup)) => Some(cgroup),
        (None, None) => None,
    }
}

fn system_available_memory_bytes() -> Option<u64> {
    let host_available = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|content| parse_meminfo_bytes(&content, "MemAvailable:"));
    let cgroup_available = cgroup_v2_memory_limits().and_then(|(_, available)| available);
    match (host_available, cgroup_available) {
        (Some(host), Some(cgroup)) => Some(host.min(cgroup)),
        (Some(host), None) => Some(host),
        (None, Some(cgroup)) => Some(cgroup),
        (None, None) => None,
    }
}

fn evaluate_one(
    seed: &EncoderSeed,
    image: &InputImage,
    stage: Stage,
    references: &HashMap<String, PathBuf>,
    variants_root: &Path,
    tools: &ToolPaths,
) -> VariantMeasurement {
    let base = VariantMeasurement {
        image_sha256: image.sha256.clone(),
        image_path: image.path.clone(),
        stage,
        codec: seed.codec,
        fidelity: seed.fidelity,
        settings: seed.settings.values.clone(),
        approximation: seed.approximation,
        encode_ms: 0,
        output_size: 0,
        ssimulacra2: f64::NAN,
        butteraugli_max: f64::NAN,
        butteraugli_pnorm: f64::NAN,
        error: None,
    };
    match evaluate_one_inner(seed, image, stage, references, variants_root, tools) {
        Ok((encode_ms, output_size, metrics)) => VariantMeasurement {
            encode_ms,
            output_size,
            ssimulacra2: metrics.ssimulacra2,
            butteraugli_max: metrics.butteraugli_max,
            butteraugli_pnorm: metrics.butteraugli_pnorm,
            ..base
        },
        Err(error) => VariantMeasurement {
            error: Some(format!("{error:#}")),
            ..base
        },
    }
}

fn evaluate_one_inner(
    seed: &EncoderSeed,
    image: &InputImage,
    _stage: Stage,
    references: &HashMap<String, PathBuf>,
    variants_root: &Path,
    tools: &ToolPaths,
) -> Result<(u64, u64, crate::metrics::MetricValues)> {
    let variant_id = variant_id(seed, image);
    let variant_dir = variants_root.join(&variant_id);
    fs::create_dir_all(&variant_dir)?;
    let result = (|| {
        let mode = encoder_input_mode(seed.codec, &image.path);
        let reference = references.get(&image.sha256).map(PathBuf::as_path);
        let intermediate =
            prepare_intermediate_with_reference(&image.path, reference, mode, &variant_dir)?;
        let encoder_input = intermediate.as_deref().unwrap_or(&image.path);
        let extension = match seed.codec {
            CodecKind::Jxl => "jxl",
            CodecKind::Avif => "avif",
            CodecKind::WebP => "webp",
            CodecKind::MozJpeg => "jpg",
        };
        let encoded = variant_dir.join(format!("output.{extension}"));
        let encode_ms = encode_image(seed, encoder_input, &encoded, tools)?.as_millis() as u64;
        let metrics = if seed.settings.boolean("lossless_jpeg") == Some(true) {
            // Lossless JPEG transcoding preserves the JPEG reconstruction exactly. Decoder implementations
            // can differ by tiny rounding amounts, so pixel-metric comparisons would measure the decoder
            // rather than the transcode.
            crate::metrics::MetricValues {
                ssimulacra2: 100.0,
                butteraugli_max: 0.0,
                butteraugli_pnorm: 0.0,
            }
        } else {
            let decoded = variant_dir.join("decoded.png");
            let apply_orientation = mode == crate::pipeline::EncoderInputMode::Direct
                && matches!(seed.codec, CodecKind::WebP | CodecKind::MozJpeg)
                && source_has_orientation_transform(&image.path);
            decode_for_metric(
                seed.codec,
                &encoded,
                &decoded,
                apply_orientation,
                &image.path,
                tools,
            )?;
            let reference = references
                .get(&image.sha256)
                .ok_or_else(|| anyhow::anyhow!("missing canonical reference"))?;
            measure(reference, &decoded, tools)?
        };
        let output_size = fs::metadata(&encoded)?.len();
        Ok((encode_ms, output_size, metrics))
    })();
    // Temporary variants are deliberately removed after metric evaluation. The database/report
    // retains enough information to regenerate them.
    let _ = fs::remove_dir_all(&variant_dir);
    result
}

fn variant_id(seed: &EncoderSeed, image: &InputImage) -> String {
    let text = format!(
        "{}:{}:{}:{}:{}",
        seed.codec,
        seed.fidelity,
        serde_json::to_string(&seed.settings.values).unwrap_or_default(),
        image.sha256,
        image.relative_path.display()
    );
    let digest = sha2::Sha256::digest(text.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn evaluate_configurations(
    measurements: &[VariantMeasurement],
    stage: Stage,
    profile: &QualityProfile,
) -> Vec<AggregateEvaluation> {
    let mut groups: BTreeMap<(CodecKind, FidelityClass, String), Vec<&VariantMeasurement>> =
        BTreeMap::new();
    for measurement in measurements
        .iter()
        .filter(|measurement| measurement.stage == stage)
    {
        let key_text = serde_json::to_string(&measurement.settings).unwrap_or_default();
        groups
            .entry((measurement.codec, measurement.fidelity, key_text))
            .or_default()
            .push(measurement);
    }
    groups
        .into_iter()
        .map(|((codec, fidelity, _), group)| evaluate_group(codec, fidelity, &group, profile))
        .collect()
}

fn evaluate_group(
    codec: CodecKind,
    fidelity: FidelityClass,
    group: &[&VariantMeasurement],
    profile: &QualityProfile,
) -> AggregateEvaluation {
    let successful: Vec<_> = group
        .iter()
        .filter(|measurement| measurement.error.is_none())
        .copied()
        .collect();
    let ssim_values: Vec<_> = successful
        .iter()
        .map(|measurement| measurement.ssimulacra2)
        .collect();
    let butter_values: Vec<_> = successful
        .iter()
        .map(|measurement| measurement.butteraugli_max)
        .collect();
    let butter_pnorm_values: Vec<_> = successful
        .iter()
        .map(|measurement| measurement.butteraugli_pnorm)
        .collect();
    let mut outcomes = HashMap::new();
    for constraint in &profile.constraints {
        let values = match constraint.metric.as_str() {
            "ssimulacra2" => &ssim_values,
            "butteraugli" | "butteraugli_max" => &butter_values,
            "butteraugli_pnorm" => &butter_pnorm_values,
            _ => continue,
        };
        let Some(value) = statistic(values, &constraint.statistic) else {
            outcomes.insert(constraint.id.clone(), false);
            continue;
        };
        outcomes.insert(
            constraint.id.clone(),
            constraint.op.compare(value, constraint.value),
        );
    }
    let passes = fidelity_allowed(profile, codec, fidelity, &group[0].settings)
        && !successful.is_empty()
        && group.iter().all(|measurement| measurement.error.is_none())
        && profile.gate.evaluate(&outcomes).unwrap_or(false);
    let total_output_size: u64 = successful
        .iter()
        .map(|measurement| measurement.output_size)
        .sum();
    let encode_total: u64 = successful
        .iter()
        .map(|measurement| measurement.encode_ms)
        .sum();
    let ssimulacra2_mean = statistic(&ssim_values, &MetricStat::Mean).unwrap_or(f64::NAN);
    let ssimulacra2_p05 = statistic(&ssim_values, &MetricStat::Percentile(5)).unwrap_or(f64::NAN);
    let butteraugli_max = statistic(&butter_values, &MetricStat::Max).unwrap_or(f64::NAN);
    let butteraugli_pnorm_mean =
        statistic(&butter_pnorm_values, &MetricStat::Mean).unwrap_or(f64::NAN);
    let mut metric_values = BTreeMap::new();
    for weighted in &profile.weights {
        let values = match weighted.metric.as_str() {
            "ssimulacra2" => &ssim_values,
            "butteraugli" | "butteraugli_max" => &butter_values,
            "butteraugli_pnorm" => &butter_pnorm_values,
            _ => continue,
        };
        if let Some(value) = statistic(values, &weighted.statistic) {
            metric_values.insert((weighted.metric.clone(), weighted.statistic.clone()), value);
        }
    }
    let weighted_score = profile.weighted_score(&metric_values);
    AggregateEvaluation {
        codec,
        fidelity,
        settings: group[0].settings.clone(),
        approximation: group.iter().any(|measurement| measurement.approximation),
        image_count: successful.len(),
        error_count: group.len() - successful.len(),
        average_output_size: total_output_size as f64 / successful.len().max(1) as f64,
        total_output_size,
        average_encode_ms: encode_total as f64 / successful.len().max(1) as f64,
        ssimulacra2_mean,
        ssimulacra2_p05,
        butteraugli_max,
        butteraugli_pnorm_mean,
        weighted_score,
        passes,
    }
}

pub fn input_eligible_seeds(
    mut seeds: Vec<EncoderSeed>,
    inventory: &InputInventory,
    profile: &QualityProfile,
) -> Vec<EncoderSeed> {
    let full_chroma_required = profile.fidelity.iter().any(|requirement| {
        requirement.dimension == "chroma"
            && requirement.class == "full-chroma"
            && requirement.strength == RequirementStrength::Required
    });
    if !full_chroma_required
        && inventory
            .images
            .iter()
            .all(|image| image.chroma.as_deref() == Some("4:2:0"))
    {
        seeds.retain(|seed| seed.fidelity != FidelityClass::FullChroma);
    }
    if seeds.iter().any(|seed| seed.codec == CodecKind::Jxl)
        && inventory.images.iter().all(|image| {
            image
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    matches!(extension.to_ascii_lowercase().as_str(), "jpg" | "jpeg")
                })
        })
    {
        seeds.push(crate::codec::jpeg_xl_lossless_seed());
    }
    if inventory.images.iter().any(|image| image.has_alpha) {
        seeds.retain(|seed| seed.codec != CodecKind::MozJpeg);
    }
    if inventory
        .images
        .iter()
        .any(|image| image.width > 16_383 || image.height > 16_383)
    {
        seeds.retain(|seed| seed.codec != CodecKind::WebP);
    }
    seeds
        .retain(|seed| fidelity_allowed(profile, seed.codec, seed.fidelity, &seed.settings.values));
    seeds
}

fn fidelity_allowed(
    profile: &QualityProfile,
    codec: CodecKind,
    fidelity: FidelityClass,
    settings: &BTreeMap<String, serde_json::Value>,
) -> bool {
    profile
        .fidelity
        .iter()
        .filter(|requirement| requirement.strength == RequirementStrength::Required)
        .all(|requirement| match requirement.dimension.as_str() {
            "chroma" => matches!(
                (requirement.class.as_str(), fidelity),
                ("full-chroma", FidelityClass::FullChroma)
                    | ("quarter-chroma", FidelityClass::QuarterChroma)
                    | ("source-exact", FidelityClass::SourceExact)
            ),
            "bit_depth" | "bit-depth" | "bitdepth" => {
                let Some(required) = parse_bit_depth(&requirement.class) else {
                    return false;
                };
                seed_bit_depth(codec, settings) >= required
            }
            _ => false,
        })
}

fn parse_bit_depth(class: &str) -> Option<u32> {
    let digits: String = class
        .chars()
        .filter(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() || digits.len() == class.len() {
        class.parse().ok()
    } else {
        digits.parse().ok()
    }
}

fn seed_bit_depth(codec: CodecKind, settings: &BTreeMap<String, serde_json::Value>) -> u32 {
    match codec {
        CodecKind::Avif => settings
            .get("depth")
            .and_then(serde_json::Value::as_str)
            .and_then(|depth| depth.parse().ok())
            .unwrap_or(8),
        CodecKind::Jxl
            if settings
                .get("lossless_jpeg")
                .and_then(serde_json::Value::as_bool)
                == Some(true) =>
        {
            8
        }
        CodecKind::Jxl => settings
            .get("bit_depth")
            .and_then(serde_json::Value::as_u64)
            .and_then(|depth| u32::try_from(depth).ok())
            .unwrap_or(8),
        CodecKind::WebP | CodecKind::MozJpeg => 8,
    }
}

fn statistic(values: &[f64], statistic: &MetricStat) -> Option<f64> {
    let mut values: Vec<_> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    match statistic {
        MetricStat::Mean => Some(values.iter().sum::<f64>() / values.len() as f64),
        MetricStat::Median if values.len() % 2 == 1 => values.get(values.len() / 2).copied(),
        MetricStat::Median => {
            let upper = values.len() / 2;
            Some((values[upper - 1] + values[upper]) / 2.0)
        }
        MetricStat::Percentile(percent) => percentile(&values, *percent),
        MetricStat::Min => values.first().copied(),
        MetricStat::Max => values.last().copied(),
    }
}

fn percentile(values: &[f64], percent: u8) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let rank = ((f64::from(percent) / 100.0) * values.len() as f64).ceil() as usize;
    values.get(rank.saturating_sub(1)).copied()
}

fn choose_refinement_seeds(evaluations: &[AggregateEvaluation], budget: usize) -> Vec<EncoderSeed> {
    let mut seeds = Vec::new();
    for group in group_evaluations(evaluations) {
        if seeds.len() >= budget {
            break;
        }
        if let Some(seed) = refinement_seed_for_group(&group) {
            seeds.push(seed);
        }
    }
    seeds
}

fn choose_validation_candidates(evaluations: &[AggregateEvaluation]) -> Vec<EncoderSeed> {
    group_evaluations(evaluations)
        .into_iter()
        .filter_map(|group| {
            let passing: Vec<_> = group
                .iter()
                .filter(|evaluation| evaluation.passes)
                .collect();
            let selected = if passing.is_empty() {
                group.iter().max_by(|left, right| {
                    quality_goodness(left.codec, &left.settings)
                        .partial_cmp(&quality_goodness(right.codec, &right.settings))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            } else {
                passing
                    .iter()
                    .min_by(|left, right| {
                        left.average_output_size
                            .total_cmp(&right.average_output_size)
                    })
                    .copied()
            }?;
            Some(seed_from_evaluation(selected))
        })
        .collect()
}

fn choose_validation_refinements(
    evaluations: &[AggregateEvaluation],
    budget: usize,
) -> Vec<EncoderSeed> {
    let mut seeds = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for group in group_evaluations(evaluations) {
        if seeds.len() >= budget {
            break;
        }
        let passing: Vec<_> = group
            .iter()
            .filter(|evaluation| evaluation.passes)
            .collect();
        if !passing.is_empty() {
            continue;
        }
        let Some(best) = group.iter().max_by(|left, right| {
            quality_goodness(left.codec, &left.settings)
                .partial_cmp(&quality_goodness(right.codec, &right.settings))
                .unwrap_or(std::cmp::Ordering::Equal)
        }) else {
            continue;
        };
        if let Some(seed) = step_quality_up(seed_from_evaluation(best)) {
            let key = format!(
                "{}:{}:{}",
                seed.codec,
                seed.fidelity,
                serde_json::to_string(&seed.settings.values).unwrap_or_default()
            );
            if seen.insert(key) {
                seeds.push(seed);
            }
        }
    }
    seeds
}

fn group_evaluations(evaluations: &[AggregateEvaluation]) -> Vec<Vec<&AggregateEvaluation>> {
    let mut groups: BTreeMap<(CodecKind, FidelityClass), Vec<&AggregateEvaluation>> =
        BTreeMap::new();
    for evaluation in evaluations {
        groups
            .entry((evaluation.codec, evaluation.fidelity))
            .or_default()
            .push(evaluation);
    }
    groups.into_values().collect()
}

fn refinement_seed_for_group(group: &[&AggregateEvaluation]) -> Option<EncoderSeed> {
    let base_evaluation = if group.iter().any(|evaluation| evaluation.passes) {
        group
            .iter()
            .filter(|evaluation| evaluation.passes)
            .min_by(|left, right| {
                left.average_output_size
                    .total_cmp(&right.average_output_size)
            })?
    } else {
        group.iter().min_by(|left, right| {
            effort_axis_value(left.codec, &left.settings)
                .unwrap_or(0.0)
                .total_cmp(&effort_axis_value(right.codec, &right.settings).unwrap_or(0.0))
        })?
    };
    let mut seed = seed_from_evaluation(base_evaluation);
    quality_axis_value(seed.codec, &seed.settings.values)?;
    let passing: Vec<f64> = group
        .iter()
        .filter(|evaluation| evaluation.passes)
        .filter_map(|evaluation| quality_goodness(evaluation.codec, &evaluation.settings))
        .collect();
    let failing: Vec<f64> = group
        .iter()
        .filter(|evaluation| !evaluation.passes)
        .filter_map(|evaluation| quality_goodness(evaluation.codec, &evaluation.settings))
        .collect();
    let (lower_endpoint, upper_endpoint) = match seed.codec {
        CodecKind::Jxl => (-3.0, -0.1),
        _ => (50.0, 100.0),
    };
    let target = if passing.is_empty() {
        let best_failure = failing.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (best_failure + upper_endpoint) / 2.0
    } else if failing.is_empty() {
        let weakest_pass = passing.iter().copied().fold(f64::INFINITY, f64::min);
        (weakest_pass + lower_endpoint) / 2.0
    } else {
        let weakest_pass = passing.iter().copied().fold(f64::INFINITY, f64::min);
        let best_failure = failing.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if best_failure < weakest_pass {
            (best_failure + weakest_pass) / 2.0
        } else {
            let all: Vec<_> = passing.iter().chain(failing.iter()).copied().collect();
            let low = all.iter().copied().fold(f64::INFINITY, f64::min);
            let high = all.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            (low + high) / 2.0
        }
    };
    set_quality_goodness(seed.codec, &mut seed.settings.values, target);
    let key = serde_json::to_string(&seed.settings.values).unwrap_or_default();
    if group
        .iter()
        .any(|evaluation| serde_json::to_string(&evaluation.settings).unwrap_or_default() == key)
    {
        None
    } else {
        Some(seed)
    }
}

fn quality_goodness(codec: CodecKind, settings: &BTreeMap<String, Value>) -> Option<f64> {
    let axis = quality_axis_value(codec, settings)?;
    Some(match codec {
        CodecKind::Jxl => -axis,
        _ => axis,
    })
}

fn set_quality_goodness(codec: CodecKind, settings: &mut BTreeMap<String, Value>, goodness: f64) {
    match codec {
        CodecKind::Jxl => set_quality_axis(codec, settings, -goodness),
        _ => set_quality_axis(codec, settings, goodness),
    }
}

fn effort_axis_value(codec: CodecKind, settings: &BTreeMap<String, Value>) -> Option<f64> {
    let key = match codec {
        CodecKind::Jxl => "effort",
        CodecKind::Avif => {
            return settings
                .get("speed")
                .and_then(Value::as_f64)
                .map(|speed| -speed);
        }
        CodecKind::WebP => "method",
        CodecKind::MozJpeg => return Some(0.0),
    };
    settings.get(key).and_then(Value::as_f64)
}

fn seed_from_evaluation(evaluation: &AggregateEvaluation) -> EncoderSeed {
    EncoderSeed {
        codec: evaluation.codec,
        fidelity: evaluation.fidelity,
        settings: crate::codec::EncoderSettings {
            values: evaluation.settings.clone(),
        },
        approximation: false,
    }
}

fn quality_axis_value(codec: CodecKind, settings: &BTreeMap<String, Value>) -> Option<f64> {
    match codec {
        CodecKind::Jxl => settings.get("distance").and_then(Value::as_f64),
        _ => settings.get("quality").and_then(Value::as_f64),
    }
}

fn set_quality_axis(codec: CodecKind, settings: &mut BTreeMap<String, Value>, value: f64) {
    let key = match codec {
        CodecKind::Jxl => "distance",
        _ => "quality",
    };
    let value = if codec == CodecKind::Jxl || codec == CodecKind::WebP {
        Value::from((value * 100.0).round() / 100.0)
    } else {
        Value::from(value.round().clamp(0.0, 100.0) as i64)
    };
    settings.insert(key.to_string(), value);
}

fn step_quality_up(mut seed: EncoderSeed) -> Option<EncoderSeed> {
    let current = quality_axis_value(seed.codec, &seed.settings.values)?;
    let next = match seed.codec {
        CodecKind::Jxl => (current * 0.85).max(0.1),
        _ => (current + (100.0 - current) * 0.5).min(100.0),
    };
    if (next - current).abs() < 0.01 {
        return None;
    }
    set_quality_axis(seed.codec, &mut seed.settings.values, next);
    Some(seed)
}

fn choose_winner(
    evaluations: &[AggregateEvaluation],
    near_tie_percent: f64,
) -> Option<AggregateEvaluation> {
    let mut passing: Vec<_> = evaluations
        .iter()
        .filter(|evaluation| evaluation.passes)
        .collect();
    passing.sort_by(|left, right| {
        left.average_output_size
            .total_cmp(&right.average_output_size)
    });
    let best = passing.first()?;
    let threshold = best.average_output_size * (1.0 + near_tie_percent / 100.0);
    passing
        .iter()
        .filter(|evaluation| evaluation.average_output_size <= threshold)
        .min_by(|left, right| left.average_encode_ms.total_cmp(&right.average_encode_ms))
        .map(|evaluation| (*evaluation).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_uses_nearest_rank() {
        assert_eq!(
            statistic(&[1.0, 2.0, 3.0], &MetricStat::Percentile(50)),
            Some(2.0)
        );
        assert_eq!(statistic(&[1.0, 2.0, 3.0], &MetricStat::Max), Some(3.0));
        let values: Vec<_> = (1..=12).map(f64::from).collect();
        assert_eq!(statistic(&values, &MetricStat::Percentile(5)), Some(1.0));
    }

    #[test]
    fn median_averages_even_middle_values() {
        assert_eq!(statistic(&[1.0, 4.0], &MetricStat::Median), Some(2.5));
    }

    #[test]
    fn required_bit_depth_filters_codec_capabilities() {
        let profile = crate::profile::QualityProfile::parse(
            r##"profile "bits" {
  fidelity "bit_depth" class="10-bit" requirement="required"
}"##,
        )
        .unwrap();
        let avif = BTreeMap::from([("depth".into(), Value::from("10"))]);
        let webp = BTreeMap::new();
        assert!(fidelity_allowed(
            &profile,
            CodecKind::Avif,
            FidelityClass::FullChroma,
            &avif
        ));
        assert!(!fidelity_allowed(
            &profile,
            CodecKind::WebP,
            FidelityClass::QuarterChroma,
            &webp
        ));
    }

    #[test]
    fn quality_steps_respect_codec_direction() {
        let jxl = seed_from_evaluation(&AggregateEvaluation {
            codec: CodecKind::Jxl,
            fidelity: FidelityClass::FullChroma,
            settings: BTreeMap::from([("distance".into(), Value::from(1.0))]),
            approximation: false,
            image_count: 1,
            error_count: 0,
            average_output_size: 1.0,
            total_output_size: 1,
            average_encode_ms: 1.0,
            ssimulacra2_mean: 0.0,
            ssimulacra2_p05: 0.0,
            butteraugli_max: 0.0,
            butteraugli_pnorm_mean: 0.0,
            weighted_score: None,
            passes: false,
        });
        let up = step_quality_up(jxl).unwrap();
        assert!(quality_axis_value(up.codec, &up.settings.values).unwrap() < 1.0);
    }

    #[test]
    fn parses_proc_meminfo_values_in_bytes() {
        let sample = "MemTotal:       32864000 kB\nMemFree:         2000000 kB\nMemAvailable:   24576000 kB\n";
        assert_eq!(
            parse_meminfo_bytes(sample, "MemTotal:"),
            Some(32_864_000 * 1024)
        );
        assert_eq!(
            parse_meminfo_bytes(sample, "MemAvailable:"),
            Some(24_576_000 * 1024)
        );
        assert_eq!(parse_meminfo_bytes(sample, "Missing:"), None);
    }

    #[test]
    fn cgroup_v2_walks_nested_hierarchy_for_tightest_limit() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("user.slice").join("session.scope");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.path().join("memory.max"), "max\n").unwrap();
        fs::write(
            root.path().join("user.slice").join("memory.max"),
            format!("{}\n", 16 * GIB),
        )
        .unwrap();
        fs::write(
            root.path().join("user.slice").join("memory.current"),
            format!("{}\n", 6 * GIB),
        )
        .unwrap();
        fs::write(nested.join("memory.max"), format!("{}\n", 12 * GIB)).unwrap();
        fs::write(nested.join("memory.current"), format!("{}\n", 10 * GIB)).unwrap();
        fs::write(
            nested.join("memory.stat"),
            format!("anon {}\ninactive_file {}\n", 4 * GIB, 6 * GIB),
        )
        .unwrap();

        let rel = parse_cgroup_v2_path("0::/user.slice/session.scope\n").unwrap();
        assert_eq!(
            cgroup_v2_limits_in_hierarchy(root.path(), rel),
            Some((12 * GIB, Some(8 * GIB)))
        );
    }

    #[test]
    fn memory_gate_limits_concurrency_and_never_deadlocks_on_oversized_task() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 10 GiB total -> 7 GiB budget; 4 GiB tasks -> at most 1 in flight at a time.
        let gate = Arc::new(MemoryGate::new(10 * GIB, Box::new(|| Some(10 * GIB))));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let gate = Arc::clone(&gate);
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                scope.spawn(move || {
                    let _permit = gate.acquire(4 * GIB);
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(current, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(15));
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(max_active.load(Ordering::SeqCst), 1);

        // Even a task larger than total RAM runs when nothing else is in flight.
        let _oversized = gate.acquire(20 * GIB);
    }

    #[test]
    fn memory_gate_throttles_when_live_available_memory_is_low() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

        // 32 GiB total -> ~22.4 GiB budget, 4 GiB headroom.
        // Live available starts at 3 GiB (< task 2 GiB + 4 GiB headroom), so only 1 task can run.
        let live = Arc::new(AtomicU64::new(3 * GIB));
        let live_reader = Arc::clone(&live);
        let gate = Arc::new(MemoryGate::new(
            32 * GIB,
            Box::new(move || Some(live_reader.load(Ordering::SeqCst))),
        ));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..3 {
                let gate = Arc::clone(&gate);
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                scope.spawn(move || {
                    let _permit = gate.acquire(2 * GIB);
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(current, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(15));
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn memory_gate_does_not_double_book_available_memory() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 32 GiB total -> 22.4 GiB budget, 4 GiB headroom.
        // Static live available = 10 GiB (simulating tasks not yet allocated at startup).
        // With 3 GiB tasks, at most 2 fit (2 * 3 GiB + 4 GiB headroom = 10 GiB), not 4.
        let gate = Arc::new(MemoryGate::new(32 * GIB, Box::new(|| Some(10 * GIB))));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let gate = Arc::clone(&gate);
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                scope.spawn(move || {
                    let _permit = gate.acquire(3 * GIB);
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(current, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert!(max_active.load(Ordering::SeqCst) <= 2);
    }

    #[test]
    fn estimated_memory_scales_with_resolution_and_metric_usage() {
        let image = InputImage {
            path: PathBuf::new(),
            relative_path: PathBuf::new(),
            size_bytes: 1,
            width: 6000,
            height: 4000,
            sha256: "a".into(),
            stats: crate::input::VisualStats {
                brightness: 0.0,
                contrast: 0.0,
                edge_density: 0.0,
                colorfulness: 0.0,
                entropy: 0.0,
            },
            chroma: None,
            has_alpha: false,
        };
        let lossy = crate::codec::default_encoder_seeds()[0].clone();
        let lossless = crate::codec::jpeg_xl_lossless_seed();
        assert!(estimate_task_memory(&lossy, &image) > 5 * GIB);
        assert!(estimate_task_memory(&lossless, &image) < estimate_task_memory(&lossy, &image));
    }

    #[test]
    fn prepare_references_rejects_modified_source_image() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("photo.png");
        let workdir = directory.path().join("work");
        let file = fs::File::create(&source).unwrap();
        let mut encoder = png::Encoder::new(file, 8, 8);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[128; 8 * 8 * 3]).unwrap();
        drop(writer);

        let image = InputImage {
            path: source.clone(),
            relative_path: PathBuf::from("photo.png"),
            size_bytes: fs::metadata(&source).unwrap().len(),
            width: 8,
            height: 8,
            sha256: "stale-hash".into(),
            stats: crate::input::VisualStats {
                brightness: 0.0,
                contrast: 0.0,
                edge_density: 0.0,
                colorfulness: 0.0,
                entropy: 0.0,
            },
            chroma: None,
            has_alpha: false,
        };
        let error = prepare_references(&[image], &[], &workdir, &Progress::off()).unwrap_err();
        assert!(error.to_string().contains("changed since scan"));
    }

    #[test]
    fn prepare_references_skips_undecodable_header_valid_image() {
        let directory = tempfile::tempdir().unwrap();
        let valid_path = directory.path().join("valid.png");
        let damaged_path = directory.path().join("damaged.png");
        let workdir = directory.path().join("work");

        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            16,
            16,
            image::Rgb([80, 120, 160]),
        ))
        .save(&valid_path)
        .unwrap();
        let mut damaged_bytes = fs::read(&valid_path).unwrap();
        let idat_pos = damaged_bytes
            .windows(4)
            .position(|window| window == b"IDAT")
            .unwrap();
        // Corrupt the IDAT payload bytes so IHDR is valid but full pixel decode fails.
        for byte in &mut damaged_bytes[idat_pos + 4..] {
            *byte ^= 0xff;
        }
        fs::write(&damaged_path, damaged_bytes).unwrap();

        let mut inventory = crate::input::scan_collection(directory.path()).unwrap();
        assert_eq!(inventory.images.len(), 2);
        for image in &mut inventory.images {
            image.sha256 = crate::input::hash_file(&image.path).unwrap();
        }

        let references =
            prepare_references(&inventory.images, &[], &workdir, &Progress::off()).unwrap();
        assert_eq!(references.len(), 1);
        let valid_image = inventory
            .images
            .iter()
            .find(|img| img.relative_path == Path::new("valid.png"))
            .unwrap();
        assert!(references.contains_key(&valid_image.sha256));
    }

    #[test]
    fn prepare_references_propagates_reference_write_failures() {
        let directory = tempfile::tempdir().unwrap();
        let valid_path = directory.path().join("valid.png");
        // Using a regular file as workdir guarantees reference PNG creation fails on write.
        let blocked_workdir = directory.path().join("not-a-dir");
        fs::write(&blocked_workdir, b"blocker").unwrap();

        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            16,
            16,
            image::Rgb([80, 120, 160]),
        ))
        .save(&valid_path)
        .unwrap();

        let mut inventory = crate::input::scan_collection(directory.path()).unwrap();
        assert_eq!(inventory.images.len(), 1);
        inventory.images[0].sha256 = crate::input::hash_file(&inventory.images[0].path).unwrap();

        let error = prepare_references(&inventory.images, &[], &blocked_workdir, &Progress::off())
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("creating canonical reference for")
        );
    }

    #[test]
    fn select_and_prepare_references_replaces_undecodable_samples() {
        let directory = tempfile::tempdir().unwrap();
        let workdir = directory.path().join("work");

        for (index, color) in [[20, 40, 60], [100, 140, 180], [220, 200, 160]]
            .into_iter()
            .enumerate()
        {
            let path = directory.path().join(format!("valid_{index}.png"));
            image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(16, 16, image::Rgb(color)))
                .save(&path)
                .unwrap();
        }
        let mut damaged_bytes = fs::read(directory.path().join("valid_0.png")).unwrap();
        let idat_pos = damaged_bytes
            .windows(4)
            .position(|window| window == b"IDAT")
            .unwrap();
        for byte in &mut damaged_bytes[idat_pos + 4..] {
            *byte ^= 0xff;
        }
        fs::write(directory.path().join("damaged.png"), damaged_bytes).unwrap();

        let mut inventory = crate::input::scan_collection(directory.path()).unwrap();
        assert_eq!(inventory.images.len(), 4);

        let PreparedSamples {
            screening,
            validation,
            exhaustive,
            references,
        } = select_and_prepare_references(
            &mut inventory.images,
            1,
            2,
            1,
            1,
            &workdir,
            &Progress::off(),
        )
        .unwrap();
        assert!(!exhaustive);
        assert_eq!(screening.len(), 1);
        assert_eq!(validation.len(), 1);
        assert_ne!(screening[0].sha256, validation[0].sha256);
        assert!(references.contains_key(&screening[0].sha256));
        assert!(references.contains_key(&validation[0].sha256));
        assert!(
            inventory
                .images
                .iter()
                .all(|img| img.relative_path != Path::new("damaged.png"))
        );
    }

    #[test]
    fn prune_stale_scratch_dirs_reclaims_dead_pids_only() {
        let directory = tempfile::tempdir().unwrap();
        let private_root = directory.path().join(".photo-bench-private");
        let dead = private_root.join("variants-999999-1-0");
        let live = private_root.join("variants-42-2-0");
        fs::create_dir_all(&dead).unwrap();
        fs::create_dir_all(&live).unwrap();

        prune_stale_scratch_dirs(&private_root, |pid| pid == 42);

        if Path::new("/proc").is_dir() {
            assert!(!dead.exists());
            assert!(live.exists());
        }
    }
}
