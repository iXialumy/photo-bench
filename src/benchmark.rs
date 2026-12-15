use crate::codec::{CodecKind, EncoderSeed, FidelityClass};
use crate::config::AppConfig;
use crate::input::{InputImage, InputInventory, select_benchmark_images, write_canonical_png};
use crate::metrics::measure;
use crate::pipeline::{
    ToolPaths, decode_for_metric, encode_image, encoder_input_mode, prepare_intermediate,
    source_has_orientation_transform,
};
use crate::profile::{MetricStat, QualityProfile, RequirementStrength};
use crate::progress::{Progress, format_duration};
use anyhow::{Context, Result, bail};
use indicatif::ProgressBar;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

const TOTAL_TEMPLATE: &str =
    "{spinner} {msg:<22} [{wide_bar}] {pos}/{len} encodes  {rate}  eta {eta}  {elapsed}";
const FIDELITY_TEMPLATE: &str = "  {prefix:<26} [{bar:30}] {pos}/{len}  {rate}";
const REFERENCES_TEMPLATE: &str =
    "{spinner} {msg:<22} [{wide_bar}] {pos}/{len} images  eta {eta}  {elapsed}";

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
    let (screening, validation, exhaustive) = select_benchmark_images(
        &inventory.images,
        config.benchmark.exhaustive_threshold,
        config.benchmark.sampled_total,
        config.benchmark.screening_images,
        config.benchmark.validation_images,
    );
    if screening.is_empty() {
        bail!("no input images are large enough for SSIMULACRA2 (minimum 8x8)");
    }
    let references = prepare_references(&screening, &validation, workdir, progress)?;
    let mut seeds = crate::codec::default_encoder_seeds();
    filter_codecs(&mut seeds, &config.codecs.allowlist)?;
    let seeds = input_eligible_seeds(seeds, &inventory, profile);

    let total = progress.bar(0, TOTAL_TEMPLATE);
    let passes = PassProgress {
        progress,
        total: &total,
    };
    let screening_started = Instant::now();
    let mut measurements = evaluate_seeds(
        &seeds,
        &screening,
        Stage::Screening,
        "screening",
        &references,
        tools,
        cached,
        sink,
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
            tools,
            cached,
            sink,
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
            tools,
            cached,
            sink,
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
            tools,
            cached,
            sink,
            &passes,
        )?;
        validation_measurements.extend(refined);
        validation_evaluations =
            evaluate_configurations(&validation_measurements, Stage::Validation, profile);
        if remaining_refinements == 0 {
            break;
        }
    }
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

fn prepare_references(
    screening: &[InputImage],
    validation: &[InputImage],
    workdir: &Path,
    progress: &Progress,
) -> Result<HashMap<String, PathBuf>> {
    let started = Instant::now();
    let unique: std::collections::HashSet<_> = screening
        .iter()
        .chain(validation.iter())
        .map(|image| &image.sha256)
        .collect();
    let bar = progress.bar(unique.len() as u64, REFERENCES_TEMPLATE);
    bar.set_message("references");
    let mut references = HashMap::new();
    for image in screening.iter().chain(validation.iter()) {
        if references.contains_key(&image.sha256) {
            continue;
        }
        let output = workdir
            .join("references")
            .join(format!("{}.png", image.sha256));
        write_canonical_png(&image.path, &output).with_context(|| {
            format!("creating canonical reference for {}", image.path.display())
        })?;
        references.insert(image.sha256.clone(), output);
        bar.inc(1);
    }
    bar.finish_and_clear();
    progress.log(format!(
        "✓ references  {} images  {}",
        references.len(),
        format_duration(started.elapsed())
    ));
    Ok(references)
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
    total: &'a ProgressBar,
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
    bars: BTreeMap<FidelityClass, ProgressBar>,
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
    tools: &ToolPaths,
    cached: &[VariantMeasurement],
    sink: Option<&MeasurementSink<'_>>,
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
    if !reused.is_empty() {
        total.inc(reused.len() as u64);
        total.reset_eta();
    }
    for (codec, state) in &codecs {
        if state.remaining == 0 {
            progress.log(state.summary(*codec, pass));
        }
    }
    let codecs = Mutex::new(codecs);
    let mut measured: Vec<_> = tasks
        .par_iter()
        .map(|(seed, image)| {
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
                        bar.set_position(*cached);
                        bar.reset_eta();
                        codec.bars.insert(*fidelity, bar);
                    }
                }
            }
            let result = evaluate_one(seed, image, stage, references, tools);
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

fn evaluate_one(
    seed: &EncoderSeed,
    image: &InputImage,
    stage: Stage,
    references: &HashMap<String, PathBuf>,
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
    match evaluate_one_inner(seed, image, stage, references, tools) {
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
    tools: &ToolPaths,
) -> Result<(u64, u64, crate::metrics::MetricValues)> {
    let variant_id = variant_id(seed, image);
    let variant_dir = crate::pipeline::private_temp_dir()?.join(&variant_id);
    fs::create_dir_all(&variant_dir)?;
    let result = (|| {
        let mode = encoder_input_mode(seed.codec, &image.path);
        let intermediate = prepare_intermediate(&image.path, mode, &variant_dir)?;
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
}
