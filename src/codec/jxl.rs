use super::{
    CodecAdapter, CodecKind, CodecSchema, EncoderInputMode, EncoderSeed, FidelityClass,
    ParameterRole, ParameterSchema, ParameterType, format_number, is_jpeg_path, run_command,
    run_encoder_command, source_extension, write_icc_sidecar,
};
use crate::input::{InputImage, InputInventory};
use crate::tools::ToolPaths;
use anyhow::{Result, bail};
use image::ImageDecoder;
use moxcms::{ColorProfile, DataColorSpace, ToneReprCurve, Xyzd};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub struct JxlAdapter;

pub fn jpeg_xl_lossless_seed() -> EncoderSeed {
    EncoderSeed::new(
        CodecKind::Jxl,
        FidelityClass::SourceExact,
        [
            ("lossless_jpeg", Value::from(true)),
            ("container", Value::from(true)),
        ],
    )
}

impl CodecAdapter for JxlAdapter {
    fn kind(&self) -> CodecKind {
        CodecKind::Jxl
    }

    fn extension(&self) -> &'static str {
        "jxl"
    }

    fn encoder_tool(&self) -> &'static str {
        "cjxl"
    }

    fn decoder_tool(&self) -> &'static str {
        "djxl"
    }

    fn extra_conversion_tools(&self) -> &'static [&'static str] {
        &["jxlinfo"]
    }

    fn schema(&self) -> CodecSchema {
        CodecSchema {
            codec: CodecKind::Jxl,
            encoder: "cjxl",
            decoder: "djxl",
            parameters: vec![
                ParameterSchema {
                    name: "distance",
                    parameter_type: ParameterType::Float {
                        min: 0.0,
                        max: 25.0,
                    },
                    cli_flag: "-d",
                    role: ParameterRole::Quality,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "effort",
                    parameter_type: ParameterType::Integer { min: 1, max: 10 },
                    cli_flag: "-e",
                    role: ParameterRole::Effort,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "bit_depth",
                    parameter_type: ParameterType::Integer { min: 4, max: 32 },
                    cli_flag: "--override_bitdepth",
                    role: ParameterRole::Behavior,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "resampling",
                    parameter_type: ParameterType::Enum {
                        variants: ["-1", "1", "2", "4", "8"]
                            .into_iter()
                            .map(str::to_string)
                            .collect(),
                    },
                    cli_flag: "--resampling",
                    role: ParameterRole::Behavior,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "lossless_jpeg",
                    parameter_type: ParameterType::Boolean,
                    cli_flag: "--lossless_jpeg",
                    role: ParameterRole::Behavior,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "container",
                    parameter_type: ParameterType::Boolean,
                    cli_flag: "--container",
                    role: ParameterRole::Behavior,
                    user_overridable: true,
                },
            ],
        }
    }

    fn default_seeds(&self) -> Vec<EncoderSeed> {
        let mut seeds = Vec::new();
        for (fidelity, resampling, approximation) in [
            (FidelityClass::FullChroma, "1", false),
            (FidelityClass::QuarterChroma, "2", true),
        ] {
            for (effort, distance) in [(7, 0.75), (7, 1.25), (9, 1.0)] {
                let mut seed = EncoderSeed::new(
                    CodecKind::Jxl,
                    fidelity,
                    [
                        ("lossless_jpeg", Value::from(false)),
                        ("container", Value::from(true)),
                        ("distance", Value::from(distance)),
                        ("effort", Value::from(effort)),
                        ("resampling", Value::from(resampling)),
                        ("bit_depth", Value::from(10)),
                    ],
                );
                seed.approximation = approximation;
                seeds.push(seed);
            }
        }
        seeds
    }

    fn extra_eligible_seeds(&self, inventory: &InputInventory) -> Vec<EncoderSeed> {
        if !inventory.images.is_empty()
            && inventory
                .images
                .iter()
                .all(|image| is_jpeg_path(&image.path))
        {
            vec![jpeg_xl_lossless_seed()]
        } else {
            Vec::new()
        }
    }

    fn check_collection_eligibility(
        &self,
        settings: &BTreeMap<String, Value>,
        images: &[InputImage],
    ) -> Result<()> {
        if self.is_source_exact(settings) && images.iter().any(|image| !is_jpeg_path(&image.path)) {
            bail!("lossless JPEG XL transcoding requires a JPEG-only input collection");
        }
        Ok(())
    }

    fn input_mode(&self, source: &Path) -> EncoderInputMode {
        let extension = source_extension(source);
        let direct = matches!(extension.as_str(), "jpg" | "jpeg")
            || (extension.as_str() == "png"
                && !crate::input::png_needs_color_normalization(source));
        if direct {
            EncoderInputMode::Direct
        } else {
            EncoderInputMode::CanonicalPng
        }
    }

    fn bit_depth(&self, settings: &BTreeMap<String, Value>) -> u32 {
        if self.is_source_exact(settings) {
            return 8;
        }
        settings
            .get("bit_depth")
            .and_then(Value::as_u64)
            .and_then(|depth| u32::try_from(depth).ok())
            .unwrap_or(8)
    }

    fn is_source_exact(&self, settings: &BTreeMap<String, Value>) -> bool {
        settings.get("lossless_jpeg").and_then(Value::as_bool) == Some(true)
    }

    fn quality_axis(&self, settings: &BTreeMap<String, Value>) -> Option<f64> {
        settings.get("distance").and_then(Value::as_f64)
    }

    fn quality_goodness(&self, settings: &BTreeMap<String, Value>) -> Option<f64> {
        self.quality_axis(settings).map(|distance| -distance)
    }

    fn quality_goodness_bounds(&self) -> (f64, f64) {
        (-3.0, -0.1)
    }

    fn set_quality_goodness(&self, settings: &mut BTreeMap<String, Value>, goodness: f64) {
        let distance = ((-goodness) * 100.0).round() / 100.0;
        settings.insert("distance".to_string(), Value::from(distance));
    }

    fn step_quality_up(&self, mut seed: EncoderSeed) -> Option<EncoderSeed> {
        let current = self.quality_axis(&seed.settings.values)?;
        let next = (current * 0.85).max(0.1);
        if (next - current).abs() < 0.01 {
            return None;
        }
        let rounded = (next * 100.0).round() / 100.0;
        seed.settings
            .values
            .insert("distance".to_string(), Value::from(rounded));
        Some(seed)
    }

    fn effort_axis(&self, settings: &BTreeMap<String, Value>) -> Option<f64> {
        settings.get("effort").and_then(Value::as_f64)
    }

    fn encode(
        &self,
        seed: &EncoderSeed,
        input: &Path,
        output: &Path,
        tools: &ToolPaths,
    ) -> Result<Duration> {
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut command = Command::new(tools.get("cjxl")?);
        command.arg(input).arg(output).arg("--num_threads=1");
        if seed.settings.boolean("container") == Some(false) {
            if seed.settings.boolean("lossless_jpeg") == Some(true) {
                bail!(
                    "JPEG XL container=false cannot preserve lossless JPEG reconstruction metadata"
                );
            }
            command
                .arg("--container=0")
                .arg("-x")
                .arg("strip=exif")
                .arg("-x")
                .arg("strip=xmp");
        } else {
            command.arg("--container=1").arg("--compress_boxes=0");
        }
        if seed.settings.boolean("lossless_jpeg") == Some(true) {
            command.arg("--lossless_jpeg=1");
        }
        if let Some(icc_path) = write_icc_sidecar(input, output)? {
            command
                .arg("-x")
                .arg(format!("icc_pathname={}", icc_path.display()));
        }
        if seed.settings.boolean("lossless_jpeg") != Some(true) {
            command.arg("--lossless_jpeg=0");
            if let Some(distance) = seed.settings.number("distance") {
                command.arg("-d").arg(format_number(distance));
            }
            if let Some(effort) = seed.settings.integer("effort") {
                command.arg("-e").arg(effort.to_string());
            }
            if let Some(resampling) = seed.settings.text("resampling") {
                command.arg(format!("--resampling={resampling}"));
            }
            if let Some(bit_depth) = seed.settings.integer("bit_depth") {
                command.arg(format!("--override_bitdepth={bit_depth}"));
            }
        }
        run_encoder_command(command, output)
    }

    fn decode_to_png(&self, encoded: &Path, decoded_png: &Path, tools: &ToolPaths) -> Result<()> {
        run_command(
            Command::new(tools.get("djxl")?)
                .arg(encoded)
                .arg(decoded_png)
                .arg("--num_threads=1"),
        )
    }

    fn verify_color_profile(
        &self,
        source: &Path,
        output: &Path,
        source_tags: &HashMap<String, String>,
        _output_tags: &HashMap<String, String>,
        tools: &ToolPaths,
    ) -> Vec<String> {
        if source_tags.contains_key("ProfileDescription")
            && !jxl_color_profile_equivalent(
                self,
                source,
                output,
                source_tags.get("ProfileDescription"),
                tools,
            )
        {
            vec!["missing or changed color profile".to_string()]
        } else {
            Vec::new()
        }
    }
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
    adapter: &JxlAdapter,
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
    let decode_result = adapter
        .decode_to_png(output, &decoded, tools)
        .and_then(|()| super::copy_source_icc(source, &decoded));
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

fn temporary_verify_png() -> Result<PathBuf> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    Ok(crate::config::private_temp_dir()?.join(format!(
        "jxl-color-verify-{}.png",
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equivalent_encoded_icc_profiles_match_colorimetry() {
        let adobe = ColorProfile::new_adobe_rgb().encode().unwrap();
        let adobe_roundtrip = ColorProfile::new_adobe_rgb().encode().unwrap();
        let srgb = ColorProfile::new_srgb().encode().unwrap();
        assert!(icc_profiles_equivalent(&adobe, &adobe_roundtrip));
        assert!(!icc_profiles_equivalent(&adobe, &srgb));
    }
}
