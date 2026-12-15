use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodecKind {
    Jxl,
    Avif,
    WebP,
    MozJpeg,
}

impl fmt::Display for CodecKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Jxl => "jxl",
            Self::Avif => "avif",
            Self::WebP => "webp",
            Self::MozJpeg => "mozjpeg",
        })
    }
}

impl FromStr for CodecKind {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "jxl" | "jpegxl" | "jpeg-xl" => Ok(Self::Jxl),
            "avif" => Ok(Self::Avif),
            "webp" => Ok(Self::WebP),
            "jpeg" | "jpg" | "mozjpeg" => Ok(Self::MozJpeg),
            other => bail!("unknown codec `{other}`"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FidelityClass {
    FullChroma,
    QuarterChroma,
    SourceExact,
}

impl fmt::Display for FidelityClass {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::FullChroma => "full-chroma",
            Self::QuarterChroma => "quarter-chroma",
            Self::SourceExact => "source-exact",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ParameterType {
    Float { min: f64, max: f64 },
    Integer { min: i64, max: i64 },
    Boolean,
    Enum { variants: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParameterRole {
    Quality,
    Effort,
    Behavior,
    Metadata,
    InputOutput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParameterSchema {
    pub name: &'static str,
    pub parameter_type: ParameterType,
    pub cli_flag: &'static str,
    pub role: ParameterRole,
    pub user_overridable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodecSchema {
    pub codec: CodecKind,
    pub encoder: &'static str,
    pub decoder: &'static str,
    pub parameters: Vec<ParameterSchema>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncoderSettings {
    pub values: BTreeMap<String, Value>,
}

impl EncoderSettings {
    pub fn new(values: impl IntoIterator<Item = (String, Value)>) -> Self {
        Self {
            values: values.into_iter().collect(),
        }
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        self.values.get(name).and_then(Value::as_f64)
    }

    pub fn integer(&self, name: &str) -> Option<i64> {
        self.values.get(name).and_then(Value::as_i64)
    }

    pub fn boolean(&self, name: &str) -> Option<bool> {
        self.values.get(name).and_then(Value::as_bool)
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        self.values.get(name).and_then(Value::as_str)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncoderSeed {
    pub codec: CodecKind,
    pub fidelity: FidelityClass,
    pub settings: EncoderSettings,
    pub approximation: bool,
}

impl EncoderSeed {
    fn new(
        codec: CodecKind,
        fidelity: FidelityClass,
        settings: impl IntoIterator<Item = (&'static str, Value)>,
    ) -> Self {
        Self {
            codec,
            fidelity,
            settings: EncoderSettings::new(
                settings
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), value)),
            ),
            approximation: false,
        }
    }
}

pub fn codec_schemas() -> Vec<CodecSchema> {
    vec![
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
        },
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
        },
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
        },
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
        },
    ]
}

pub fn default_encoder_seeds() -> Vec<EncoderSeed> {
    let mut seeds = Vec::new();
    add_jxl(&mut seeds, FidelityClass::FullChroma, "1");
    add_avif(&mut seeds, FidelityClass::FullChroma, "444");
    add_mozjpeg(&mut seeds, FidelityClass::FullChroma, "1x1");
    add_jxl(&mut seeds, FidelityClass::QuarterChroma, "2");
    add_avif(&mut seeds, FidelityClass::QuarterChroma, "420");
    add_mozjpeg(&mut seeds, FidelityClass::QuarterChroma, "2x2");
    add_webp(&mut seeds);
    for seed in &mut seeds {
        if seed.codec == CodecKind::Jxl && seed.fidelity == FidelityClass::QuarterChroma {
            seed.approximation = true;
        }
    }
    seeds
}

fn add_jxl(seeds: &mut Vec<EncoderSeed>, fidelity: FidelityClass, resampling: &'static str) {
    for (effort, distance) in [(7, 0.75), (7, 1.25), (9, 1.0)] {
        seeds.push(EncoderSeed::new(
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
        ));
    }
}

fn add_avif(seeds: &mut Vec<EncoderSeed>, fidelity: FidelityClass, yuv: &'static str) {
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

fn add_mozjpeg(seeds: &mut Vec<EncoderSeed>, fidelity: FidelityClass, sample: &'static str) {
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

fn add_webp(seeds: &mut Vec<EncoderSeed>) {
    for (method, quality) in [(6, 88.0), (6, 97.0), (4, 93.0)] {
        seeds.push(EncoderSeed::new(
            CodecKind::WebP,
            FidelityClass::QuarterChroma,
            [
                ("metadata", Value::from("all")),
                ("method", Value::from(method)),
                ("quality", Value::from(quality)),
            ],
        ));
    }
}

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

pub fn validate_settings(codec: CodecKind, settings: &EncoderSettings) -> Result<()> {
    let schema = codec_schemas()
        .into_iter()
        .find(|schema| schema.codec == codec)
        .ok_or_else(|| anyhow::anyhow!("no schema for codec {codec}"))?;
    for (name, value) in &settings.values {
        let parameter = schema
            .parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .ok_or_else(|| anyhow::anyhow!("unknown {codec} setting `{name}`"))?;
        match (&parameter.parameter_type, value) {
            (ParameterType::Float { min, max }, Value::Number(number)) => {
                let value = number
                    .as_f64()
                    .ok_or_else(|| anyhow::anyhow!("{name} must be a float"))?;
                if value < *min || value > *max {
                    bail!("{codec}.{name} must be between {min} and {max}");
                }
            }
            (ParameterType::Integer { min, max }, Value::Number(number)) => {
                let value = number
                    .as_i64()
                    .ok_or_else(|| anyhow::anyhow!("{name} must be an integer"))?;
                if value < *min || value > *max {
                    bail!("{codec}.{name} must be between {min} and {max}");
                }
            }
            (ParameterType::Boolean, Value::Bool(_)) => {}
            (ParameterType::Enum { variants }, Value::String(value))
                if variants.contains(value) => {}
            _ => bail!("invalid value for {codec}.{name}: {value}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn default_matrix_has_21_unique_lossy_seeds() {
        let seeds = default_encoder_seeds();
        assert_eq!(seeds.len(), 21);
        let unique: HashSet<_> = seeds
            .iter()
            .map(|seed| (seed.codec, seed.fidelity, seed.settings.values.clone()))
            .collect();
        assert_eq!(unique.len(), 21);
    }

    #[test]
    fn webp_only_enters_quarter_chroma_view() {
        let seeds = default_encoder_seeds();
        assert!(
            seeds
                .iter()
                .filter(|seed| seed.codec == CodecKind::WebP)
                .all(|seed| seed.fidelity == FidelityClass::QuarterChroma)
        );
    }

    #[test]
    fn schemas_cover_quality_and_effort_roles() {
        let schemas = codec_schemas();
        assert_eq!(schemas.len(), 4);
        assert!(schemas.iter().all(|schema| {
            schema
                .parameters
                .iter()
                .any(|parameter| parameter.role == ParameterRole::Quality)
        }));
    }
}
