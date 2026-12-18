use super::{
    CodecAdapter, CodecKind, CodecSchema, EncoderInputMode, EncoderSeed, FidelityClass,
    ParameterRole, ParameterSchema, ParameterType, format_number, run_command, run_encoder_command,
    source_extension, step_percentage_quality_up,
};
use crate::input::InputImage;
use crate::tools::ToolPaths;
use anyhow::{Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub struct WebPAdapter;

impl CodecAdapter for WebPAdapter {
    fn kind(&self) -> CodecKind {
        CodecKind::WebP
    }

    fn extension(&self) -> &'static str {
        "webp"
    }

    fn encoder_tool(&self) -> &'static str {
        "cwebp"
    }

    fn decoder_tool(&self) -> &'static str {
        "dwebp"
    }

    fn schema(&self) -> CodecSchema {
        CodecSchema {
            codec: CodecKind::WebP,
            encoder: "cwebp",
            decoder: "dwebp",
            parameters: vec![
                ParameterSchema {
                    name: "quality",
                    parameter_type: ParameterType::Float {
                        min: 0.0,
                        max: 100.0,
                    },
                    cli_flag: "-q",
                    role: ParameterRole::Quality,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "method",
                    parameter_type: ParameterType::Integer { min: 0, max: 6 },
                    cli_flag: "-m",
                    role: ParameterRole::Effort,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "metadata",
                    parameter_type: ParameterType::Enum {
                        variants: ["all", "none", "exif", "icc", "xmp"]
                            .into_iter()
                            .map(str::to_string)
                            .collect(),
                    },
                    cli_flag: "-metadata",
                    role: ParameterRole::Metadata,
                    user_overridable: true,
                },
            ],
        }
    }

    fn default_seeds(&self) -> Vec<EncoderSeed> {
        [(6, 88.0), (6, 97.0), (4, 93.0)]
            .into_iter()
            .map(|(method, quality)| {
                EncoderSeed::new(
                    CodecKind::WebP,
                    FidelityClass::QuarterChroma,
                    [
                        ("metadata", Value::from("all")),
                        ("method", Value::from(method)),
                        ("quality", Value::from(quality)),
                    ],
                )
            })
            .collect()
    }

    fn check_collection_eligibility(
        &self,
        _settings: &BTreeMap<String, Value>,
        images: &[InputImage],
    ) -> Result<()> {
        if images
            .iter()
            .any(|image| image.width > 16_383 || image.height > 16_383)
        {
            bail!("WebP cannot encode images larger than 16383 pixels in either dimension");
        }
        Ok(())
    }

    fn input_mode(&self, source: &Path) -> EncoderInputMode {
        let extension = source_extension(source);
        let direct = matches!(extension.as_str(), "jpg" | "jpeg" | "webp")
            || (extension.as_str() == "png"
                && !crate::input::png_needs_color_normalization(source));
        if direct {
            EncoderInputMode::Direct
        } else {
            EncoderInputMode::CanonicalPng
        }
    }

    fn decoded_output_needs_source_orientation(&self) -> bool {
        true
    }

    fn quality_axis(&self, settings: &BTreeMap<String, Value>) -> Option<f64> {
        settings.get("quality").and_then(Value::as_f64)
    }

    fn set_quality_goodness(&self, settings: &mut BTreeMap<String, Value>, goodness: f64) {
        let quality = (goodness * 100.0).round() / 100.0;
        settings.insert("quality".to_string(), Value::from(quality));
    }

    fn step_quality_up(&self, seed: EncoderSeed) -> Option<EncoderSeed> {
        step_percentage_quality_up(seed, true)
    }

    fn effort_axis(&self, settings: &BTreeMap<String, Value>) -> Option<f64> {
        settings.get("method").and_then(Value::as_f64)
    }

    fn encode(
        &self,
        seed: &EncoderSeed,
        input: &Path,
        output: &Path,
        tools: &ToolPaths,
    ) -> Result<Duration> {
        let mut command = Command::new(tools.get("cwebp")?);
        command
            .arg("-q")
            .arg(format_number(
                seed.settings.number("quality").unwrap_or(90.0),
            ))
            .arg("-m")
            .arg(seed.settings.integer("method").unwrap_or(4).to_string())
            .arg("-metadata")
            .arg(seed.settings.text("metadata").unwrap_or("all"))
            .arg(input)
            .arg("-o")
            .arg(output);
        run_encoder_command(command, output)
    }

    fn decode_to_png(&self, encoded: &Path, decoded_png: &Path, tools: &ToolPaths) -> Result<()> {
        run_command(
            Command::new(tools.get("dwebp")?)
                .arg(encoded)
                .arg("-o")
                .arg(decoded_png),
        )
    }
}
