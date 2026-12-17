use crate::progress::{Progress, format_duration};
use anyhow::{Context, Result, bail};
use image::{
    DynamicImage, ExtendedColorType, ImageBuffer, ImageDecoder, ImageEncoder, ImageReader,
};
use moxcms::{
    Chromaticity, CicpColorPrimaries, CicpProfile, ColorPrimaries, ColorProfile, Layout,
    MatrixCoefficients, TransferCharacteristics, TransformOptions, XyY, curve_from_gamma,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use walkdir::WalkDir;

const SCAN_TEMPLATE: &str =
    "{spinner} scanning [{wide_bar}] {pos}/{len} files  {photo_rate}  eta {avg_eta}  {elapsed}";

pub const SUPPORTED_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "avif", "tif", "tiff"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualStats {
    pub brightness: f64,
    pub contrast: f64,
    pub edge_density: f64,
    pub colorfulness: f64,
    pub entropy: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputImage {
    pub path: PathBuf,
    pub relative_path: PathBuf,
    pub size_bytes: u64,
    pub width: u32,
    pub height: u32,
    pub sha256: String,
    pub stats: VisualStats,
    pub chroma: Option<String>,
    pub has_alpha: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnsupportedFile {
    pub path: PathBuf,
    pub relative_path: PathBuf,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct InputInventory {
    pub images: Vec<InputImage>,
    pub unsupported: Vec<UnsupportedFile>,
    pub sidecars: Vec<UnsupportedFile>,
}

pub fn scan_collection(root: &Path) -> Result<InputInventory> {
    scan_collection_excluding(root, &[])
}

pub fn scan_collection_excluding(
    root: &Path,
    excluded_roots: &[PathBuf],
) -> Result<InputInventory> {
    scan_collection_with_progress(root, excluded_roots, &Progress::off())
}

pub fn scan_collection_with_progress(
    root: &Path,
    excluded_roots: &[PathBuf],
    progress: &Progress,
) -> Result<InputInventory> {
    if !root.is_dir() {
        bail!("input directory {} does not exist", root.display());
    }
    let started = Instant::now();
    let discovery = progress.spinner("discovering files...");
    let mut images = Vec::new();
    let mut unsupported = Vec::new();
    let mut sidecars = Vec::new();
    let mut paths = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file() {
            let path = entry.path();
            if path.canonicalize().ok().is_some_and(|canonical| {
                excluded_roots
                    .iter()
                    .any(|excluded| canonical.starts_with(excluded))
            }) {
                continue;
            }
            paths.push(path.to_path_buf());
            if paths.len() % 64 == 0 {
                discovery.set_message(format!("discovering files ({})...", paths.len()));
            }
        }
    }
    discovery.finish_and_clear();
    paths.sort();
    let total_files = paths.len() as u64;
    let bar = progress.bar(total_files, SCAN_TEMPLATE);
    let mut reported_decile = 0u64;
    for (index, path) in paths.into_iter().enumerate() {
        let relative_path = path.strip_prefix(root)?.to_path_buf();
        let size_bytes = fs::metadata(&path)?.len();
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if SUPPORTED_EXTENSIONS.contains(&extension.as_str()) {
            match inspect_image(&path, relative_path.clone(), size_bytes) {
                Ok(image) => images.push(image),
                Err(_error) => unsupported.push(UnsupportedFile {
                    path: path.clone(),
                    relative_path,
                    size_bytes,
                }),
            }
        } else if extension == "xmp" {
            sidecars.push(UnsupportedFile {
                path,
                relative_path,
                size_bytes,
            });
        } else {
            unsupported.push(UnsupportedFile {
                path,
                relative_path,
                size_bytes,
            });
        }
        bar.inc(1);
        if total_files > 0 && progress.shows_lines_only() {
            let done = (index + 1) as u64;
            let decile = done * 10 / total_files;
            if decile > reported_decile {
                reported_decile = decile;
                progress.log(format!(
                    "scanning {}%  {done}/{total_files} files",
                    decile * 10
                ));
            }
        }
    }
    bar.finish_and_clear();
    progress.log(format!(
        "✓ scan  {} images  {}",
        images.len(),
        format_duration(started.elapsed())
    ));
    Ok(InputInventory {
        images,
        unsupported,
        sidecars,
    })
}

#[derive(Debug, Clone, Copy)]
struct PngColorMetadata {
    gamma_scaled: Option<u32>,
    chromaticities: Option<png::SourceChromaticities>,
    cicp: Option<png::CodingIndependentCodePoints>,
    srgb: bool,
    has_icc: bool,
}

impl PngColorMetadata {
    fn requires_normalization(self) -> bool {
        if self.has_icc || self.srgb {
            return false;
        }
        if let Some(cicp) = self.cicp {
            return !(cicp.color_primaries == 1
                && cicp.transfer_function == 13
                && cicp.matrix_coefficients == 0
                && cicp.is_video_full_range_image);
        }
        let has_gamma = self.gamma_scaled.is_some();
        let nonstandard_chromaticities = self.chromaticities.is_some_and(|chromaticities| {
            !scaled_point_eq(chromaticities.white, (31_270, 32_900))
                || !scaled_point_eq(chromaticities.red, (64_000, 33_000))
                || !scaled_point_eq(chromaticities.green, (30_000, 60_000))
                || !scaled_point_eq(chromaticities.blue, (15_000, 6_000))
        });
        has_gamma || nonstandard_chromaticities
    }
}

fn scaled_point_eq(actual: (png::ScaledFloat, png::ScaledFloat), expected: (u32, u32)) -> bool {
    actual.0.into_scaled() == expected.0 && actual.1.into_scaled() == expected.1
}

fn png_color_metadata(path: &Path) -> Result<Option<PngColorMetadata>> {
    if !path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
    {
        return Ok(None);
    }
    let file = fs::File::open(path)
        .with_context(|| format!("opening PNG color metadata {}", path.display()))?;
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_ignore_text_chunk(true);
    let reader = decoder
        .read_info()
        .with_context(|| format!("reading PNG color metadata {}", path.display()))?;
    let info = reader.info();
    Ok(Some(PngColorMetadata {
        gamma_scaled: info.gamma().map(png::ScaledFloat::into_scaled),
        chromaticities: info.chromaticities(),
        cicp: info.coding_independent_code_points,
        srgb: info.srgb.is_some(),
        has_icc: info.icc_profile.is_some(),
    }))
}

pub(crate) fn png_needs_color_normalization(path: &Path) -> bool {
    png_color_metadata(path)
        .ok()
        .flatten()
        .is_some_and(PngColorMetadata::requires_normalization)
}

fn chromaticity(point: (png::ScaledFloat, png::ScaledFloat)) -> Chromaticity {
    Chromaticity::new(point.0.into_value(), point.1.into_value())
}

fn validate_chromaticity(
    label: &str,
    point: (png::ScaledFloat, png::ScaledFloat),
    require_positive_y: bool,
) -> Result<()> {
    let x = point.0.into_value();
    let y = point.1.into_value();
    if !x.is_finite()
        || !y.is_finite()
        || x < 0.0
        || y < 0.0
        || x + y > 1.000_001
        || (require_positive_y && y == 0.0)
    {
        bail!("invalid PNG {label} chromaticity ({x}, {y})");
    }
    Ok(())
}

fn png_source_profile(metadata: PngColorMetadata) -> Result<ColorProfile> {
    if let Some(cicp) = metadata.cicp {
        if cicp.matrix_coefficients != 0 {
            bail!(
                "unsupported PNG cICP matrix coefficients {}",
                cicp.matrix_coefficients
            );
        }
        let color_primaries = CicpColorPrimaries::try_from(cicp.color_primaries)
            .map_err(|error| anyhow::anyhow!("unsupported PNG cICP primaries: {error}"))?;
        let transfer_characteristics = TransferCharacteristics::try_from(cicp.transfer_function)
            .map_err(|error| anyhow::anyhow!("unsupported PNG cICP transfer: {error}"))?;
        let matrix_coefficients = MatrixCoefficients::try_from(cicp.matrix_coefficients)
            .map_err(|error| anyhow::anyhow!("unsupported PNG cICP matrix: {error}"))?;
        let profile = ColorProfile::new_from_cicp(CicpProfile {
            color_primaries,
            transfer_characteristics,
            matrix_coefficients,
            full_range: cicp.is_video_full_range_image,
        });
        if profile.cicp.is_none() || profile.red_trc.is_none() {
            bail!(
                "unsupported PNG cICP color space {}/{}/{}",
                cicp.color_primaries,
                cicp.transfer_function,
                cicp.matrix_coefficients
            );
        }
        return Ok(profile);
    }
    let mut profile = ColorProfile::new_srgb();
    if let Some(chromaticities) = metadata.chromaticities {
        validate_chromaticity("white point", chromaticities.white, true)?;
        validate_chromaticity("red primary", chromaticities.red, false)?;
        validate_chromaticity("green primary", chromaticities.green, false)?;
        validate_chromaticity("blue primary", chromaticities.blue, false)?;
        let white = chromaticities.white;
        profile.update_rgb_colorimetry(
            XyY {
                x: f64::from(white.0.into_value()),
                y: f64::from(white.1.into_value()),
                yb: 1.0,
            },
            ColorPrimaries {
                red: chromaticity(chromaticities.red),
                green: chromaticity(chromaticities.green),
                blue: chromaticity(chromaticities.blue),
            },
        );
    }
    if let Some(gamma_scaled) = metadata.gamma_scaled {
        let png_gamma = gamma_scaled as f32 / 100_000.0;
        if !(png_gamma.is_finite() && png_gamma > 0.0) {
            bail!("invalid PNG gamma value {gamma_scaled}");
        }
        let curve = curve_from_gamma(1.0 / png_gamma);
        profile.red_trc = Some(curve.clone());
        profile.green_trc = Some(curve.clone());
        profile.blue_trc = Some(curve);
        profile.cicp = None;
    }
    Ok(profile)
}

fn srgb_icc_profile() -> Result<Vec<u8>> {
    ColorProfile::new_srgb()
        .encode()
        .context("encoding canonical sRGB ICC profile")
}

fn expand_narrow_range_samples(samples: &mut [u16], stride: usize, source_16bit: bool) {
    let scale = if source_16bit { 256.0 } else { 257.0 };
    let black = 16.0 * scale;
    let white = 235.0 * scale;
    for pixel in samples.chunks_exact_mut(stride) {
        for sample in &mut pixel[..3] {
            let expanded = (*sample as f32 - black) * (65535.0 / (white - black));
            *sample = expanded.round().clamp(0.0, 65535.0) as u16;
        }
    }
}

fn normalize_png_color(image: &DynamicImage, metadata: PngColorMetadata) -> Result<DynamicImage> {
    let source_profile = png_source_profile(metadata)?;
    let destination_profile = ColorProfile::new_srgb();
    let options = TransformOptions::default();
    let (width, height) = (image.width(), image.height());
    let narrow_range = metadata
        .cicp
        .is_some_and(|cicp| !cicp.is_video_full_range_image);
    let source_16bit = matches!(
        image.color(),
        image::ColorType::L16
            | image::ColorType::La16
            | image::ColorType::Rgb16
            | image::ColorType::Rgba16
    );
    if image.color().has_alpha() {
        let mut source = image.to_rgba16();
        if narrow_range {
            expand_narrow_range_samples(source.as_mut(), 4, source_16bit);
        }
        let mut destination = vec![0; source.as_raw().len()];
        source_profile
            .create_transform_16bit(Layout::Rgba, &destination_profile, Layout::Rgba, options)?
            .transform(source.as_raw(), &mut destination)
            .context("transforming PNG color to sRGB")?;
        ImageBuffer::from_raw(width, height, destination)
            .map(DynamicImage::ImageRgba16)
            .context("creating normalized 16-bit RGBA image")
    } else {
        let mut source = image.to_rgb16();
        if narrow_range {
            expand_narrow_range_samples(source.as_mut(), 3, source_16bit);
        }
        let mut destination = vec![0; source.as_raw().len()];
        source_profile
            .create_transform_16bit(Layout::Rgb, &destination_profile, Layout::Rgb, options)?
            .transform(source.as_raw(), &mut destination)
            .context("transforming PNG color to sRGB")?;
        ImageBuffer::from_raw(width, height, destination)
            .map(DynamicImage::ImageRgb16)
            .context("creating normalized 16-bit RGB image")
    }
}

pub(crate) fn decode_source_image(path: &Path) -> Result<(DynamicImage, Option<Vec<u8>>, bool)> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension == "avif" {
        let decoder = crate::config::AppPaths::discover()
            .ok()
            .map(|paths| paths.tool_cache.join("bin").join("avifdec"))
            .filter(|path| path.is_file())
            .or_else(|| which::which("avifdec").ok());
        let Some(decoder) = decoder else {
            bail!("avifdec is required to decode AVIF input");
        };
        static TEMPORARY_COUNTER: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let temporary = crate::pipeline::private_temp_dir()?.join(format!(
            "avif-{}-{}.png",
            TEMPORARY_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            sha256_file(path)?
        ));
        let output = std::process::Command::new(decoder)
            .arg("-d")
            .arg("16")
            .arg(path)
            .arg(&temporary)
            .output()?;
        if !output.status.success() {
            bail!(
                "avifdec failed for {}: {}{}",
                path.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let mut png_decoder = ImageReader::open(&temporary)?.into_decoder()?;
        let mut icc = png_decoder.icc_profile()?;
        let mut image = DynamicImage::from_decoder(png_decoder)?;
        if let Some(metadata) = png_color_metadata(&temporary)?
            && metadata.requires_normalization()
        {
            image = normalize_png_color(&image, metadata)?;
            icc = Some(srgb_icc_profile()?);
        }
        let _ = fs::remove_file(temporary);
        // avifdec applies orientation while writing PNG.
        return Ok((image, icc, true));
    }
    let mut decoder = ImageReader::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .into_decoder()?;
    if matches!(
        decoder.original_color_type(),
        ExtendedColorType::Cmyk8 | ExtendedColorType::Cmyk16
    ) {
        bail!(
            "CMYK image inputs are not supported because their color conversion is not color-managed: {}",
            path.display()
        );
    }
    let orientation = decoder.orientation()?;
    let mut icc = decoder.icc_profile()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    if let Some(metadata) = png_color_metadata(path)?
        && metadata.requires_normalization()
    {
        image = normalize_png_color(&image, metadata)?;
        icc = Some(srgb_icc_profile()?);
    }
    Ok((image, icc, false))
}

pub(crate) fn sha256_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn inspect_image(path: &Path, relative_path: PathBuf, size_bytes: u64) -> Result<InputImage> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "tif" | "tiff") && tiff_has_multiple_pages(path) {
        bail!("multi-page TIFF inputs are not supported");
    }
    if extension == "png" && png_is_animated(path) {
        bail!("animated PNG inputs are not supported");
    }
    if extension == "webp" && webp_is_animated(path) {
        bail!("animated WebP inputs are not supported");
    }
    if extension == "avif" && avif_is_animated(path) {
        bail!("animated AVIF inputs are not supported");
    }
    let (image, _, _) = decode_source_image(path)?;
    if matches!(
        image.color(),
        image::ColorType::Rgb32F | image::ColorType::Rgba32F
    ) {
        bail!("floating-point image inputs are not supported");
    }
    let (width, height) = (image.width(), image.height());
    let stats = visual_stats(&image);
    let sha256 = sha256_file(path)?;
    Ok(InputImage {
        path: path.to_path_buf(),
        relative_path,
        size_bytes,
        width,
        height,
        sha256,
        stats,
        chroma: detect_jpeg_chroma(path),
        has_alpha: image.color().has_alpha(),
    })
}

fn webp_is_animated(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return false;
    }
    let mut index = 12usize;
    while let Some(kind_end) = index.checked_add(4).filter(|end| *end <= bytes.len()) {
        if &bytes[index..kind_end] == b"ANIM" {
            return true;
        }
        let Some(length_end) = kind_end.checked_add(4).filter(|end| *end <= bytes.len()) else {
            return false;
        };
        let length = u32::from_le_bytes(bytes[kind_end..length_end].try_into().unwrap()) as usize;
        let Some(next) = length_end
            .checked_add(length)
            .and_then(|position| position.checked_add(length % 2))
        else {
            return false;
        };
        index = next;
    }
    false
}

pub fn avif_is_animated(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    if file.read_exact(&mut header).is_err() || &header[4..8] != b"ftyp" {
        return false;
    }
    let box_size = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
    if box_size < 16 {
        return false;
    }
    let read_size = box_size.min(1024 * 1024);
    let mut bytes = vec![0; read_size];
    bytes[..16].copy_from_slice(&header);
    if file.read_exact(&mut bytes[16..]).is_err() {
        return false;
    }
    if &bytes[8..12] == b"avis" {
        return true;
    }
    bytes[16..read_size]
        .as_chunks::<4>()
        .0
        .iter()
        .any(|brand| brand == b"avis")
}

fn png_is_animated(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut index = 8usize;
    while let Some(length_end) = index.checked_add(4).filter(|end| *end <= bytes.len()) {
        let length = u32::from_be_bytes(bytes[index..length_end].try_into().unwrap()) as usize;
        let Some(kind_end) = length_end.checked_add(4).filter(|end| *end <= bytes.len()) else {
            return false;
        };
        match &bytes[length_end..kind_end] {
            b"acTL" => return true,
            b"IDAT" => return false,
            _ => {}
        }
        let Some(next) = kind_end
            .checked_add(length)
            .and_then(|position| position.checked_add(4))
        else {
            return false;
        };
        index = next;
    }
    false
}

fn tiff_has_multiple_pages(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    if bytes.len() < 8 {
        return false;
    }
    let little = match &bytes[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };
    let u16_at = |offset: u64| -> Option<u16> {
        let offset = usize::try_from(offset).ok()?;
        let end = offset.checked_add(2)?;
        let bytes = bytes.get(offset..end)?;
        Some(if little {
            u16::from_le_bytes([bytes[0], bytes[1]])
        } else {
            u16::from_be_bytes([bytes[0], bytes[1]])
        })
    };
    let u32_at = |offset: u64| -> Option<u32> {
        let offset = usize::try_from(offset).ok()?;
        let end = offset.checked_add(4)?;
        let bytes = bytes.get(offset..end)?;
        Some(if little {
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        } else {
            u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        })
    };
    let u64_at = |offset: u64| -> Option<u64> {
        let offset = usize::try_from(offset).ok()?;
        let end = offset.checked_add(8)?;
        let bytes = bytes.get(offset..end)?;
        Some(if little {
            u64::from_le_bytes(bytes.try_into().ok()?)
        } else {
            u64::from_be_bytes(bytes.try_into().ok()?)
        })
    };
    let magic = u16_at(2);
    let (mut offset, big) = match magic {
        Some(42) => (u64::from(u32_at(4).unwrap_or(0)), false),
        Some(43) if u16_at(4) == Some(8) => (u64_at(8).unwrap_or(0), true),
        _ => return false,
    };
    let mut pages = 0;
    while offset != 0 && pages < 2 {
        let (count, entry_size) = if big {
            (u64_at(offset), 20_u64)
        } else {
            (u16_at(offset).map(u64::from), 12_u64)
        };
        let Some(count) = count else {
            return false;
        };
        let count_size = if big { 8 } else { 2 };
        let Some(next_offset_position) = offset.checked_add(count_size).and_then(|position| {
            count
                .checked_mul(entry_size)
                .and_then(|size| position.checked_add(size))
        }) else {
            return false;
        };
        offset = if big {
            u64_at(next_offset_position).unwrap_or(0)
        } else {
            u64::from(u32_at(next_offset_position).unwrap_or(0))
        };
        pages += 1;
    }
    pages >= 2
}

fn detect_jpeg_chroma(path: &Path) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(extension.as_str(), "jpg" | "jpeg") {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    // Baseline JPEG frame headers carry per-component sampling factors. This small parser only
    // recognizes common 1x1, 2x1, and 2x2 luminance sampling and otherwise leaves chroma unknown.
    let mut index = 2;
    while index + 9 < bytes.len() {
        if bytes[index] != 0xff {
            index += 1;
            continue;
        }
        let marker = bytes[index + 1];
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let length = u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]) as usize;
            if index + 10 > bytes.len() || length < 8 {
                return None;
            }
            let components = bytes[index + 9];
            if components >= 3 {
                let sampling = bytes[index + 11];
                return Some(match sampling {
                    0x11 => "4:4:4".to_string(),
                    0x21 => "4:2:2".to_string(),
                    0x22 => "4:2:0".to_string(),
                    _ => "unknown".to_string(),
                });
            }
            return None;
        }
        if marker == 0xd8 || marker == 0x01 || matches!(marker, 0xd0..=0xd7) {
            index += 2;
        } else {
            if index + 4 > bytes.len() {
                return None;
            }
            let length = u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]) as usize;
            if length < 2 {
                return None;
            }
            index += 2 + length;
        }
    }
    None
}

pub fn visual_stats(image: &DynamicImage) -> VisualStats {
    let rgb = image.to_rgb8();
    let mut count = 0.0;
    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    let mut rg_sum = 0.0;
    let mut yb_sum = 0.0;
    let mut histogram = [0usize; 256];
    for pixel in rgb.pixels() {
        let [red, green, blue] = pixel.0;
        let luma = 0.2126 * f64::from(red) + 0.7152 * f64::from(green) + 0.0722 * f64::from(blue);
        sum += luma;
        sum_sq += luma * luma;
        count += 1.0;
        histogram[luma.round().clamp(0.0, 255.0) as usize] += 1;
        rg_sum += f64::from(red) - f64::from(green);
        yb_sum += 0.5 * (f64::from(red) + f64::from(green)) - f64::from(blue);
    }
    if count == 0.0 {
        return VisualStats {
            brightness: 0.0,
            contrast: 0.0,
            edge_density: 0.0,
            colorfulness: 0.0,
            entropy: 0.0,
        };
    }
    let brightness = sum / count;
    let variance = (sum_sq / count) - brightness * brightness;
    let width = rgb.width() as usize;
    let height = rgb.height() as usize;
    let mut edges = 0usize;
    let mut comparisons = 0usize;
    let raw = rgb.as_raw();
    for y in 0..height.saturating_sub(1) {
        for x in 0..width.saturating_sub(1) {
            let offset = (y * width + x) * 3;
            let right = (y * width + x + 1) * 3;
            let down = ((y + 1) * width + x) * 3;
            let luma = |offset: usize| {
                0.2126 * f64::from(raw[offset])
                    + 0.7152 * f64::from(raw[offset + 1])
                    + 0.0722 * f64::from(raw[offset + 2])
            };
            if (luma(offset) - luma(right)).abs() > 24.0 || (luma(offset) - luma(down)).abs() > 24.0
            {
                edges += 1;
            }
            comparisons += 1;
        }
    }
    let mut entropy = 0.0;
    for occurrences in histogram {
        if occurrences > 0 {
            let probability = occurrences as f64 / count;
            entropy -= probability * probability.log2();
        }
    }
    VisualStats {
        brightness,
        contrast: variance.max(0.0).sqrt(),
        edge_density: edges as f64 / comparisons.max(1) as f64,
        colorfulness: ((rg_sum / count).abs() + (yb_sum / count).abs()) / 255.0,
        entropy,
    }
}

fn unique_temporary_path(destination: &Path) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let file_name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    destination.with_file_name(format!(
        ".{file_name}.photo-bench-{}-{nanos}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

pub fn write_canonical_png(source: &Path, destination: &Path) -> Result<(u32, u32)> {
    let (image, icc, _) = decode_source_image(source)?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = unique_temporary_path(destination);
    let write_result: Result<()> = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&temporary)?;
        let mut encoder = image::codecs::png::PngEncoder::new(file);
        if let Some(profile) = icc {
            let _ = encoder.set_icc_profile(profile);
        }
        let color = image.color().into();
        encoder.write_image(image.as_bytes(), image.width(), image.height(), color)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    fs::rename(&temporary, destination)?;
    Ok((image.width(), image.height()))
}

pub fn select_benchmark_images(
    images: &[InputImage],
    exhaustive_threshold: usize,
    sampled_total: usize,
    screening_count: usize,
    validation_count: usize,
) -> (Vec<InputImage>, Vec<InputImage>, bool) {
    let measurable: Vec<_> = images
        .iter()
        .filter(|image| image.width >= 8 && image.height >= 8)
        .cloned()
        .collect();
    let mut remaining = measurable.clone();
    remaining.sort_by(|left, right| left.sha256.cmp(&right.sha256));
    remaining.dedup_by(|next, previous| next.sha256 == previous.sha256);
    if remaining.len() <= exhaustive_threshold {
        return (measurable.clone(), measurable.clone(), true);
    }
    let target_total = sampled_total.min(remaining.len());
    let screening_target = if target_total > 1 {
        screening_count.min(target_total - 1)
    } else {
        screening_count.min(target_total)
    };
    let validation_target = validation_count.min(target_total.saturating_sub(screening_target));
    let mut selected: Vec<InputImage> = Vec::new();
    if let Some(first) = remaining.first().cloned() {
        selected.push(first);
    }
    while selected.len() < target_total && selected.len() < remaining.len() {
        let mut best_index = 0usize;
        let mut best_distance = -1.0;
        for (index, candidate) in remaining.iter().enumerate() {
            if selected
                .iter()
                .any(|selected_image| selected_image.sha256 == candidate.sha256)
            {
                continue;
            }
            let distance = selected
                .iter()
                .map(|selected_image| feature_distance(candidate, selected_image))
                .fold(f64::INFINITY, f64::min);
            if distance > best_distance {
                best_distance = distance;
                best_index = index;
            }
        }
        selected.push(remaining[best_index].clone());
    }
    selected.sort_by(|left, right| left.sha256.cmp(&right.sha256));
    let screening = selected.iter().take(screening_target).cloned().collect();
    let validation = selected
        .iter()
        .skip(screening_target)
        .take(validation_target)
        .cloned()
        .collect();
    (screening, validation, false)
}

fn feature_distance(left: &InputImage, right: &InputImage) -> f64 {
    let stats = [
        (left.stats.brightness - right.stats.brightness) / 255.0,
        (left.stats.contrast - right.stats.contrast) / 128.0,
        left.stats.edge_density - right.stats.edge_density,
        left.stats.colorfulness - right.stats.colorfulness,
        (left.stats.entropy - right.stats.entropy) / 8.0,
        (left.width as f64 / left.height.max(1) as f64
            - right.width as f64 / right.height.max(1) as f64)
            / 4.0,
    ];
    stats.iter().map(|value| value * value).sum::<f64>().sqrt()
}

pub fn source_chroma_summary(images: &[InputImage]) -> BTreeMap<String, usize> {
    let mut summary = BTreeMap::new();
    for image in images {
        *summary
            .entry(
                image
                    .chroma
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
            )
            .or_insert(0) += 1;
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn write_gamma_png(path: &Path, gamma_scaled: u32, pixel: [u8; 3]) {
        let file = fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, 8, 8);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_gamma(png::ScaledFloat::from_scaled(gamma_scaled));
        let mut writer = encoder.write_header().unwrap();
        let mut pixels = Vec::new();
        for _ in 0..64 {
            pixels.extend_from_slice(&pixel);
        }
        writer.write_image_data(&pixels).unwrap();
    }

    #[test]
    fn png_linear_gamma_is_normalized_to_srgb() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("linear.png");
        write_gamma_png(&source, 100_000, [128, 128, 128]);
        let (image, icc, _) = decode_source_image(&source).unwrap();
        let rgb = image.to_rgb8();
        assert!(
            (187..=189).contains(&rgb.as_raw()[0]),
            "{}",
            rgb.as_raw()[0]
        );
        assert!(icc.is_some());
    }

    #[test]
    fn color_normalized_canonical_png_carries_valid_srgb_icc() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("linear.png");
        let canonical = directory.path().join("canonical.png");
        write_gamma_png(&source, 100_000, [128, 128, 128]);
        write_canonical_png(&source, &canonical).unwrap();

        let file = fs::File::open(&canonical).unwrap();
        let reader = png::Decoder::new(std::io::BufReader::new(file))
            .read_info()
            .unwrap();
        let icc = reader.info().icc_profile.as_ref().unwrap();
        assert!(ColorProfile::new_from_slice(icc).is_ok());
        let image = image::open(&canonical).unwrap();
        assert!(matches!(image.color(), image::ColorType::Rgb16));
    }

    #[test]
    fn png_color_normalization_preserves_alpha() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("alpha.png");
        let file = fs::File::create(&source).unwrap();
        let mut encoder = png::Encoder::new(file, 8, 8);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_gamma(png::ScaledFloat::from_scaled(100_000));
        let mut writer = encoder.write_header().unwrap();
        let mut pixels = Vec::new();
        for _ in 0..64 {
            pixels.extend_from_slice(&[128, 128, 128, 137]);
        }
        writer.write_image_data(&pixels).unwrap();
        drop(writer);

        let (image, _, _) = decode_source_image(&source).unwrap();
        let rgba = image.to_rgba8();
        assert_eq!(rgba.as_raw()[3], 137);
    }

    #[test]
    fn png_chromaticities_affect_color_normalization() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("chromaticities.png");
        let file = fs::File::create(&source).unwrap();
        let mut encoder = png::Encoder::new(file, 8, 8);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_gamma(png::ScaledFloat::from_scaled(100_000));
        encoder.set_source_chromaticities(png::SourceChromaticities::new(
            (0.3127, 0.3290),
            (0.30, 0.60),
            (0.64, 0.33),
            (0.15, 0.06),
        ));
        let mut writer = encoder.write_header().unwrap();
        let mut pixels = Vec::new();
        for _ in 0..64 {
            pixels.extend_from_slice(&[200, 100, 50]);
        }
        writer.write_image_data(&pixels).unwrap();
        drop(writer);

        let control = directory.path().join("control.png");
        write_gamma_png(&control, 100_000, [200, 100, 50]);
        let (image, _, _) = decode_source_image(&source).unwrap();
        let (control, _, _) = decode_source_image(&control).unwrap();
        assert_ne!(
            image.to_rgb8().as_raw()[..3],
            control.to_rgb8().as_raw()[..3]
        );
    }

    #[test]
    fn cmyk_images_are_rejected_before_unmanaged_rgb_conversion() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("cmyk.tif");
        let file = fs::File::create(&source).unwrap();
        let mut encoder = tiff::encoder::TiffEncoder::new(file).unwrap();
        encoder
            .write_image::<tiff::encoder::colortype::CMYK8>(1, 1, &[0, 128, 128, 0])
            .unwrap();
        assert!(decode_source_image(&source).is_err());
    }

    fn png_crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn write_cicp_png(
        path: &Path,
        color_primaries: u8,
        transfer: u8,
        pixel: [u8; 3],
        full_range: u8,
    ) {
        write_gamma_png(path, 100_000, pixel);
        let png = fs::read(path).unwrap();
        let mut data = Vec::new();
        data.extend_from_slice(b"cICP");
        data.extend_from_slice(&[color_primaries, transfer, 0, full_range]);
        let crc = png_crc32(&data);
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&4u32.to_be_bytes());
        chunk.extend_from_slice(&data);
        chunk.extend_from_slice(&crc.to_be_bytes());
        let after_ihdr = 8 + 25;
        let mut updated = Vec::new();
        updated.extend_from_slice(&png[..after_ihdr]);
        updated.extend_from_slice(&chunk);
        updated.extend_from_slice(&png[after_ihdr..]);
        fs::write(path, updated).unwrap();
    }

    #[test]
    fn png_cicp_color_space_affects_color_normalization() {
        let directory = tempfile::tempdir().unwrap();
        let bt2020 = directory.path().join("bt2020.png");
        let srgb = directory.path().join("srgb.png");
        write_cicp_png(&bt2020, 9, 8, [200, 100, 50], 1);
        write_cicp_png(&srgb, 1, 13, [200, 100, 50], 1);
        let (bt2020, bt2020_icc, _) = decode_source_image(&bt2020).unwrap();
        let (srgb, _, _) = decode_source_image(&srgb).unwrap();
        assert_ne!(bt2020.to_rgb8().as_raw()[..3], srgb.to_rgb8().as_raw()[..3]);
        assert!(bt2020_icc.is_some());
    }

    #[test]
    fn narrow_range_cicp_pngs_are_expanded_to_full_range() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("narrow.png");
        write_cicp_png(&source, 1, 13, [16, 128, 235], 0);
        let (image, icc, _) = decode_source_image(&source).unwrap();
        let rgb = image.to_rgb8();
        assert!(rgb.as_raw()[0] <= 1, "{}", rgb.as_raw()[0]);
        assert!(
            (rgb.as_raw()[1] as i16 - 130).abs() <= 1,
            "{}",
            rgb.as_raw()[1]
        );
        assert!(rgb.as_raw()[2] >= 254, "{}", rgb.as_raw()[2]);
        assert!(icc.is_some());
    }

    #[test]
    fn png_power_law_gamma_is_normalized_to_srgb_transfer() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("standard.png");
        write_gamma_png(&source, 45_455, [10, 10, 10]);
        let (image, _, _) = decode_source_image(&source).unwrap();
        let rgb = image.to_rgb8();
        assert!((2..=4).contains(&rgb.as_raw()[0]), "{}", rgb.as_raw()[0]);
    }

    #[test]
    fn visual_stats_distinguish_flat_and_noisy_images() {
        let flat = DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 16, Rgb([128, 128, 128])));
        let mut noisy_image = RgbImage::new(16, 16);
        for (x, y, pixel) in noisy_image.enumerate_pixels_mut() {
            *pixel = Rgb([if (x + y) % 2 == 0 { 0 } else { 255 }; 3]);
        }
        let noisy = visual_stats(&DynamicImage::ImageRgb8(noisy_image));
        assert!(noisy.edge_density > visual_stats(&flat).edge_density);
    }

    #[test]
    fn exhaustive_selection_uses_everything() {
        let image = InputImage {
            path: PathBuf::new(),
            relative_path: PathBuf::new(),
            size_bytes: 1,
            width: 8,
            height: 8,
            sha256: "a".into(),
            stats: VisualStats {
                brightness: 0.0,
                contrast: 0.0,
                edge_density: 0.0,
                colorfulness: 0.0,
                entropy: 0.0,
            },
            chroma: None,
            has_alpha: false,
        };
        let images = vec![image];
        let (screening, validation, exhaustive) = select_benchmark_images(&images, 50, 100, 30, 70);
        assert!(exhaustive);
        assert_eq!(screening.len(), 1);
        assert_eq!(validation.len(), 1);
    }
    #[test]
    fn sampled_selection_deduplicates_identical_photos() {
        fn image(hash: &str) -> InputImage {
            InputImage {
                path: PathBuf::new(),
                relative_path: PathBuf::new(),
                size_bytes: 1,
                width: 8,
                height: 8,
                sha256: hash.into(),
                stats: VisualStats {
                    brightness: 0.0,
                    contrast: 0.0,
                    edge_density: 0.0,
                    colorfulness: 0.0,
                    entropy: 0.0,
                },
                chroma: None,
                has_alpha: false,
            }
        }
        let images = vec![image("a"), image("a"), image("b")];
        let (screening, validation, exhaustive) = select_benchmark_images(&images, 1, 100, 30, 70);
        assert!(!exhaustive);
        assert_eq!(screening.len() + validation.len(), 2);
        assert!(
            screening
                .iter()
                .chain(&validation)
                .filter(|image| image.sha256 == "a")
                .count()
                == 1
        );
    }
    #[test]
    fn reduced_sample_reserves_validation_image() {
        fn image(index: usize) -> InputImage {
            InputImage {
                path: PathBuf::new(),
                relative_path: PathBuf::new(),
                size_bytes: 1,
                width: 8,
                height: 8,
                sha256: index.to_string(),
                stats: VisualStats {
                    brightness: 0.0,
                    contrast: 0.0,
                    edge_density: 0.0,
                    colorfulness: 0.0,
                    entropy: 0.0,
                },
                chroma: None,
                has_alpha: false,
            }
        }
        let images: Vec<_> = (0..60).map(image).collect();
        let (screening, validation, exhaustive) = select_benchmark_images(&images, 50, 30, 30, 70);
        assert!(!exhaustive);
        assert_eq!(screening.len(), 29);
        assert_eq!(validation.len(), 1);
    }

    #[test]
    fn tiny_images_are_excluded_from_metric_sampling() {
        fn image(hash: &str, width: u32) -> InputImage {
            InputImage {
                path: PathBuf::new(),
                relative_path: PathBuf::new(),
                size_bytes: 1,
                width,
                height: width,
                sha256: hash.into(),
                stats: VisualStats {
                    brightness: 0.0,
                    contrast: 0.0,
                    edge_density: 0.0,
                    colorfulness: 0.0,
                    entropy: 0.0,
                },
                chroma: None,
                has_alpha: false,
            }
        }
        let images = vec![image("tiny", 7), image("normal", 8)];
        let (screening, validation, exhaustive) = select_benchmark_images(&images, 50, 100, 30, 70);
        assert!(exhaustive);
        assert_eq!(screening.len(), 1);
        assert_eq!(validation.len(), 1);
        assert_eq!(screening[0].sha256, "normal");
    }

    #[test]
    fn detects_multiple_tiff_pages() {
        let bytes = [
            b'I', b'I', 42, 0, 8, 0, 0, 0, // header
            0, 0, 14, 0, 0, 0, // first empty IFD, next at 14
            0, 0, 0, 0, 0, 0, // second empty IFD
        ];
        let path = std::env::temp_dir().join(format!(
            "photo-bench-multipage-test-{}.tif",
            std::process::id()
        ));
        fs::write(&path, bytes).unwrap();
        assert!(tiff_has_multiple_pages(&path));
        let _ = fs::remove_file(path);
    }
    #[test]
    fn detects_animated_webp_and_avif() {
        let webp = b"RIFF\x10\0\0\0WEBPANIM\x06\0\0\0\0\0\0\0\0\0";
        let webp_path = std::env::temp_dir().join(format!(
            "photo-bench-animated-webp-test-{}.webp",
            std::process::id()
        ));
        fs::write(&webp_path, webp).unwrap();
        assert!(webp_is_animated(&webp_path));
        let _ = fs::remove_file(webp_path);

        let avif = b"\0\0\0\x18ftypavis\0\0\0\0avifavis";
        let avif_path = std::env::temp_dir().join(format!(
            "photo-bench-animated-avif-test-{}.avif",
            std::process::id()
        ));
        fs::write(&avif_path, avif).unwrap();
        assert!(avif_is_animated(&avif_path));
        let _ = fs::remove_file(avif_path);
    }

    #[test]
    fn detects_animated_pngs() {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&8u32.to_be_bytes());
        bytes.extend_from_slice(b"acTL");
        bytes.extend_from_slice(&[0; 12]);
        let path =
            std::env::temp_dir().join(format!("photo-bench-apng-test-{}.png", std::process::id()));
        fs::write(&path, bytes).unwrap();
        assert!(png_is_animated(&path));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn corrupt_bigtiff_offsets_do_not_panic() {
        let mut bytes = vec![b'I', b'I', 43, 0, 8, 0, 0, 0];
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        let path = std::env::temp_dir().join(format!(
            "photo-bench-corrupt-bigtiff-test-{}.tif",
            std::process::id()
        ));
        fs::write(&path, bytes).unwrap();
        assert!(!tiff_has_multiple_pages(&path));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn duplicate_heavy_small_unique_set_is_exhaustive() {
        fn image(hash: &str) -> InputImage {
            InputImage {
                path: PathBuf::new(),
                relative_path: PathBuf::new(),
                size_bytes: 1,
                width: 8,
                height: 8,
                sha256: hash.into(),
                stats: VisualStats {
                    brightness: 0.0,
                    contrast: 0.0,
                    edge_density: 0.0,
                    colorfulness: 0.0,
                    entropy: 0.0,
                },
                chroma: None,
                has_alpha: false,
            }
        }
        let mut images = Vec::new();
        for index in 0..30 {
            images.push(image(&format!("unique-{index}")));
            images.push(image(&format!("unique-{index}")));
        }
        let (screening, validation, exhaustive) = select_benchmark_images(&images, 50, 100, 30, 70);
        assert!(exhaustive);
        assert_eq!(screening.len(), images.len());
        assert_eq!(validation.len(), images.len());
    }
}
