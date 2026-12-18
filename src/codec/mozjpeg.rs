use super::{
    CodecAdapter, CodecKind, CodecSchema, EncoderInputMode, EncoderSeed, FidelityClass,
    ParameterRole, ParameterSchema, ParameterType, convert_image_to_png, run_command,
    run_encoder_command, step_percentage_quality_up, write_icc_sidecar,
};
use crate::input::InputImage;
use crate::tools::ToolPaths;
use anyhow::{Result, bail};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub struct MozJpegAdapter;

impl CodecAdapter for MozJpegAdapter {
    fn kind(&self) -> CodecKind {
        CodecKind::MozJpeg
    }

    fn extension(&self) -> &'static str {
        "jpg"
    }

    fn encoder_tool(&self) -> &'static str {
        "cjpeg"
    }

    fn decoder_tool(&self) -> &'static str {
        "djpeg"
    }

    fn schema(&self) -> CodecSchema {
        CodecSchema {
            codec: CodecKind::MozJpeg,
            encoder: "cjpeg",
            decoder: "djpeg",
            parameters: vec![
                ParameterSchema {
                    name: "quality",
                    parameter_type: ParameterType::Integer { min: 0, max: 100 },
                    cli_flag: "-quality",
                    role: ParameterRole::Quality,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "sample",
                    parameter_type: ParameterType::Enum {
                        variants: ["1x1", "2x1", "2x2"]
                            .into_iter()
                            .map(str::to_string)
                            .collect(),
                    },
                    cli_flag: "-sample",
                    role: ParameterRole::Behavior,
                    user_overridable: true,
                },
            ],
        }
    }

    fn default_seeds(&self) -> Vec<EncoderSeed> {
        let mut seeds = Vec::new();
        for (fidelity, sample) in [
            (FidelityClass::FullChroma, "1x1"),
            (FidelityClass::QuarterChroma, "2x2"),
        ] {
            for quality in [88, 94, 97] {
                seeds.push(EncoderSeed::new(
                    CodecKind::MozJpeg,
                    fidelity,
                    [
                        ("sample", Value::from(sample)),
                        ("quality", Value::from(quality)),
                    ],
                ));
            }
        }
        seeds
    }

    fn check_collection_eligibility(
        &self,
        _settings: &BTreeMap<String, Value>,
        images: &[InputImage],
    ) -> Result<()> {
        if images.iter().any(|image| image.has_alpha) {
            bail!("MozJPEG cannot preserve alpha transparency in this input collection");
        }
        Ok(())
    }

    fn input_mode(&self, _source: &Path) -> EncoderInputMode {
        EncoderInputMode::CanonicalPpm
    }

    fn decoded_output_needs_source_orientation(&self) -> bool {
        true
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

    fn effort_axis(&self, _settings: &BTreeMap<String, Value>) -> Option<f64> {
        Some(0.0)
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
        let mut command = Command::new(tools.get("cjpeg")?);
        if let Some(icc_path) = write_icc_sidecar(input, output)? {
            command.arg("-icc").arg(icc_path);
        }
        command
            .arg("-quality")
            .arg(seed.settings.integer("quality").unwrap_or(94).to_string())
            .arg("-sample")
            .arg(seed.settings.text("sample").unwrap_or("1x1"))
            .arg("-outfile")
            .arg(output)
            .arg(input);
        run_encoder_command(command, output)
    }

    fn decode_to_png(&self, encoded: &Path, decoded_png: &Path, tools: &ToolPaths) -> Result<()> {
        let ppm = decoded_png.with_extension("ppm");
        run_command(
            Command::new(tools.get("djpeg")?)
                .arg("-pnm")
                .arg("-outfile")
                .arg(&ppm)
                .arg(encoded),
        )?;
        convert_image_to_png(&ppm, decoded_png)?;
        let _ = fs::remove_file(ppm);
        Ok(())
    }
}
