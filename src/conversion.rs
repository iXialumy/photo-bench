use crate::benchmark::AggregateEvaluation;
use crate::progress::{Progress, format_duration};
use std::time::Instant;

const CONVERSION_TEMPLATE: &str =
    "{spinner} converting [{bar:24}] {pos}/{len} photos  {photo_rate}  eta {avg_eta}  {elapsed}";
const DETAILED_CONVERSION_TEMPLATE: &str = "{spinner} converting [{bar:24}] {pos}/{len} photos  {photo_rate}  eta {avg_eta}  {elapsed}\n  {wide_msg}";
const EXTRAS_TEMPLATE: &str = "{spinner} sidecars & unsupported files [{bar:30}] {pos}/{len}";
use crate::codec::{CodecKind, EncoderSeed, EncoderSettings};
use crate::input::{
    InputImage, UnsupportedFile, hash_file, scan_collection_with_progress, sha256_file,
};
use crate::pipeline::{
    EncoderInputMode, ToolPaths, decode_for_metric, encode_image, encoder_input_mode,
    prepare_intermediate, source_has_orientation_transform,
};
use crate::profile::QualityProfile;
use anyhow::{Context, Result, bail};
use image::ImageDecoder;
use moxcms::{ColorProfile, DataColorSpace, ToneReprCurve, Xyzd};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy)]
pub struct ConversionOptions {
    pub copy_unsupported: bool,
    pub strict_metadata: bool,
    pub remove_gps: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConversionState {
    input_root: PathBuf,
    codec: String,
    fidelity: String,
    settings: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    remove_gps: bool,
    #[serde(default)]
    size_reduction_json: String,
    #[serde(default)]
    encoder_version: String,
    entries: BTreeMap<String, ConversionStateEntry>,
    #[serde(default)]
    copied_sidecars: Vec<TrackedArtifact>,
    #[serde(default)]
    copied_unsupported: Vec<TrackedArtifact>,
    #[serde(default)]
    previous_artifacts: Vec<TrackedArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrackedArtifact {
    path: PathBuf,
    sha256: String,
    #[serde(default)]
    previous_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConversionStateEntry {
    source_sha256: String,
    output: PathBuf,
    action: String,
    #[serde(default)]
    output_sha256: String,
    #[serde(default)]
    previous_output_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileConversion {
    pub source: PathBuf,
    pub output: PathBuf,
    pub codec: String,
    pub action: String,
    pub source_size: u64,
    pub output_size: u64,
    pub reduction_percent: f64,
    pub encode_ms: u64,
    pub metadata_warnings: Vec<String>,
    pub verification: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversionReport {
    pub input_root: PathBuf,
    pub output_root: PathBuf,
    pub codec: String,
    pub settings: BTreeMap<String, serde_json::Value>,
    pub files: Vec<FileConversion>,
    pub copied_sidecars: Vec<PathBuf>,
    pub copied_unsupported: Vec<PathBuf>,
    pub skipped_unsupported: Vec<PathBuf>,
    pub source_hashes_stable: bool,
    pub unexpected_output_files: Vec<PathBuf>,
}

#[allow(clippy::too_many_arguments)]
pub fn convert_collection(
    input_root: &Path,
    output_root: &Path,
    winner: &AggregateEvaluation,
    profile: &QualityProfile,
    tools: &ToolPaths,
    options: ConversionOptions,
    encoder_version: &str,
    excluded_roots: &[PathBuf],
    progress: &Progress,
) -> Result<ConversionReport> {
    if input_root == output_root {
        bail!("input and output directories must be different");
    }
    fs::create_dir_all(output_root)?;
    let input_canonical = input_root.canonicalize()?;
    let output_canonical = output_root.canonicalize()?;
    if input_canonical == output_canonical {
        bail!("input and output directories must not alias the same directory");
    }
    if input_canonical.starts_with(&output_canonical)
        || output_canonical.starts_with(&input_canonical)
    {
        bail!("input and output directories must not overlap");
    }
    let output_root = output_canonical.as_path();
    let inventory = scan_collection_with_progress(input_root, excluded_roots, progress)?;
    if inventory.images.is_empty() {
        bail!("no supported input images found");
    }
    if winner.codec == crate::codec::CodecKind::MozJpeg
        && inventory.images.iter().any(|image| image.has_alpha)
    {
        bail!("MozJPEG cannot preserve alpha transparency in this input collection");
    }
    if winner.codec == crate::codec::CodecKind::WebP
        && inventory
            .images
            .iter()
            .any(|image| image.width > 16_383 || image.height > 16_383)
    {
        bail!("WebP cannot encode images larger than 16383 pixels in either dimension");
    }
    if winner
        .settings
        .get("lossless_jpeg")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        && inventory.images.iter().any(|image| {
            !image
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    matches!(extension.to_ascii_lowercase().as_str(), "jpg" | "jpeg")
                })
        })
    {
        bail!("lossless JPEG XL transcoding requires a JPEG-only input collection");
    }
    let unmatched_sidecars = unmatched_sidecars(&inventory.images, &inventory.sidecars);
    let unsupported_outputs: Vec<_> = inventory
        .unsupported
        .iter()
        .chain(unmatched_sidecars.iter())
        .cloned()
        .collect();
    check_output_collisions(
        output_root,
        &inventory.images,
        codec_extension(winner.codec),
    )?;
    check_sidecar_reassociation_collisions(&inventory.images, &inventory.sidecars)?;
    let seed = EncoderSeed {
        codec: winner.codec,
        fidelity: winner.fidelity,
        settings: EncoderSettings {
            values: winner.settings.clone(),
        },
        approximation: false,
    };
    crate::codec::validate_settings(seed.codec, &seed.settings)?;
    if options.copy_unsupported {
        check_unsupported_copy_collisions(
            &inventory.images,
            &unsupported_outputs,
            codec_extension(seed.codec),
        )?;
        check_reserved_output_collisions(&unsupported_outputs)?;
    }
    let mut files = Vec::new();
    let mut expected_outputs = Vec::new();
    let size_reduction_json = serde_json::to_string(&profile.size_reduction)?;
    let state_path = output_root.join(".photo-bench-conversion-state.json");
    let stored_state = load_conversion_state(&state_path);
    let previous_state = stored_state.clone();
    if let Some(state) = stored_state.as_ref() {
        if state.input_root != input_canonical {
            bail!(
                "output directory {} contains conversion state for a different input collection {}; use a different output directory or remove the old outputs explicitly",
                output_root.display(),
                state.input_root.display()
            );
        }
        check_state_artifacts_unmodified(state)?;
    }
    check_existing_output_ownership(
        output_root,
        &inventory.images,
        &inventory.sidecars,
        &unsupported_outputs,
        options.copy_unsupported,
        codec_extension(seed.codec),
        stored_state.as_ref(),
    )?;
    let matches_current = stored_state.as_ref().is_some_and(|state| {
        state.codec == winner.codec.to_string()
            && state.fidelity == winner.fidelity.to_string()
            && state.settings == winner.settings
            && state.remove_gps == options.remove_gps
            && state.size_reduction_json == size_reduction_json
            && state.encoder_version == encoder_version
    });
    let mut state = if matches_current {
        match stored_state {
            Some(state) => state,
            None => unreachable!(),
        }
    } else {
        ConversionState {
            input_root: input_canonical.clone(),
            codec: winner.codec.to_string(),
            fidelity: winner.fidelity.to_string(),
            settings: winner.settings.clone(),
            remove_gps: options.remove_gps,
            size_reduction_json,
            encoder_version: encoder_version.to_string(),
            entries: BTreeMap::new(),
            copied_sidecars: Vec::new(),
            copied_unsupported: Vec::new(),
            previous_artifacts: previous_state
                .as_ref()
                .map(state_artifacts)
                .unwrap_or_default(),
        }
    };
    let photo_count = inventory.images.len() as u64;
    let photos = progress.bar(
        photo_count,
        if progress.is_detailed() {
            DETAILED_CONVERSION_TEMPLATE
        } else {
            CONVERSION_TEMPLATE
        },
    );
    let conversion_started = Instant::now();
    let (mut resumed, mut converted_count, mut fallback_count, mut reported_decile) = (0, 0, 0, 0);
    let mut source_hashes = Vec::with_capacity(inventory.images.len());
    for image in &inventory.images {
        let mut image = image.clone();
        if image.sha256.is_empty() {
            let current_size = fs::metadata(&image.path)
                .with_context(|| format!("inspecting source image {}", image.path.display()))?
                .len();
            if current_size != image.size_bytes {
                bail!(
                    "source image {} changed since scan; re-run conversion",
                    image.path.display()
                );
            }
            image.sha256 = hash_file(&image.path)
                .with_context(|| format!("hashing source image {}", image.path.display()))?;
        }
        source_hashes.push((image.path.clone(), image.sha256.clone()));
        let image = &image;
        if progress.is_detailed() {
            photos.set_message(format!(
                "converted {converted_count} · fallback {fallback_count} · {}",
                image.relative_path.display()
            ));
        }
        let mut is_resumed = false;
        let key = image.relative_path.to_string_lossy().to_string();
        let entry_matches_source = |entry: &ConversionStateEntry| {
            entry.source_sha256 == image.sha256
                || sha256_file(&image.path).is_ok_and(|hash| hash == entry.source_sha256)
        };
        if let Some(entry) = state.entries.get(&key)
            && entry_matches_source(entry)
            && entry.output.is_file()
            && !file_matches_hash(
                &entry.output,
                &entry.output_sha256,
                entry.previous_output_sha256.as_deref(),
            )
            .unwrap_or(false)
        {
            bail!(
                "refusing to overwrite modified conversion output {}",
                entry.output.display()
            );
        }
        let converted = if let Some(entry) = state.entries.get(&key).cloned()
            && entry_matches_source(&entry)
            && entry.output.is_file()
            && file_matches_hash(&entry.output, &entry.output_sha256, None).unwrap_or(false)
        {
            is_resumed = true;
            resume_conversion(image, input_root, &entry, seed.codec, tools, options)?
        } else {
            let key = key.clone();
            let mut record = |conversion: &FileConversion, output_sha256: &str| {
                state
                    .previous_artifacts
                    .retain(|artifact| !same_file_path(&artifact.path, &conversion.output));
                if let Some(previous_entry) = state.entries.get(&key)
                    && previous_entry.output != conversion.output
                    && !state
                        .previous_artifacts
                        .iter()
                        .any(|artifact| same_file_path(&artifact.path, &previous_entry.output))
                {
                    state.previous_artifacts.push(TrackedArtifact {
                        path: previous_entry.output.clone(),
                        sha256: previous_entry.output_sha256.clone(),
                        previous_sha256: None,
                    });
                }
                remove_state_records_for_path(&mut state, &conversion.output);
                state.entries.insert(
                    key.clone(),
                    ConversionStateEntry {
                        source_sha256: image.sha256.clone(),
                        output: conversion.output.clone(),
                        action: conversion.action.clone(),
                        output_sha256: output_sha256.to_string(),
                        previous_output_sha256: conversion
                            .output
                            .is_file()
                            .then(|| hash_file(&conversion.output).ok())
                            .flatten(),
                    },
                );
                write_conversion_state(&state_path, &state)
            };
            convert_one(
                image,
                input_root,
                output_root,
                &seed,
                profile,
                tools,
                options,
                &mut record,
            )?
        };
        match converted.action.as_str() {
            "converted" => converted_count += 1,
            "copied-original" => fallback_count += 1,
            _ => {}
        }
        expected_outputs.push(converted.output.clone());
        files.push(converted);
        if is_resumed {
            resumed += 1;
            photos.skip(1);
        } else {
            photos.inc(1);
        }
        let decile = files.len() as u64 * 10 / photo_count;
        if progress.shows_lines_only() && decile > reported_decile {
            reported_decile = decile;
            progress.log(format!(
                "conversion {}%  {}/{photo_count} photos",
                decile * 10,
                files.len()
            ));
        }
    }
    photos.finish_and_clear();
    progress.log(format!(
        "✓ conversion  {photo_count} photos{}  {}",
        if resumed > 0 {
            format!(" ({resumed} resumed)")
        } else {
            String::new()
        },
        format_duration(conversion_started.elapsed())
    ));
    let extras_started = Instant::now();
    let extra_count = inventory
        .images
        .iter()
        .map(|image| image_sidecars(image, &inventory.sidecars).len())
        .sum::<usize>()
        + unsupported_outputs.len();
    let extras = progress.bar(extra_count as u64, EXTRAS_TEMPLATE);
    let mut copied_sidecars = Vec::new();
    for (index, image) in inventory.images.iter().enumerate() {
        for sidecar in image_sidecars(image, &inventory.sidecars) {
            let target =
                reassociated_sidecar_path(output_root, image, sidecar, &files[index].output);
            ensure_output_parent(output_root, &target)?;
            let sidecar_name = sidecar
                .relative_path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let staging = crate::pipeline::private_temp_dir()?
                .join(format!("sidecar-{index}-{sidecar_name}"));
            if options.remove_gps {
                copy_redacted_file(&sidecar.path, &staging, tools)?;
                copy_file_times(&sidecar.path, &staging)?;
                fs::set_permissions(&staging, fs::metadata(&sidecar.path)?.permissions())?;
            } else {
                copy_file_preserving_times(&sidecar.path, &staging)?;
            }
            let artifact = replacement_artifact(&mut state, target.clone(), hash_file(&staging)?);
            state.copied_sidecars.push(artifact);
            write_conversion_state(&state_path, &state)?;
            copy_file_preserving_times(&staging, &target)?;
            let _ = fs::remove_file(&staging);
            state
                .previous_artifacts
                .retain(|artifact| !same_file_path(&artifact.path, &target));
            copied_sidecars.push(target.clone());
            expected_outputs.push(target);
            extras.inc(1);
        }
    }
    let mut copied_unsupported = Vec::new();
    let mut skipped_unsupported = Vec::new();
    for file in unsupported_outputs {
        if options.copy_unsupported {
            let target = output_root.join(&file.relative_path);
            ensure_output_parent(output_root, &target)?;
            let extension = file
                .relative_path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("bin");
            let staging = crate::pipeline::private_temp_dir()?.join(format!(
                "unsupported-{}.{extension}",
                copied_unsupported.len()
            ));
            if options.remove_gps {
                copy_redacted_file(&file.path, &staging, tools)?;
                copy_file_times(&file.path, &staging)?;
                fs::set_permissions(&staging, fs::metadata(&file.path)?.permissions())?;
            } else {
                copy_file_preserving_times(&file.path, &staging)?;
            }
            let artifact = replacement_artifact(&mut state, target.clone(), hash_file(&staging)?);
            state.copied_unsupported.push(artifact);
            write_conversion_state(&state_path, &state)?;
            copy_file_preserving_times(&staging, &target)?;
            let _ = fs::remove_file(&staging);
            state
                .previous_artifacts
                .retain(|artifact| !same_file_path(&artifact.path, &target));
            copied_unsupported.push(target.clone());
            expected_outputs.push(target);
        } else {
            skipped_unsupported.push(file.relative_path);
        }
        extras.inc(1);
    }
    extras.finish_and_clear();
    if extra_count > 0 {
        progress.log(format!(
            "✓ sidecars & unsupported files  {extra_count} files  {}",
            format_duration(extras_started.elapsed())
        ));
    }
    remove_stale_state_artifacts(output_root, previous_state.as_ref(), &expected_outputs)?;
    state.previous_artifacts.clear();
    let expected_output_keys: std::collections::HashSet<_> = expected_outputs
        .iter()
        .map(|path| canonical_path_key(path))
        .collect();
    state
        .entries
        .retain(|_, entry| expected_output_keys.contains(&canonical_path_key(&entry.output)));
    state
        .copied_sidecars
        .retain(|artifact| expected_output_keys.contains(&canonical_path_key(&artifact.path)));
    state
        .copied_unsupported
        .retain(|artifact| expected_output_keys.contains(&canonical_path_key(&artifact.path)));
    write_conversion_state(&state_path, &state)?;
    let unexpected_output_files = unexpected_files(output_root, &expected_outputs)?;
    let source_hashes_stable = source_hashes
        .iter()
        .all(|(path, expected)| hash_file(path).is_ok_and(|hash| hash == *expected));
    Ok(ConversionReport {
        input_root: input_root.to_path_buf(),
        output_root: output_root.to_path_buf(),
        codec: winner.codec.to_string(),
        settings: winner.settings.clone(),
        files,
        copied_sidecars,
        copied_unsupported,
        skipped_unsupported,
        source_hashes_stable,
        unexpected_output_files,
    })
}

fn remove_state_records_for_path(state: &mut ConversionState, path: &Path) {
    state
        .entries
        .retain(|_, entry| !same_file_path(&entry.output, path));
    state
        .copied_sidecars
        .retain(|artifact| !same_file_path(&artifact.path, path));
    state
        .copied_unsupported
        .retain(|artifact| !same_file_path(&artifact.path, path));
    state
        .previous_artifacts
        .retain(|artifact| !same_file_path(&artifact.path, path));
}

fn replacement_artifact(
    state: &mut ConversionState,
    path: PathBuf,
    sha256: String,
) -> TrackedArtifact {
    let previous_sha256 = path
        .is_file()
        .then(|| hash_file(&path).ok())
        .flatten()
        .filter(|hash| hash != &sha256);
    remove_state_records_for_path(state, &path);
    TrackedArtifact {
        path,
        sha256,
        previous_sha256,
    }
}

fn state_artifacts(state: &ConversionState) -> Vec<TrackedArtifact> {
    state
        .entries
        .values()
        .map(|entry| TrackedArtifact {
            path: entry.output.clone(),
            sha256: entry.output_sha256.clone(),
            previous_sha256: None,
        })
        .chain(state.copied_sidecars.iter().cloned())
        .chain(state.copied_unsupported.iter().cloned())
        .chain(state.previous_artifacts.iter().cloned())
        .collect()
}

fn file_matches_hash(path: &Path, expected: &str, previous: Option<&str>) -> Result<bool> {
    let blake3 = hash_file(path)?;
    if blake3 == expected || previous == Some(blake3.as_str()) {
        return Ok(true);
    }
    // Compatibility fallback for conversion state files written with SHA-256 before BLAKE3.
    let legacy = sha256_file(path)?;
    Ok(legacy == expected || previous == Some(legacy.as_str()))
}

fn validate_entry_output_unmodified(entry: &ConversionStateEntry) -> Result<()> {
    if !entry.output.is_file() {
        return Ok(());
    }
    if !file_matches_hash(
        &entry.output,
        &entry.output_sha256,
        entry.previous_output_sha256.as_deref(),
    )? {
        bail!(
            "refusing to overwrite modified conversion output {}",
            entry.output.display()
        );
    }
    Ok(())
}

fn validate_tracked_artifact_unmodified(artifact: &TrackedArtifact) -> Result<()> {
    if !artifact.path.is_file() {
        return Ok(());
    }
    if !file_matches_hash(
        &artifact.path,
        &artifact.sha256,
        artifact.previous_sha256.as_deref(),
    )? {
        bail!(
            "refusing to overwrite modified conversion artifact {}",
            artifact.path.display()
        );
    }
    Ok(())
}

fn entry_for_path<'a>(state: &'a ConversionState, path: &Path) -> Option<&'a ConversionStateEntry> {
    state
        .entries
        .values()
        .find(|entry| same_file_path(&entry.output, path))
}

fn validate_artifact_unmodified(state: &ConversionState, artifact: &TrackedArtifact) -> Result<()> {
    if let Some(entry) = entry_for_path(state, &artifact.path) {
        validate_entry_output_unmodified(entry)
    } else {
        validate_tracked_artifact_unmodified(artifact)
    }
}

fn check_state_artifacts_unmodified(state: &ConversionState) -> Result<()> {
    for entry in state.entries.values() {
        validate_entry_output_unmodified(entry)?;
    }
    for artifact in state
        .copied_sidecars
        .iter()
        .chain(state.copied_unsupported.iter())
        .chain(state.previous_artifacts.iter())
    {
        if entry_for_path(state, &artifact.path).is_none() {
            validate_tracked_artifact_unmodified(artifact)?;
        }
    }
    Ok(())
}

fn remove_stale_state_artifacts(
    output_root: &Path,
    state: Option<&ConversionState>,
    expected: &[PathBuf],
) -> Result<()> {
    let Some(state) = state else {
        return Ok(());
    };
    let root = output_root.canonicalize()?;
    let expected: std::collections::HashSet<_> = expected
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    for artifact in state_artifacts(state) {
        if !artifact.path.is_file() {
            continue;
        }
        let canonical = artifact.path.canonicalize()?;
        if expected.contains(&canonical) || !canonical.starts_with(&root) {
            continue;
        }
        validate_artifact_unmodified(state, &artifact)?;
        fs::remove_file(&artifact.path)?;
    }
    Ok(())
}

fn load_conversion_state(path: &Path) -> Option<ConversionState> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn write_conversion_state(path: &Path, state: &ConversionState) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = unique_temporary_path(path);
    write_new_file(&temporary, serde_json::to_string_pretty(state)?.as_bytes())?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn resume_conversion(
    image: &InputImage,
    input_root: &Path,
    entry: &ConversionStateEntry,
    codec: CodecKind,
    tools: &ToolPaths,
    options: ConversionOptions,
) -> Result<FileConversion> {
    let output_size = fs::metadata(&entry.output)?.len();
    let reduction_percent = 100.0 * (1.0 - output_size as f64 / image.size_bytes.max(1) as f64);
    let verification = verify_output(image, &entry.output, codec, tools)?;
    let direct_input = (encoder_input_mode(codec, &image.path) == EncoderInputMode::Direct
        && codec != CodecKind::Avif)
        || entry.action == "copied-original";
    let metadata_warnings = metadata_warnings(
        &image.path,
        &entry.output,
        direct_input,
        codec,
        tools,
        options.remove_gps,
    )?;
    if options.strict_metadata && !metadata_warnings.is_empty() {
        bail!(
            "strict metadata verification failed for {}: {}",
            image.path.display(),
            metadata_warnings.join(", ")
        );
    }
    Ok(FileConversion {
        source: input_root.join(&image.relative_path),
        output: entry.output.clone(),
        codec: codec.to_string(),
        action: entry.action.clone(),
        source_size: image.size_bytes,
        output_size,
        reduction_percent,
        encode_ms: 0,
        metadata_warnings,
        verification,
    })
}

#[allow(clippy::too_many_arguments)]
fn convert_one(
    image: &InputImage,
    input_root: &Path,
    output_root: &Path,
    seed: &EncoderSeed,
    profile: &QualityProfile,
    tools: &ToolPaths,
    options: ConversionOptions,
    before_publish: &mut dyn FnMut(&FileConversion, &str) -> Result<()>,
) -> Result<FileConversion> {
    let extension = codec_extension(seed.codec);
    let mut relative = image.relative_path.clone();
    relative.set_extension(extension);
    let final_output = output_root.join(&relative);
    let workdir =
        crate::pipeline::private_temp_dir()?.join(format!("conversion-{}", &image.sha256[..12]));
    let _ = fs::remove_dir_all(&workdir);
    fs::create_dir_all(&workdir)?;
    let _cleanup = RemoveDirOnDrop(workdir.clone());
    let mode = encoder_input_mode(seed.codec, &image.path);
    let intermediate = prepare_intermediate(&image.path, mode, &workdir)?;
    let encoder_input = intermediate.as_deref().unwrap_or(&image.path);
    let encoded = workdir.join(format!("encoded.{extension}"));
    let encode_ms = encode_image(seed, encoder_input, &encoded, tools)?.as_millis() as u64;
    let converted_staged = workdir.join(format!("staged-converted.{extension}"));
    fs::copy(&encoded, &converted_staged)?;
    let conversion_copy_warnings = copy_metadata(
        &image.path,
        &converted_staged,
        mode == EncoderInputMode::Direct && seed.codec != CodecKind::Avif,
        tools,
        options.remove_gps,
    )?;
    copy_file_times(&image.path, &converted_staged)?;
    fs::set_permissions(&converted_staged, fs::metadata(&image.path)?.permissions())?;
    let converted_size = fs::metadata(&converted_staged)?.len();
    let mut reduction_percent =
        100.0 * (1.0 - converted_size as f64 / image.size_bytes.max(1) as f64);
    let reduction_bytes = image.size_bytes as i64 - converted_size as i64;
    let use_original = profile
        .size_reduction
        .percent
        .is_some_and(|required| reduction_percent < required)
        || profile
            .size_reduction
            .bytes
            .is_some_and(|required| reduction_bytes < required as i64);
    let source_extension = image
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or(extension);
    let output_path = if use_original {
        final_output.with_extension(source_extension)
    } else {
        final_output.clone()
    };
    let staged_output;
    let action;
    let output_size;
    let copy_warnings;
    if use_original {
        staged_output = workdir.join(format!("staged-original.{source_extension}"));
        copy_file_preserving_times(&image.path, &staged_output)?;
        copy_warnings = if options.remove_gps {
            let warnings = copy_metadata(&image.path, &staged_output, true, tools, true)?;
            copy_file_times(&image.path, &staged_output)?;
            warnings
        } else {
            Vec::new()
        };
        action = "copied-original";
        output_size = fs::metadata(&staged_output)?.len();
        reduction_percent = 0.0;
    } else {
        staged_output = converted_staged;
        copy_warnings = conversion_copy_warnings;
        action = "converted";
        output_size = converted_size;
    }
    let verification = verify_output(image, &staged_output, seed.codec, tools)?;
    let mut metadata_warnings = if use_original {
        Vec::new()
    } else {
        metadata_warnings(
            &image.path,
            &staged_output,
            mode == EncoderInputMode::Direct && seed.codec != CodecKind::Avif,
            seed.codec,
            tools,
            options.remove_gps,
        )?
    };
    metadata_warnings.extend(copy_warnings);
    let interpretation_warnings: Vec<_> = metadata_warnings
        .iter()
        .filter(|warning| {
            warning.contains("rientation")
                || warning.contains("color profile")
                || warning.contains("ProfileDescription")
        })
        .collect();
    if !interpretation_warnings.is_empty() {
        bail!(
            "orientation or color metadata verification failed for {}: {}",
            image.path.display(),
            interpretation_warnings
                .iter()
                .map(|warning| warning.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if options.strict_metadata && !metadata_warnings.is_empty() {
        bail!(
            "strict metadata verification failed for {}: {}",
            image.path.display(),
            metadata_warnings.join(", ")
        );
    }
    ensure_output_parent(output_root, &output_path)?;
    let conversion = FileConversion {
        source: input_root.join(&image.relative_path),
        output: output_path.clone(),
        codec: seed.codec.to_string(),
        action: action.to_string(),
        source_size: image.size_bytes,
        output_size,
        reduction_percent,
        encode_ms,
        metadata_warnings,
        verification,
    };
    let output_sha256 = hash_file(&staged_output)?;
    before_publish(&conversion, &output_sha256)?;
    if fs::rename(&staged_output, &output_path).is_err() {
        copy_file_preserving_times(&staged_output, &output_path)?;
        let _ = fs::remove_file(&staged_output);
    }
    let _ = fs::remove_dir_all(&workdir);
    Ok(conversion)
}

struct RemoveDirOnDrop(PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn file_has_location_metadata(source: &Path, tools: &ToolPaths) -> Result<bool> {
    let result = Command::new(tools.get("exiftool")?)
        .arg("-ee")
        .arg("-s3")
        .arg("-gps*")
        .arg("-location*gps*")
        .arg(source)
        .output()
        .context("running exiftool")?;
    if !result.status.success() {
        bail!(
            "GPS metadata inspection failed for {}: {}{}",
            source.display(),
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    Ok(!String::from_utf8_lossy(&result.stdout).trim().is_empty())
}

fn copy_redacted_file(source: &Path, destination: &Path, tools: &ToolPaths) -> Result<()> {
    if !file_has_location_metadata(source, tools)? {
        fs::copy(source, destination)?;
        return Ok(());
    }
    let result = Command::new(tools.get("exiftool")?)
        .arg("-o")
        .arg(destination)
        .arg("-gps*=")
        .arg("-location*gps*=")
        .arg(source)
        .output()
        .context("running exiftool")?;
    if !result.status.success() || !destination.is_file() {
        bail!(
            "GPS redaction failed for {}: {}{}",
            source.display(),
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    if file_has_location_metadata(destination, tools)? {
        bail!("GPS redaction incomplete for {}", source.display());
    }
    Ok(())
}

fn copy_metadata(
    source: &Path,
    output: &Path,
    direct_input: bool,
    tools: &ToolPaths,
    remove_gps: bool,
) -> Result<Vec<String>> {
    let mut command = Command::new(tools.get("exiftool")?);
    command
        .arg("-overwrite_original")
        .arg("-TagsFromFile")
        .arg(source)
        .arg("-all:all");
    if !direct_input {
        command.arg("-Orientation#=1");
    }
    if remove_gps {
        command.arg("-gps*=").arg("-location*gps*=");
    }
    command.arg(output);
    let result = command.output().context("running exiftool")?;
    if !result.status.success() {
        bail!(
            "metadata copy failed for {}: {}{}",
            output.display(),
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    if text.contains("weren't updated due to errors") {
        Ok(vec![
            "metadata restore incomplete or unsupported by output format".to_string(),
        ])
    } else {
        Ok(Vec::new())
    }
}

fn metadata_warnings(
    source: &Path,
    output: &Path,
    direct_input: bool,
    codec: CodecKind,
    tools: &ToolPaths,
    remove_gps: bool,
) -> Result<Vec<String>> {
    let source_tags = exiftool_tags(source, tools)?;
    let output_tags = exiftool_tags(output, tools)?;
    let mut warnings = Vec::new();
    for tag in source_tags.keys() {
        if matches!(
            tag.as_str(),
            "SourceFile"
                | "Orientation"
                | "ProfileDescription"
                | "Compression"
                | "ExifByteOrder"
                | "BitsPerSample"
                | "PhotometricInterpretation"
                | "PlanarConfiguration"
                | "RowsPerStrip"
                | "SamplesPerPixel"
                | "StripByteCounts"
                | "StripOffsets"
                | "ImageWidth"
                | "ImageHeight"
        ) || (remove_gps && tag.starts_with("GPS"))
        {
            continue;
        }
        if !output_tags.contains_key(tag) {
            warnings.push(format!("missing EXIF {tag}"));
        }
    }
    if codec == CodecKind::Jxl {
        if source_tags.contains_key("ProfileDescription")
            && !jxl_color_profile_equivalent(
                source,
                output,
                source_tags.get("ProfileDescription"),
                tools,
            )
        {
            warnings.push("missing or changed color profile".to_string());
        }
    } else {
        if let (Some(source_profile), Some(output_profile)) = (
            source_tags.get("ProfileDescription"),
            output_tags.get("ProfileDescription"),
        ) && source_profile != output_profile
        {
            warnings.push("color profile changed".to_string());
        }
        if source_tags.contains_key("ProfileDescription")
            && !output_tags.contains_key("ProfileDescription")
        {
            warnings.push("missing ProfileDescription".to_string());
        }
    }
    if direct_input {
        match (
            source_tags.get("Orientation"),
            output_tags.get("Orientation"),
        ) {
            (Some(source), Some(output)) if source != output => {
                warnings.push("orientation changed".to_string());
            }
            (Some(_), None) => warnings.push("missing Orientation".to_string()),
            _ => {}
        }
    } else if output_tags
        .get("Orientation")
        .is_some_and(|orientation| !orientation.contains("Horizontal") && orientation != "1")
    {
        warnings.push("canonical output is not tagged as normal orientation".to_string());
    }
    Ok(warnings)
}

fn image_icc_profile(path: &Path) -> Option<Vec<u8>> {
    let mut decoder = image::ImageReader::open(path).ok()?.into_decoder().ok()?;
    decoder.icc_profile().ok()?
}

fn tone_curve_equivalent(left: &ToneReprCurve, right: &ToneReprCurve) -> bool {
    let Ok(left) = left.make_linear_evaluator() else {
        return false;
    };
    let Ok(right) = right.make_linear_evaluator() else {
        return false;
    };
    [0.1, 0.25, 0.5, 0.75, 0.9]
        .into_iter()
        .all(|value| (left.evaluate_value(value) - right.evaluate_value(value)).abs() <= 0.02)
}

fn xyz_equivalent(left: Xyzd, right: Xyzd) -> bool {
    (left.x - right.x).abs() <= 0.002
        && (left.y - right.y).abs() <= 0.002
        && (left.z - right.z).abs() <= 0.002
}

fn icc_profiles_equivalent(left: &[u8], right: &[u8]) -> bool {
    let Ok(left) = ColorProfile::new_from_slice(left) else {
        return false;
    };
    let Ok(right) = ColorProfile::new_from_slice(right) else {
        return false;
    };
    if left.color_space != right.color_space {
        return false;
    }
    match left.color_space {
        DataColorSpace::Rgb => {
            xyz_equivalent(left.red_colorant, right.red_colorant)
                && xyz_equivalent(left.green_colorant, right.green_colorant)
                && xyz_equivalent(left.blue_colorant, right.blue_colorant)
                && match (
                    (&left.red_trc, &right.red_trc),
                    (&left.green_trc, &right.green_trc),
                    (&left.blue_trc, &right.blue_trc),
                ) {
                    ((Some(a), Some(b)), (Some(c), Some(d)), (Some(e), Some(f))) => {
                        tone_curve_equivalent(a, b)
                            && tone_curve_equivalent(c, d)
                            && tone_curve_equivalent(e, f)
                    }
                    _ => false,
                }
        }
        DataColorSpace::Gray => match (&left.gray_trc, &right.gray_trc) {
            (Some(left), Some(right)) => tone_curve_equivalent(left, right),
            _ => false,
        },
        _ => false,
    }
}

fn jxl_color_profile_equivalent(
    source: &Path,
    output: &Path,
    source_description: Option<&String>,
    tools: &ToolPaths,
) -> bool {
    if source_description.is_some_and(|profile| profile.to_ascii_lowercase().contains("srgb"))
        && jxl_srgb_color_encoding_present(output, tools)
    {
        return true;
    }
    let Some(source_icc) = image_icc_profile(source) else {
        return false;
    };
    let decoded = match temporary_verify_png() {
        Ok(decoded) => decoded,
        Err(_) => return false,
    };
    let decode_result = decode_for_metric(CodecKind::Jxl, output, &decoded, false, source, tools);
    let output_icc = if decode_result.is_ok() {
        image_icc_profile(&decoded)
    } else {
        None
    };
    let _ = fs::remove_file(decoded);
    output_icc.is_some_and(|output_icc| icc_profiles_equivalent(&source_icc, &output_icc))
}

fn jxl_srgb_color_encoding_present(path: &Path, tools: &ToolPaths) -> bool {
    let Ok(tool) = tools.get("jxlinfo") else {
        return false;
    };
    let Ok(output) = Command::new(tool).arg(path).output() else {
        return false;
    };
    output.status.success()
        && String::from_utf8_lossy(&output.stdout).contains("Transfer function: sRGB")
}

fn exiftool_tags(path: &Path, tools: &ToolPaths) -> Result<HashMap<String, String>> {
    let output = Command::new(tools.get("exiftool")?)
        .arg("-json")
        .arg("-EXIF:all")
        .arg("-ProfileDescription")
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Ok(HashMap::new());
    }
    let values: Vec<HashMap<String, serde_json::Value>> =
        serde_json::from_slice(&output.stdout).unwrap_or_default();
    Ok(values
        .into_iter()
        .next()
        .unwrap_or_default()
        .into_iter()
        .map(|(key, value)| {
            (
                key,
                value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string()),
            )
        })
        .collect())
}

fn verify_output(
    image: &InputImage,
    output: &Path,
    codec: CodecKind,
    tools: &ToolPaths,
) -> Result<String> {
    let source_dimensions = oriented_dimensions(&image.path)?;
    let output_dimensions = if output.extension().and_then(|extension| extension.to_str())
        == image
            .path
            .extension()
            .and_then(|extension| extension.to_str())
    {
        oriented_dimensions(output)?
    } else {
        let decoded = temporary_verify_png()?;
        let apply_orientation = encoder_input_mode(codec, &image.path) == EncoderInputMode::Direct
            && matches!(codec, CodecKind::WebP | CodecKind::MozJpeg)
            && source_has_orientation_transform(&image.path);
        decode_for_metric(
            codec,
            output,
            &decoded,
            apply_orientation,
            &image.path,
            tools,
        )?;
        let dimensions = image::image_dimensions(&decoded)?;
        let _ = fs::remove_file(decoded);
        dimensions
    };
    if source_dimensions != output_dimensions {
        bail!(
            "dimension verification failed for {}: source {:?}, output {:?}",
            image.path.display(),
            source_dimensions,
            output_dimensions
        );
    }
    Ok("decode-and-dimensions-ok".to_string())
}

fn temporary_verify_png() -> Result<PathBuf> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    Ok(crate::pipeline::private_temp_dir()?.join(format!(
        "verify-{}.png",
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )))
}

fn oriented_dimensions(path: &Path) -> Result<(u32, u32)> {
    if path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("avif"))
    {
        let (image, _, _) = crate::input::decode_source_image(path)?;
        return Ok((image.width(), image.height()));
    }
    let mut decoder = image::ImageReader::open(path)?.into_decoder()?;
    let orientation = decoder.orientation()?;
    let dimensions = decoder.dimensions();
    Ok(match orientation {
        image::metadata::Orientation::Rotate90
        | image::metadata::Orientation::Rotate270
        | image::metadata::Orientation::Rotate90FlipH
        | image::metadata::Orientation::Rotate270FlipH => (dimensions.1, dimensions.0),
        _ => dimensions,
    })
}

fn codec_extension(codec: CodecKind) -> &'static str {
    match codec {
        CodecKind::Jxl => "jxl",
        CodecKind::Avif => "avif",
        CodecKind::WebP => "webp",
        CodecKind::MozJpeg => "jpg",
    }
}

fn check_existing_output_ownership(
    output_root: &Path,
    images: &[InputImage],
    sidecars: &[UnsupportedFile],
    unsupported: &[UnsupportedFile],
    copy_unsupported: bool,
    codec_extension: &str,
    state: Option<&ConversionState>,
) -> Result<()> {
    let owned: std::collections::HashSet<PathBuf> = state
        .map(|state| {
            state
                .entries
                .values()
                .map(|entry| entry.output.as_path())
                .chain(
                    state
                        .copied_sidecars
                        .iter()
                        .map(|artifact| artifact.path.as_path()),
                )
                .chain(
                    state
                        .copied_unsupported
                        .iter()
                        .map(|artifact| artifact.path.as_path()),
                )
                .chain(
                    state
                        .previous_artifacts
                        .iter()
                        .map(|artifact| artifact.path.as_path()),
                )
                .map(canonical_or_original)
                .collect()
        })
        .unwrap_or_default();
    let mut targets = Vec::new();
    for image in images {
        let mut relative = image.relative_path.clone();
        relative.set_extension(codec_extension);
        let converted = output_root.join(&relative);
        let source_extension = image
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or(codec_extension);
        let fallback = converted.with_extension(source_extension);
        targets.push(converted.clone());
        targets.push(fallback.clone());
        for sidecar in image_sidecars(image, sidecars) {
            targets.push(reassociated_sidecar_path(
                output_root,
                image,
                sidecar,
                &converted,
            ));
            targets.push(reassociated_sidecar_path(
                output_root,
                image,
                sidecar,
                &fallback,
            ));
        }
    }
    if copy_unsupported {
        targets.extend(
            unsupported
                .iter()
                .map(|file| output_root.join(&file.relative_path)),
        );
    }
    targets.sort();
    targets.dedup();
    let collisions: Vec<_> = targets
        .into_iter()
        .filter(|target| target.is_file() && !owned.contains(&canonical_or_original(target)))
        .map(|target| target.display().to_string())
        .collect();
    if !collisions.is_empty() {
        bail!(
            "output files already exist and are not recorded conversion artifacts: {}",
            collisions.join(", ")
        );
    }
    Ok(())
}

fn canonical_or_original(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn canonical_path_key(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn same_file_path(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

fn check_unsupported_copy_collisions(
    images: &[InputImage],
    unsupported: &[UnsupportedFile],
    codec_extension: &str,
) -> Result<()> {
    let converted_paths: std::collections::HashSet<PathBuf> = images
        .iter()
        .map(|image| {
            let mut relative = image.relative_path.clone();
            relative.set_extension(codec_extension);
            relative
        })
        .collect();
    let collisions: Vec<_> = unsupported
        .iter()
        .filter(|file| converted_paths.contains(&file.relative_path))
        .map(|file| file.relative_path.display().to_string())
        .collect();
    if !collisions.is_empty() {
        bail!(
            "unsupported files would overwrite converted outputs: {}",
            collisions.join(", ")
        );
    }
    Ok(())
}

fn check_reserved_output_collisions(unsupported: &[UnsupportedFile]) -> Result<()> {
    let collisions: Vec<_> = unsupported
        .iter()
        .filter(|file| {
            file.relative_path == Path::new(".photo-bench-conversion-state.json")
                || file.relative_path.components().any(|component| {
                    matches!(
                        component.as_os_str().to_str(),
                        Some(".photo-bench-tmp" | "photo-bench-report")
                    )
                })
        })
        .map(|file| file.relative_path.display().to_string())
        .collect();
    if !collisions.is_empty() {
        bail!(
            "unsupported files collide with photo-bench output files: {}",
            collisions.join(", ")
        );
    }
    Ok(())
}

fn check_output_collisions(
    output_root: &Path,
    images: &[InputImage],
    codec_extension: &str,
) -> Result<()> {
    let mut names: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut output_paths = Vec::new();
    for image in images {
        let mut converted = image.relative_path.clone();
        converted.set_extension(codec_extension);
        let source_extension = image
            .relative_path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or(codec_extension);
        let fallback = converted.with_extension(source_extension);
        let same_output = fallback == converted;
        output_paths.push(converted);
        if !same_output {
            output_paths.push(fallback);
        }

        let mut relative = image.relative_path.clone();
        // The extension is replaced later. Reserve the stem because fallback copies may preserve
        // the original extension, and both artifacts must not collide with another conversion.
        relative.set_extension("");
        names
            .entry(relative.to_string_lossy().to_lowercase())
            .or_default()
            .push(image.relative_path.clone());
    }
    output_paths.sort();
    output_paths.dedup();
    let output_path_set: std::collections::HashSet<&Path> =
        output_paths.iter().map(PathBuf::as_path).collect();
    let nested: Vec<_> = output_paths
        .iter()
        .filter_map(|child| {
            child
                .ancestors()
                .skip(1)
                .find(|parent| output_path_set.contains(parent))
                .map(|parent| (parent.to_path_buf(), child.clone()))
        })
        .collect();
    if !nested.is_empty() {
        let list = nested
            .iter()
            .map(|(parent, child)| {
                format!(
                    "{} is required as a file and as a parent of {}",
                    output_root.join(parent).display(),
                    output_root.join(child).display()
                )
            })
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        bail!(
            "output path collisions:
{list}"
        );
    }
    let collisions: Vec<_> = names
        .into_iter()
        .filter(|(_, sources)| sources.len() > 1)
        .collect();
    if !collisions.is_empty() {
        let list = collisions
            .iter()
            .map(|(stem, sources)| {
                format!(
                    "{} <= {}",
                    output_root.join(stem).display(),
                    sources
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        bail!(
            "output filename collisions:
{list}"
        );
    }
    Ok(())
}

fn image_sidecars<'a>(
    image: &InputImage,
    sidecars: &'a [UnsupportedFile],
) -> Vec<&'a UnsupportedFile> {
    sidecars
        .iter()
        .filter(|sidecar| sidecar_matches_image(image, sidecar))
        .collect()
}

fn sidecar_is_stem_form(image: &InputImage, sidecar: &UnsupportedFile) -> bool {
    let stem = image
        .relative_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    sidecar
        .relative_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .eq_ignore_ascii_case(&format!("{stem}.xmp"))
}

fn sidecar_matches_image(image: &InputImage, sidecar: &UnsupportedFile) -> bool {
    let stem = image
        .relative_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let filename = image
        .relative_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let sidecar_name = sidecar
        .relative_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    sidecar.relative_path.parent() == image.relative_path.parent()
        && (sidecar_name == format!("{stem}.xmp").to_ascii_lowercase()
            || sidecar_name == format!("{filename}.xmp").to_ascii_lowercase())
}

fn check_sidecar_reassociation_collisions(
    images: &[InputImage],
    sidecars: &[UnsupportedFile],
) -> Result<()> {
    let mut collisions = Vec::new();
    for image in images {
        let matches = image_sidecars(image, sidecars);
        for stem_form in [true, false] {
            let group: Vec<_> = matches
                .iter()
                .filter(|sidecar| sidecar_is_stem_form(image, sidecar) == stem_form)
                .collect();
            if group.len() > 1 {
                collisions.push(format!(
                    "{} both reassociate for {}",
                    group
                        .iter()
                        .map(|sidecar| sidecar.relative_path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(" and "),
                    image.relative_path.display()
                ));
            }
        }
    }
    if !collisions.is_empty() {
        bail!(
            "XMP sidecar reassociation collisions:
{}",
            collisions.join(
                "
"
            )
        );
    }
    Ok(())
}

fn unmatched_sidecars(images: &[InputImage], sidecars: &[UnsupportedFile]) -> Vec<UnsupportedFile> {
    sidecars
        .iter()
        .filter(|sidecar| {
            !images
                .iter()
                .any(|image| sidecar_matches_image(image, sidecar))
        })
        .cloned()
        .collect()
}

fn reassociated_sidecar_path(
    output_root: &Path,
    image: &InputImage,
    sidecar: &UnsupportedFile,
    output_image: &Path,
) -> PathBuf {
    let stem = image
        .relative_path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let mut output_relative = image.relative_path.clone();
    output_relative.set_file_name(if sidecar_is_stem_form(image, sidecar) {
        format!("{stem}.xmp")
    } else {
        let extension = output_image
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default();
        format!("{stem}.{extension}.xmp")
    });
    output_root.join(output_relative)
}

fn ensure_output_parent(output_root: &Path, target: &Path) -> Result<()> {
    let root = output_root.canonicalize()?;
    let parent = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("output path has no parent"))?;
    let relative = parent.strip_prefix(&root).map_err(|_| {
        anyhow::anyhow!(
            "output path escapes the output directory: {}",
            target.display()
        )
    })?;
    let mut current = root.clone();
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                bail!(
                    "output path traverses a non-directory or symlink: {}",
                    current.display()
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let parent = parent.canonicalize()?;
    if !parent.starts_with(&root) {
        bail!(
            "output path escapes the output directory: {}",
            target.display()
        );
    }
    Ok(())
}

fn copy_file_preserving_times(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = unique_temporary_path(destination);
    let result = (|| {
        let metadata = fs::metadata(source)?;
        let mut input = fs::File::open(source)?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(metadata.permissions().mode() & 0o777);
        }
        let mut output = options.open(&temporary)?;
        std::io::copy(&mut input, &mut output)?;
        drop(output);
        copy_file_times(source, &temporary)?;
        fs::set_permissions(&temporary, metadata.permissions())?;
        fs::rename(&temporary, destination)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn unique_temporary_path(destination: &Path) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    destination.with_file_name(format!(
        ".photo-bench-{}-{nanos}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

fn write_new_file(path: &Path, contents: &[u8]) -> Result<fs::File> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    Ok(file)
}

fn copy_file_times(source: &Path, destination: &Path) -> Result<()> {
    let metadata = fs::metadata(source)?;
    let file = fs::File::options().read(true).open(destination)?;
    let times = fs::FileTimes::new()
        .set_accessed(metadata.accessed()?)
        .set_modified(metadata.modified()?);
    file.set_times(times)?;
    Ok(())
}

fn unexpected_files(output_root: &Path, expected: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let expected: std::collections::HashSet<_> = expected
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    let mut unexpected = Vec::new();
    for entry in walkdir::WalkDir::new(output_root).follow_links(false) {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        if entry.file_name() == ".photo-bench-conversion-state.json"
            || entry.path().components().any(|component| {
                matches!(
                    component.as_os_str().to_str(),
                    Some(".photo-bench-tmp" | "photo-bench-report")
                )
            })
        {
            continue;
        }
        let canonical = entry.path().canonicalize()?;
        if !expected.contains(&canonical) {
            unexpected.push(entry.path().to_path_buf());
        }
    }
    Ok(unexpected)
}

pub fn write_report_files(report: &ConversionReport, directory: &Path) -> Result<()> {
    if directory.exists() && fs::symlink_metadata(directory)?.file_type().is_symlink() {
        bail!("report directory must not be a symlink");
    }
    fs::create_dir_all(directory)?;
    write_file_atomically(
        &directory.join("conversion-report.json"),
        serde_json::to_string_pretty(report)?.as_bytes(),
    )?;
    let mut csv = String::from(
        "source,output,action,source_size,output_size,reduction_percent,verification\n",
    );
    for file in &report.files {
        csv.push_str(&format!(
            "{},{},{},{},{},{:.3},{}\n",
            csv_escape(&file.source.display().to_string()),
            csv_escape(&file.output.display().to_string()),
            csv_escape(&file.action),
            file.source_size,
            file.output_size,
            file.reduction_percent,
            csv_escape(&file.verification)
        ));
    }
    write_file_atomically(&directory.join("conversion-report.csv"), csv.as_bytes())?;
    let rows = report
        .files
        .iter()
        .map(|file| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{:.1}%</td><td>{}</td></tr>",
                html_escape(&file.source.display().to_string()),
                html_escape(&file.output.display().to_string()),
                html_escape(&file.action),
                file.reduction_percent,
                html_escape(&file.verification)
            )
        })
        .collect::<String>();
    write_file_atomically(
        &directory.join("conversion-report.html"),
        format!(
            "<!doctype html><meta charset=utf-8><title>photo-bench conversion report</title><h1>photo-bench conversion report</h1><p>codec: {}</p><table border=1><tr><th>source</th><th>output</th><th>action</th><th>reduction</th><th>verification</th></tr>{rows}</table>",
            html_escape(&report.codec)
        )
        .as_bytes(),
    )?;
    Ok(())
}

pub fn write_file_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    let temporary = unique_temporary_path(path);
    write_new_file(&temporary, contents)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn csv_escape(value: &str) -> String {
    let escaped = value.replace('"', "\"\"");
    let formula = value
        .chars()
        .find(|character| !character.is_whitespace() && !character.is_control())
        .is_some_and(|character| matches!(character, '=' | '+' | '-' | '@'));
    if formula {
        format!("\"'{escaped}\"")
    } else {
        format!("\"{escaped}\"")
    }
}

pub fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equivalent_encoded_icc_profiles_match_colorimetry() {
        let adobe = ColorProfile::new_adobe_rgb().encode().unwrap();
        let adobe_roundtrip = adobe.clone();
        let srgb = ColorProfile::new_srgb().encode().unwrap();
        assert!(icc_profiles_equivalent(&adobe, &adobe_roundtrip));
        assert!(!icc_profiles_equivalent(&adobe, &srgb));
    }

    #[test]
    fn csv_blocks_formula_after_leading_controls() {
        assert_eq!(csv_escape(" \t=cmd"), "\"' \t=cmd\"");
        assert_eq!(csv_escape("plain"), "\"plain\"");
    }

    #[test]
    fn interrupted_copy_replacement_accepts_previous_hash() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("copy.bin");
        fs::write(&path, b"old").unwrap();
        let old_hash = hash_file(&path).unwrap();
        fs::write(&path, b"new").unwrap();
        let new_hash = hash_file(&path).unwrap();
        fs::write(&path, b"old").unwrap();
        let artifact = TrackedArtifact {
            path: path.clone(),
            sha256: new_hash,
            previous_sha256: Some(old_hash),
        };
        assert!(validate_tracked_artifact_unmodified(&artifact).is_ok());
        fs::write(&path, b"edited").unwrap();
        assert!(validate_tracked_artifact_unmodified(&artifact).is_err());
    }

    #[test]
    fn detects_stem_collisions() {
        let root = Path::new("/out");
        let image = |name: &str| InputImage {
            path: PathBuf::from(name),
            relative_path: PathBuf::from(name),
            size_bytes: 1,
            width: 1,
            height: 1,
            sha256: name.into(),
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
        assert!(check_output_collisions(root, &[image("a.jpg"), image("a.png")], "avif").is_err());
        assert!(check_output_collisions(root, &[image("a.jpg"), image("b.png")], "avif").is_ok());
    }

    #[test]
    fn detects_case_variant_sidecar_collisions() {
        let image = |name: &str| InputImage {
            path: PathBuf::from(name),
            relative_path: PathBuf::from(name),
            size_bytes: 1,
            width: 1,
            height: 1,
            sha256: name.into(),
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
        let sidecar = |name: &str| UnsupportedFile {
            path: PathBuf::from(name),
            relative_path: PathBuf::from(name),
            size_bytes: 1,
        };
        assert!(
            check_sidecar_reassociation_collisions(
                &[image("a.jpg")],
                &[sidecar("a.xmp"), sidecar("A.xmp")],
            )
            .is_err()
        );
        assert!(
            check_sidecar_reassociation_collisions(
                &[image("a.jpg")],
                &[sidecar("a.xmp"), sidecar("a.jpg.xmp")],
            )
            .is_ok()
        );
    }

    #[test]
    fn detects_output_parent_collisions() {
        let root = Path::new("/out");
        let image = |name: &str| InputImage {
            path: PathBuf::from(name),
            relative_path: PathBuf::from(name),
            size_bytes: 1,
            width: 1,
            height: 1,
            sha256: name.into(),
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
        assert!(
            check_output_collisions(root, &[image("a.jpg"), image("a.avif/b.png")], "avif")
                .is_err()
        );
    }

    #[test]
    fn detects_unsupported_copy_collisions() {
        let image = |name: &str| InputImage {
            path: PathBuf::from(name),
            relative_path: PathBuf::from(name),
            size_bytes: 1,
            width: 1,
            height: 1,
            sha256: name.into(),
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
        let unsupported = |name: &str| UnsupportedFile {
            path: PathBuf::from(name),
            relative_path: PathBuf::from(name),
            size_bytes: 1,
        };
        assert!(
            check_unsupported_copy_collisions(
                &[image("trip.jpg")],
                &[unsupported("trip.avif")],
                "avif"
            )
            .is_err()
        );
        assert!(
            check_unsupported_copy_collisions(
                &[image("trip.jpg")],
                &[unsupported("trip.txt")],
                "avif"
            )
            .is_ok()
        );
    }

    #[test]
    fn legacy_sha256_conversion_state_validates_unmodified_and_rejects_modified_files() {
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("photo.avif");
        fs::write(&output, b"encoded-bytes").unwrap();
        let legacy_sha256 = sha256_file(&output).unwrap();

        let entry = ConversionStateEntry {
            source_sha256: "src".into(),
            output: output.clone(),
            action: "converted".into(),
            output_sha256: legacy_sha256.clone(),
            previous_output_sha256: None,
        };
        let artifact = TrackedArtifact {
            path: output.clone(),
            sha256: legacy_sha256,
            previous_sha256: None,
        };
        assert!(validate_entry_output_unmodified(&entry).is_ok());
        assert!(validate_tracked_artifact_unmodified(&artifact).is_ok());

        fs::write(&output, b"tampered-bytes").unwrap();
        assert!(validate_entry_output_unmodified(&entry).is_err());
        assert!(validate_tracked_artifact_unmodified(&artifact).is_err());
    }
}
