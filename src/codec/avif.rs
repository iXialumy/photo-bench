use super::{
    CodecAdapter, CodecKind, CodecSchema, EncoderInputMode, EncoderSeed, FidelityClass,
    ParameterRole, ParameterSchema, ParameterType, run_command, run_encoder_command,
    source_extension, step_percentage_quality_up,
};
use crate::tools::ToolPaths;
use anyhow::Result;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub struct AvifAdapter;

impl CodecAdapter for AvifAdapter {
    fn kind(&self) -> CodecKind {
        CodecKind::Avif
    }

    fn extension(&self) -> &'static str {
        "avif"
    }

    fn encoder_tool(&self) -> &'static str {
        "avifenc"
    }

    fn decoder_tool(&self) -> &'static str {
        "avifdec"
    }

    fn schema(&self) -> CodecSchema {
        CodecSchema {
            codec: CodecKind::Avif,
            encoder: "avifenc",
            decoder: "avifdec",
            parameters: vec![
                ParameterSchema {
                    name: "quality",
                    parameter_type: ParameterType::Integer { min: 0, max: 100 },
                    cli_flag: "-q",
                    role: ParameterRole::Quality,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "speed",
                    parameter_type: ParameterType::Integer { min: 0, max: 10 },
                    cli_flag: "-s",
                    role: ParameterRole::Effort,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "depth",
                    parameter_type: ParameterType::Enum {
                        variants: ["8", "10", "12"].into_iter().map(str::to_string).collect(),
                    },
                    cli_flag: "-d",
                    role: ParameterRole::Behavior,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "yuv",
                    parameter_type: ParameterType::Enum {
                        variants: ["444", "422", "420", "400"]
                            .into_iter()
                            .map(str::to_string)
                            .collect(),
                    },
                    cli_flag: "-y",
                    role: ParameterRole::Behavior,
                    user_overridable: true,
                },
            ],
        }
    }

    fn default_seeds(&self) -> Vec<EncoderSeed> {
        let mut seeds = Vec::new();
        for (fidelity, yuv) in [
            (FidelityClass::FullChroma, "444"),
            (FidelityClass::QuarterChroma, "420"),
        ] {
            for (speed, quality) in [(4, 85), (4, 96), (2, 90)] {
                seeds.push(EncoderSeed::new(
                    CodecKind::Avif,
                    fidelity,
                    [
                        ("depth", Value::from("10")),
                        ("yuv", Value::from(yuv)),
                        ("speed", Value::from(speed)),
                        ("quality", Value::from(quality)),
                    ],
                ));
            }
        }
        seeds
    }

    fn input_mode(&self, source: &Path) -> EncoderInputMode {
        if matches!(source_extension(source).as_str(), "jpg" | "jpeg") {
            EncoderInputMode::Direct
        } else {
            EncoderInputMode::CanonicalPng
        }
    }

    fn direct_input_preserves_orientation_metadata(&self) -> bool {
        false
    }

    fn bit_depth(&self, settings: &BTreeMap<String, Value>) -> u32 {
        settings
            .get("depth")
            .and_then(Value::as_str)
            .and_then(|depth| depth.parse().ok())
            .unwrap_or(8)
    }

    fn quality_axis(&self, settings: &BTreeMap<String, Value>) -> Option<f64> {
        settings.get("quality").and_then(Value::as_f64)
    }

    fn set_quality_goodness(&self, settings: &mut BTreeMap<String, Value>, goodness: f64) {
        let quality = goodness.round().clamp(0.0, 100.0) as i64;
        settings.insert("quality".to_string(), Value::from(quality));
    }

    fn step_quality_up(&self, seed: EncoderSeed) -> Option<EncoderSeed> {
        step_percentage_quality_up(seed, false)
    }

    fn effort_axis(&self, settings: &BTreeMap<String, Value>) -> Option<f64> {
        settings
            .get("speed")
            .and_then(Value::as_f64)
            .map(|speed| -speed)
    }

    fn encode(
        &self,
        seed: &EncoderSeed,
        input: &Path,
        output: &Path,
        tools: &ToolPaths,
    ) -> Result<Duration> {
        let mut command = Command::new(tools.get("avifenc")?);
        command
            .arg("-q")
            .arg(seed.settings.integer("quality").unwrap_or(90).to_string())
            .arg("-s")
            .arg(seed.settings.integer("speed").unwrap_or(4).to_string())
            .arg("-d")
            .arg(seed.settings.text("depth").unwrap_or("10"))
            .arg("-y")
            .arg(seed.settings.text("yuv").unwrap_or("444"))
            .arg("-j")
            .arg("1")
            .arg(input)
            .arg(output);
        run_encoder_command(command, output)
    }

    fn decode_to_png(&self, encoded: &Path, decoded_png: &Path, tools: &ToolPaths) -> Result<()> {
        run_command(
            Command::new(tools.get("avifdec")?)
                .arg("-d")
                .arg("16")
                .arg(encoded)
                .arg(decoded_png),
        )
    }
}
