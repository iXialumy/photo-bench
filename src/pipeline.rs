use crate::codec::{CodecKind, EncoderSeed};
use crate::input::write_canonical_png;
use crate::tools::ToolStatus;
use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageReader};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ToolPaths {
    paths: HashMap<String, PathBuf>,
}

impl ToolPaths {
    pub fn from_statuses(statuses: &[crate::tools::ToolStatus]) -> Self {
        Self {
            paths: statuses
                .iter()
                .filter_map(|status: &ToolStatus| {
                    status.path.clone().map(|path| (status.name.clone(), path))
                })
                .collect(),
        }
    }

    pub fn get(&self, name: &str) -> Result<&Path> {
        self.paths
            .get(name)
            .map(PathBuf::as_path)
            .ok_or_else(|| anyhow::anyhow!("required tool `{name}` is missing"))
    }
}

pub fn private_temp_dir() -> Result<PathBuf> {
    static DIRECTORY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    let mut cached = DIRECTORY
        .lock()
        .map_err(|_| anyhow::anyhow!("private temporary directory lock poisoned"))?;
    if let Some(directory) = cached.as_ref() {
        return Ok(directory.clone());
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let directory =
        std::env::temp_dir().join(format!("photo-bench-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    }
    *cached = Some(directory.clone());
    Ok(directory)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderInputMode {
    Direct,
    CanonicalPng,
    CanonicalPpm,
}

pub fn encoder_input_mode(codec: CodecKind, source: &Path) -> EncoderInputMode {
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let direct = match codec {
        CodecKind::Jxl => {
            matches!(extension.as_str(), "jpg" | "jpeg")
                || (extension.as_str() == "png"
                    && !crate::input::png_needs_color_normalization(source))
        }
        CodecKind::Avif => matches!(extension.as_str(), "jpg" | "jpeg"),
        CodecKind::WebP => {
            matches!(extension.as_str(), "jpg" | "jpeg" | "webp")
                || (extension.as_str() == "png"
                    && !crate::input::png_needs_color_normalization(source))
        }
        CodecKind::MozJpeg => false,
    };
    if direct {
        EncoderInputMode::Direct
    } else if codec == CodecKind::MozJpeg {
        EncoderInputMode::CanonicalPpm
    } else {
        EncoderInputMode::CanonicalPng
    }
}

pub fn prepare_intermediate(
    source: &Path,
    mode: EncoderInputMode,
    directory: &Path,
) -> Result<Option<PathBuf>> {
    prepare_intermediate_with_reference(source, None, mode, directory)
}

pub fn prepare_intermediate_with_reference(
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

fn write_ppm_from_image(source: &Path, destination: &Path) -> Result<()> {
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

fn write_icc_sidecar(input: &Path, output: &Path) -> Result<Option<PathBuf>> {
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

pub fn encode_image(
    seed: &EncoderSeed,
    input: &Path,
    output: &Path,
    tools: &ToolPaths,
) -> Result<Duration> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let started = Instant::now();
    let mut command = match seed.codec {
        CodecKind::Jxl => {
            let mut command = Command::new(tools.get("cjxl")?);
            command.arg(input).arg(output).arg("--num_threads=1");
            if seed.settings.boolean("container") == Some(false) {
                if seed.settings.boolean("lossless_jpeg") == Some(true) {
                    anyhow::bail!(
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
            command
        }
        CodecKind::Avif => {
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
            command
        }
        CodecKind::WebP => {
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
            command
        }
        CodecKind::MozJpeg => {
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
            command
        }
    };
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

pub fn decode_for_metric(
    codec: CodecKind,
    encoded: &Path,
    decoded_png: &Path,
    apply_source_orientation: bool,
    source: &Path,
    tools: &ToolPaths,
) -> Result<()> {
    if let Some(parent) = decoded_png.parent() {
        fs::create_dir_all(parent)?;
    }
    match codec {
        CodecKind::Jxl => {
            run(Command::new(tools.get("djxl")?)
                .arg(encoded)
                .arg(decoded_png)
                .arg("--num_threads=1"))?;
        }
        CodecKind::Avif => {
            run(Command::new(tools.get("avifdec")?)
                .arg("-d")
                .arg("16")
                .arg(encoded)
                .arg(decoded_png))?;
        }
        CodecKind::WebP => {
            run(Command::new(tools.get("dwebp")?)
                .arg(encoded)
                .arg("-o")
                .arg(decoded_png))?;
        }
        CodecKind::MozJpeg => {
            let ppm = decoded_png.with_extension("ppm");
            run(Command::new(tools.get("djpeg")?)
                .arg("-pnm")
                .arg("-outfile")
                .arg(&ppm)
                .arg(encoded))?;
            convert_image_to_png(&ppm, decoded_png)?;
            let _ = fs::remove_file(ppm);
        }
    }
    if apply_source_orientation {
        apply_source_orientation_to_png(source, decoded_png)?;
    }
    copy_source_icc(source, decoded_png)?;
    Ok(())
}

fn convert_image_to_png(source: &Path, destination: &Path) -> Result<()> {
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

fn run(command: &mut Command) -> Result<()> {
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

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        value.to_string()
    }
}

pub fn source_has_orientation_transform(source: &Path) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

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

        assert_eq!(
            encoder_input_mode(CodecKind::WebP, &source),
            EncoderInputMode::CanonicalPng
        );
        assert_eq!(
            encoder_input_mode(CodecKind::Jxl, &source),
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
        assert_eq!(
            encoder_input_mode(CodecKind::MozJpeg, Path::new("photo.jpg")),
            EncoderInputMode::CanonicalPpm
        );
        assert_eq!(
            encoder_input_mode(CodecKind::Jxl, Path::new("photo.jpg")),
            EncoderInputMode::Direct
        );
        assert_eq!(
            encoder_input_mode(CodecKind::Avif, Path::new("image.avif")),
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
