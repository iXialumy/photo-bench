mod avif;
mod jxl;
mod mozjpeg;
mod webp;

use crate::input::{InputImage, InputInventory, write_canonical_png};
use crate::tools::ToolPaths;
use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageReader};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::{Duration, Instant};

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
    pub(crate) fn new(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderInputMode {
    Direct,
    CanonicalPng,
    CanonicalPpm,
}

pub trait CodecAdapter: Send + Sync {
    fn kind(&self) -> CodecKind;
    fn extension(&self) -> &'static str;
    fn encoder_tool(&self) -> &'static str;
    fn decoder_tool(&self) -> &'static str;
    fn extra_conversion_tools(&self) -> &'static [&'static str] {
        &[]
    }

    fn schema(&self) -> CodecSchema;
    fn default_seeds(&self) -> Vec<EncoderSeed>;

    fn extra_eligible_seeds(&self, _inventory: &InputInventory) -> Vec<EncoderSeed> {
        Vec::new()
    }

    fn check_collection_eligibility(
        &self,
        _settings: &BTreeMap<String, Value>,
        _images: &[InputImage],
    ) -> Result<()> {
        Ok(())
    }

    fn input_mode(&self, source: &Path) -> EncoderInputMode;

    fn direct_input_preserves_orientation_metadata(&self) -> bool {
        true
    }

    fn decoded_output_needs_source_orientation(&self) -> bool {
        false
    }

    fn bit_depth(&self, _settings: &BTreeMap<String, Value>) -> u32 {
        8
    }

    fn is_source_exact(&self, _settings: &BTreeMap<String, Value>) -> bool {
        false
    }

    fn quality_axis(&self, settings: &BTreeMap<String, Value>) -> Option<f64>;

    fn quality_goodness(&self, settings: &BTreeMap<String, Value>) -> Option<f64> {
        self.quality_axis(settings)
    }

    fn quality_goodness_bounds(&self) -> (f64, f64) {
        (50.0, 100.0)
    }

    fn set_quality_goodness(&self, settings: &mut BTreeMap<String, Value>, goodness: f64);

    fn step_quality_up(&self, seed: EncoderSeed) -> Option<EncoderSeed>;

    fn effort_axis(&self, settings: &BTreeMap<String, Value>) -> Option<f64>;

    fn encode(
        &self,
        seed: &EncoderSeed,
        input: &Path,
        output: &Path,
        tools: &ToolPaths,
    ) -> Result<Duration>;

    fn decode_to_png(&self, encoded: &Path, decoded_png: &Path, tools: &ToolPaths) -> Result<()>;

    fn verify_color_profile(
        &self,
        _source: &Path,
        _output: &Path,
        source_tags: &HashMap<String, String>,
        output_tags: &HashMap<String, String>,
        _tools: &ToolPaths,
    ) -> Vec<String> {
        default_color_profile_warnings(source_tags, output_tags)
    }
}

pub struct CodecRegistry {
    adapters: BTreeMap<CodecKind, Box<dyn CodecAdapter>>,
}

impl Default for CodecRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl CodecRegistry {
    pub fn builtin() -> Self {
        Self::from_adapters(vec![
            Box::new(jxl::JxlAdapter),
            Box::new(avif::AvifAdapter),
            Box::new(webp::WebPAdapter),
            Box::new(mozjpeg::MozJpegAdapter),
        ])
    }

    pub fn from_adapters(adapters: Vec<Box<dyn CodecAdapter>>) -> Self {
        let mut map = BTreeMap::new();
        for adapter in adapters {
            map.insert(adapter.kind(), adapter);
        }
        Self { adapters: map }
    }

    pub fn get(&self, kind: CodecKind) -> Result<&dyn CodecAdapter> {
        self.adapters
            .get(&kind)
            .map(Box::as_ref)
            .ok_or_else(|| anyhow::anyhow!("no adapter registered for codec {kind}"))
    }

    pub fn schemas(&self) -> Vec<CodecSchema> {
        self.adapters
            .values()
            .map(|adapter| adapter.schema())
            .collect()
    }

    pub fn default_seeds(&self) -> Vec<EncoderSeed> {
        let mut seeds = Vec::new();
        for adapter in self.adapters.values() {
            seeds.extend(adapter.default_seeds());
        }
        seeds
    }

    pub fn validate_settings(&self, codec: CodecKind, settings: &EncoderSettings) -> Result<()> {
        let schema = self.get(codec)?.schema();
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

    pub fn encode_from_source(
        &self,
        seed: &EncoderSeed,
        source: &Path,
        reference: Option<&Path>,
        workdir: &Path,
        output: &Path,
        tools: &ToolPaths,
    ) -> Result<(Duration, EncoderInputMode)> {
        let adapter = self.get(seed.codec)?;
        let mode = adapter.input_mode(source);
        let intermediate = prepare_intermediate_with_reference(source, reference, mode, workdir)?;
        let encoder_input = intermediate.as_deref().unwrap_or(source);
        let elapsed = adapter.encode(seed, encoder_input, output, tools)?;
        Ok((elapsed, mode))
    }

    pub fn decode_for_metric(
        &self,
        codec: CodecKind,
        encoded: &Path,
        decoded_png: &Path,
        mode: EncoderInputMode,
        source: &Path,
        tools: &ToolPaths,
    ) -> Result<()> {
        let adapter = self.get(codec)?;
        if let Some(parent) = decoded_png.parent() {
            fs::create_dir_all(parent)?;
        }
        adapter.decode_to_png(encoded, decoded_png, tools)?;
        let apply_orientation = mode == EncoderInputMode::Direct
            && adapter.decoded_output_needs_source_orientation()
            && source_has_orientation_transform(source);
        if apply_orientation {
            apply_source_orientation_to_png(source, decoded_png)?;
        }
        copy_source_icc(source, decoded_png)?;
        Ok(())
    }
}

pub fn codec_schemas() -> Vec<CodecSchema> {
    CodecRegistry::builtin().schemas()
}

pub fn default_encoder_seeds() -> Vec<EncoderSeed> {
    CodecRegistry::builtin().default_seeds()
}

pub fn jpeg_xl_lossless_seed() -> EncoderSeed {
    jxl::jpeg_xl_lossless_seed()
}

pub fn validate_settings(codec: CodecKind, settings: &EncoderSettings) -> Result<()> {
    CodecRegistry::builtin().validate_settings(codec, settings)
}

pub fn default_color_profile_warnings(
    source_tags: &HashMap<String, String>,
    output_tags: &HashMap<String, String>,
) -> Vec<String> {
    let mut warnings = Vec::new();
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
    warnings
}

pub(crate) fn source_extension(source: &Path) -> String {
    source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(crate) fn is_jpeg_path(path: &Path) -> bool {
    matches!(source_extension(path).as_str(), "jpg" | "jpeg")
}

pub(crate) fn prepare_intermediate_with_reference(
    source: &Path,
    reference: Option<&Path>,
    mode: EncoderInputMode,
    directory: &Path,
) -> Result<Option<PathBuf>> {
    match mode {
        EncoderInputMode::Direct => Ok(None),
        EncoderInputMode::CanonicalPng => {
            if let Some(reference) = reference {
                return Ok(Some(reference.to_path_buf()));
            }
            let output = directory.join("canonical.png");
            write_canonical_png(source, &output)?;
            Ok(Some(output))
        }
        EncoderInputMode::CanonicalPpm => {
            let png = directory.join("canonical.png");
            if let Some(reference) = reference {
                if fs::hard_link(reference, &png).is_err() {
                    fs::copy(reference, &png)?;
                }
            } else {
                write_canonical_png(source, &png)?;
            }
            let output = directory.join("canonical.ppm");
            write_ppm_from_image(&png, &output)?;
            Ok(Some(output))
        }
    }
}

pub(crate) fn write_ppm_from_image(source: &Path, destination: &Path) -> Result<()> {
    use std::io::Write;
    let image = image::open(source)?;
    let mut writer = std::io::BufWriter::new(fs::File::create(destination)?);
    if matches!(image.color(), image::ColorType::L8 | image::ColorType::L16) {
        let image = image.to_luma8();
        write!(writer, "P5\n{} {}\n255\n", image.width(), image.height())?;
        writer.write_all(image.as_raw())?;
    } else {
        let image = image.to_rgb8();
        write!(writer, "P6\n{} {}\n255\n", image.width(), image.height())?;
        writer.write_all(image.as_raw())?;
    }
    writer.flush()?;
    Ok(())
}

pub(crate) fn write_icc_sidecar(input: &Path, output: &Path) -> Result<Option<PathBuf>> {
    let icc_input = if input
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("ppm"))
    {
        input.with_extension("png")
    } else {
        input.to_path_buf()
    };
    let Ok(reader) = ImageReader::open(&icc_input) else {
        return Ok(None);
    };
    let Ok(mut decoder) = reader.into_decoder() else {
        return Ok(None);
    };
    let Ok(Some(icc)) = decoder.icc_profile() else {
        return Ok(None);
    };
    let icc_path = output.with_extension("icc");
    fs::write(&icc_path, icc)?;
    Ok(Some(icc_path))
}

pub(crate) fn run_encoder_command(mut command: Command, output: &Path) -> Result<Duration> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let started = Instant::now();
    let output_result = command
        .output()
        .with_context(|| format!("running {command:?}"))?;
    if !output_result.status.success() {
        bail!(
            "encoder {:?} failed: {}{}",
            command,
            String::from_utf8_lossy(&output_result.stdout),
            String::from_utf8_lossy(&output_result.stderr)
        );
    }
    if !output.is_file() {
        bail!("encoder {:?} did not create {}", command, output.display());
    }
    Ok(started.elapsed())
}

pub(crate) fn run_command(command: &mut Command) -> Result<()> {
    let output = command
        .output()
        .with_context(|| format!("running {command:?}"))?;
    if !output.status.success() {
        bail!(
            "{:?} failed: {}{}",
            command,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

pub(crate) fn format_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        value.to_string()
    }
}

pub(crate) fn convert_image_to_png(source: &Path, destination: &Path) -> Result<()> {
    let image = image::open(source)?;
    write_png(&image, destination, None)
}

fn apply_source_orientation_to_png(source: &Path, png: &Path) -> Result<()> {
    let mut decoder = ImageReader::open(source)?.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = image::open(png)?;
    image.apply_orientation(orientation);
    write_png(&image, png, None)
}

fn copy_source_icc(source: &Path, png: &Path) -> Result<()> {
    let icc = if source
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("avif"))
    {
        crate::input::decode_source_image(source)?.1
    } else {
        let mut source_decoder = ImageReader::open(source)?.into_decoder()?;
        source_decoder.icc_profile()?
    };
    let Some(icc) = icc else {
        return Ok(());
    };
    let mut png_decoder = ImageReader::open(png)?.into_decoder()?;
    if png_decoder.icc_profile()?.is_some() {
        return Ok(());
    }
    let image = image::open(png)?;
    write_png(&image, png, Some(icc))
}

fn write_png(image: &DynamicImage, destination: &Path, icc: Option<Vec<u8>>) -> Result<()> {
    let file = fs::File::create(destination)?;
    let mut encoder = image::codecs::png::PngEncoder::new(file);
    if let Some(profile) = icc {
        let _ = encoder.set_icc_profile(profile);
    }
    encoder.write_image(
        image.as_bytes(),
        image.width(),
        image.height(),
        image.color().into(),
    )?;
    Ok(())
}

pub(crate) fn source_has_orientation_transform(source: &Path) -> bool {
    let Ok(reader) = ImageReader::open(source) else {
        return false;
    };
    let Ok(mut decoder) = reader.into_decoder() else {
        return false;
    };
    decoder
        .orientation()
        .is_ok_and(|orientation| orientation != image::metadata::Orientation::NoTransforms)
}

pub(crate) fn step_percentage_quality_up(
    mut seed: EncoderSeed,
    as_float: bool,
) -> Option<EncoderSeed> {
    let current = seed
        .settings
        .values
        .get("quality")
        .and_then(Value::as_f64)?;
    let next = (current + (100.0 - current) * 0.5).min(100.0);
    if (next - current).abs() < 0.01 {
        return None;
    }
    let value = if as_float {
        Value::from((next * 100.0).round() / 100.0)
    } else {
        Value::from(next.round().clamp(0.0, 100.0) as i64)
    };
    seed.settings.values.insert("quality".to_string(), value);
    Some(seed)
}

#[cfg(test)]
pub(crate) struct FakeCodecAdapter {
    pub kind: CodecKind,
    pub extension: &'static str,
    pub source_exact: bool,
    pub reject_alpha: bool,
    pub pad_output_bytes: usize,
    pub seeds: Vec<EncoderSeed>,
}

#[cfg(test)]
impl FakeCodecAdapter {
    pub(crate) fn new(kind: CodecKind, extension: &'static str) -> Self {
        Self {
            kind,
            extension,
            source_exact: false,
            reject_alpha: false,
            pad_output_bytes: 0,
            seeds: vec![EncoderSeed::new(
                kind,
                FidelityClass::FullChroma,
                [("quality", Value::from(90))],
            )],
        }
    }
}

#[cfg(test)]
impl CodecAdapter for FakeCodecAdapter {
    fn kind(&self) -> CodecKind {
        self.kind
    }

    fn extension(&self) -> &'static str {
        self.extension
    }

    fn encoder_tool(&self) -> &'static str {
        "fake-enc"
    }

    fn decoder_tool(&self) -> &'static str {
        "fake-dec"
    }

    fn schema(&self) -> CodecSchema {
        CodecSchema {
            codec: self.kind,
            encoder: "fake-enc",
            decoder: "fake-dec",
            parameters: vec![
                ParameterSchema {
                    name: "quality",
                    parameter_type: ParameterType::Integer { min: 0, max: 100 },
                    cli_flag: "-q",
                    role: ParameterRole::Quality,
                    user_overridable: true,
                },
                ParameterSchema {
                    name: "size_hint",
                    parameter_type: ParameterType::Integer {
                        min: 0,
                        max: 1_000_000,
                    },
                    cli_flag: "--size-hint",
                    role: ParameterRole::Behavior,
                    user_overridable: true,
                },
            ],
        }
    }

    fn default_seeds(&self) -> Vec<EncoderSeed> {
        self.seeds.clone()
    }

    fn check_collection_eligibility(
        &self,
        _settings: &BTreeMap<String, Value>,
        images: &[InputImage],
    ) -> Result<()> {
        if self.reject_alpha && images.iter().any(|image| image.has_alpha) {
            bail!("fake adapter rejects alpha");
        }
        Ok(())
    }

    fn input_mode(&self, _source: &Path) -> EncoderInputMode {
        EncoderInputMode::Direct
    }

    fn is_source_exact(&self, _settings: &BTreeMap<String, Value>) -> bool {
        self.source_exact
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
        _tools: &ToolPaths,
    ) -> Result<Duration> {
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        let extra = seed
            .settings
            .integer("size_hint")
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(self.pad_output_bytes);
        if extra == 0 {
            // Re-encode as a compact 1-channel-equivalent or minimal PNG of the same dimensions
            // so tests can observe size reduction against uncompressed/large inputs.
            let decoded = image::open(input)?;
            write_png(&decoded, output, None)?;
        } else {
            let mut bytes = fs::read(input)?;
            bytes.extend(std::iter::repeat_n(0u8, extra));
            fs::write(output, bytes)?;
        }
        Ok(Duration::from_millis(5))
    }

    fn decode_to_png(&self, encoded: &Path, decoded_png: &Path, _tools: &ToolPaths) -> Result<()> {
        if let Some(parent) = decoded_png.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(encoded, decoded_png)?;
        Ok(())
    }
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

    #[test]
    fn gamma_pngs_require_normalized_intermediate_input() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("gamma.png");
        let file = std::fs::File::create(&source).unwrap();
        let mut encoder = png::Encoder::new(file, 8, 8);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_gamma(png::ScaledFloat::from_scaled(100_000));
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[128; 8 * 8 * 3]).unwrap();
        drop(writer);

        let registry = CodecRegistry::builtin();
        assert_eq!(
            registry.get(CodecKind::WebP).unwrap().input_mode(&source),
            EncoderInputMode::CanonicalPng
        );
        assert_eq!(
            registry.get(CodecKind::Jxl).unwrap().input_mode(&source),
            EncoderInputMode::CanonicalPng
        );
    }

    #[test]
    fn grayscale_images_stay_grayscale_for_mozjpeg() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("gray.png");
        let output = directory.path().join("gray.ppm");
        let file = std::fs::File::create(&source).unwrap();
        let mut encoder = png::Encoder::new(file, 2, 1);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[17, 229]).unwrap();
        drop(writer);

        write_ppm_from_image(&source, &output).unwrap();
        let bytes = std::fs::read(&output).unwrap();
        assert!(bytes.starts_with(b"P5\n2 1\n255\n"));
        assert_eq!(&bytes[bytes.len() - 2..], &[17, 229]);
    }

    #[test]
    fn mozjpeg_requires_intermediate_input() {
        let registry = CodecRegistry::builtin();
        assert_eq!(
            registry
                .get(CodecKind::MozJpeg)
                .unwrap()
                .input_mode(Path::new("photo.jpg")),
            EncoderInputMode::CanonicalPpm
        );
        assert_eq!(
            registry
                .get(CodecKind::Jxl)
                .unwrap()
                .input_mode(Path::new("photo.jpg")),
            EncoderInputMode::Direct
        );
        assert_eq!(
            registry
                .get(CodecKind::Avif)
                .unwrap()
                .input_mode(Path::new("image.avif")),
            EncoderInputMode::CanonicalPng
        );
    }

    #[test]
    fn canonical_intermediate_reuses_existing_reference_png() {
        let directory = tempfile::tempdir().unwrap();
        let reference = directory.path().join("reference.png");
        let file = std::fs::File::create(&reference).unwrap();
        let mut encoder = png::Encoder::new(file, 2, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[10, 20, 30, 40, 50, 60]).unwrap();
        drop(writer);

        let variant = directory.path().join("variant");
        fs::create_dir_all(&variant).unwrap();
        let missing_source = directory.path().join("missing.jpg");

        let png_input = prepare_intermediate_with_reference(
            &missing_source,
            Some(&reference),
            EncoderInputMode::CanonicalPng,
            &variant,
        )
        .unwrap();
        assert_eq!(png_input.as_deref(), Some(reference.as_path()));

        let ppm_input = prepare_intermediate_with_reference(
            &missing_source,
            Some(&reference),
            EncoderInputMode::CanonicalPpm,
            &variant,
        )
        .unwrap()
        .unwrap();
        assert!(ppm_input.is_file());
        assert!(ppm_input.with_extension("png").is_file());
    }
}
