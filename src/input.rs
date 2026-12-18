use crate::progress::{Progress, format_duration};
use anyhow::{Context, Result, bail};
use image::metadata::Orientation;
use image::{
    DynamicImage, ExtendedColorType, ImageBuffer, ImageDecoder, ImageEncoder, ImageFormat,
    ImageReader,
};
use moxcms::{
    Chromaticity, CicpColorPrimaries, CicpProfile, ColorPrimaries, ColorProfile, Layout,
    MatrixCoefficients, TransferCharacteristics, TransformOptions, XyY, curve_from_gamma,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;
use walkdir::WalkDir;

const SCAN_TEMPLATE: &str =
    "{spinner} scanning [{wide_bar}] {pos}/{len} files  {photo_rate}  eta {avg_eta}  {elapsed}";

pub const SUPPORTED_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "avif", "tif", "tiff"];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VisualStats {
    pub brightness: f64,
    pub contrast: f64,
    pub edge_density: f64,
    pub colorfulness: f64,
    pub entropy: f64,
}

impl VisualStats {
    fn is_unset(&self) -> bool {
        self.brightness == 0.0
            && self.contrast == 0.0
            && self.edge_density == 0.0
            && self.colorfulness == 0.0
            && self.entropy == 0.0
    }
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
    let has_exclusions = !excluded_roots.is_empty();
    let mut entries = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_file() {
            let path = entry.path();
            if has_exclusions
                && path.canonicalize().ok().is_some_and(|canonical| {
                    excluded_roots
                        .iter()
                        .any(|excluded| canonical.starts_with(excluded))
                })
            {
                continue;
            }
            let size_bytes = entry.metadata()?.len();
            entries.push((path.to_path_buf(), size_bytes));
            if entries.len() % 64 == 0 {
                discovery.set_message(format!("discovering files ({})...", entries.len()));
            }
        }
    }
    discovery.finish_and_clear();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let total_files = entries.len() as u64;
    let bar = progress.bar(total_files, SCAN_TEMPLATE);
    let completed = AtomicU64::new(0);
    let reported_decile = AtomicU64::new(0);
    let lines_only = total_files > 0 && progress.shows_lines_only();

    enum ScannedEntry {
        Image(InputImage),
        Sidecar(UnsupportedFile),
        Unsupported(UnsupportedFile),
    }

    let avif_decode_lock = Mutex::new(());
    let scanned: Vec<Result<ScannedEntry>> = entries
        .into_par_iter()
        .map(|(path, size_bytes)| {
            let relative_path = path.strip_prefix(root)?.to_path_buf();
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let entry = if SUPPORTED_EXTENSIONS.contains(&extension.as_str()) {
                match inspect_image(
                    &path,
                    relative_path.clone(),
                    size_bytes,
                    &extension,
                    &avif_decode_lock,
                ) {
                    Ok(image) => ScannedEntry::Image(image),
                    Err(_error) => ScannedEntry::Unsupported(UnsupportedFile {
                        path,
                        relative_path,
                        size_bytes,
                    }),
                }
            } else if extension == "xmp" {
                ScannedEntry::Sidecar(UnsupportedFile {
                    path,
                    relative_path,
                    size_bytes,
                })
            } else {
                ScannedEntry::Unsupported(UnsupportedFile {
                    path,
                    relative_path,
                    size_bytes,
                })
            };
            bar.inc(1);
            if lines_only {
                let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                let decile = done * 10 / total_files;
                let mut previous = reported_decile.load(Ordering::Relaxed);
                while decile > previous {
                    match reported_decile.compare_exchange_weak(
                        previous,
                        decile,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            progress.log(format!(
                                "scanning {}%  {done}/{total_files} files",
                                decile * 10
                            ));
                            break;
                        }
                        Err(actual) => previous = actual,
                    }
                }
            }
            Ok(entry)
        })
        .collect();

    let mut images = Vec::new();
    let mut unsupported = Vec::new();
    let mut sidecars = Vec::new();
    for entry in scanned {
        match entry? {
            ScannedEntry::Image(image) => images.push(image),
            ScannedEntry::Sidecar(file) => sidecars.push(file),
            ScannedEntry::Unsupported(file) => unsupported.push(file),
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
            hash_file(path)?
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

/// Computes a fast 256-bit cryptographic content hash (BLAKE3, 64 hex chars) of a file.
pub(crate) fn hash_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(&mut file)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// Legacy SHA-256 file hash used only as a compatibility fallback for pre-BLAKE3 conversion state.
pub(crate) fn sha256_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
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
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn oriented_dimensions(width: u32, height: u32, orientation: Orientation) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

fn validate_color_type(color_type: ExtendedColorType, path: &Path) -> Result<bool> {
    if matches!(
        color_type,
        ExtendedColorType::Cmyk8 | ExtendedColorType::Cmyk16
    ) {
        bail!(
            "CMYK image inputs are not supported because their color conversion is not color-managed: {}",
            path.display()
        );
    }
    if matches!(
        color_type,
        ExtendedColorType::Rgb32F | ExtendedColorType::Rgba32F
    ) {
        bail!("floating-point image inputs are not supported");
    }
    Ok(matches!(
        color_type,
        ExtendedColorType::La1
            | ExtendedColorType::La2
            | ExtendedColorType::La4
            | ExtendedColorType::La8
            | ExtendedColorType::La16
            | ExtendedColorType::Rgba1
            | ExtendedColorType::Rgba2
            | ExtendedColorType::Rgba4
            | ExtendedColorType::Rgba8
            | ExtendedColorType::Rgba16
    ))
}

/// Parses JPEG header metadata only (stopping at SOS without reading compressed pixel data).
fn inspect_jpeg(path: &Path, relative_path: PathBuf, size_bytes: u64) -> Result<InputImage> {
    let file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut reader = BufReader::with_capacity(8 * 1024, file);

    let mut soi = [0u8; 2];
    reader.read_exact(&mut soi)?;
    if soi != [0xff, 0xd8] {
        bail!("not a valid JPEG file: {}", path.display());
    }

    let mut dimensions: Option<(u32, u32)> = None;
    let mut chroma: Option<String> = None;
    let mut orientation = Orientation::NoTransforms;
    let mut saw_sos = false;

    loop {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        if byte[0] != 0xff {
            continue;
        }
        let mut marker = 0xff;
        while marker == 0xff {
            reader.read_exact(&mut byte)?;
            marker = byte[0];
        }
        if marker == 0x00 || marker == 0x01 || matches!(marker, 0xd0..=0xd7) || marker == 0xd8 {
            continue;
        }
        if marker == 0xd9 {
            break;
        }
        let mut len_bytes = [0u8; 2];
        reader.read_exact(&mut len_bytes)?;
        let length = u16::from_be_bytes(len_bytes) as usize;
        if length < 2 {
            bail!("invalid JPEG marker length in {}", path.display());
        }
        let payload_len = length - 2;
        if marker == 0xda {
            saw_sos = true;
            break;
        }
        if matches!(
            marker,
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf
        ) {
            if payload_len < 6 {
                bail!("truncated JPEG SOF segment in {}", path.display());
            }
            let mut sof = vec![0u8; payload_len];
            reader.read_exact(&mut sof)?;
            let height = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
            let width = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
            let components = sof[5];
            if width == 0 || height == 0 {
                bail!("zero JPEG dimensions in {}", path.display());
            }
            if components == 4 {
                bail!(
                    "CMYK image inputs are not supported because their color conversion is not color-managed: {}",
                    path.display()
                );
            }
            dimensions = Some((width, height));
            if components >= 3 && sof.len() >= 8 {
                chroma = Some(match sof[7] {
                    0x11 => "4:4:4".to_string(),
                    0x21 => "4:2:2".to_string(),
                    0x22 => "4:2:0".to_string(),
                    _ => "unknown".to_string(),
                });
            }
        } else if marker == 0xe1 && payload_len >= 6 && orientation == Orientation::NoTransforms {
            let mut payload = vec![0u8; payload_len];
            reader.read_exact(&mut payload)?;
            if payload.starts_with(b"Exif\0\0")
                && let Some(parsed) = Orientation::from_exif_chunk(&payload[6..])
            {
                orientation = parsed;
            }
        } else {
            reader.seek_relative(payload_len as i64)?;
        }
    }

    let Some((raw_width, raw_height)) = dimensions else {
        bail!("missing JPEG frame header in {}", path.display());
    };
    if !saw_sos {
        bail!("missing JPEG scan data in {}", path.display());
    }

    let (width, height) = oriented_dimensions(raw_width, raw_height, orientation);
    Ok(InputImage {
        path: path.to_path_buf(),
        relative_path,
        size_bytes,
        width,
        height,
        sha256: String::new(),
        stats: VisualStats::default(),
        chroma,
        has_alpha: false,
    })
}

fn inspect_image(
    path: &Path,
    relative_path: PathBuf,
    size_bytes: u64,
    extension: &str,
    avif_decode_lock: &Mutex<()>,
) -> Result<InputImage> {
    if matches!(extension, "jpg" | "jpeg") {
        return inspect_jpeg(path, relative_path, size_bytes);
    }
    if matches!(extension, "tif" | "tiff") && tiff_has_multiple_pages(path) {
        bail!("multi-page TIFF inputs are not supported");
    }
    if extension == "png" && png_is_animated(path) {
        bail!("animated PNG inputs are not supported");
    }
    if extension == "webp" && webp_is_animated(path) {
        bail!("animated WebP inputs are not supported");
    }
    if extension == "avif" {
        if avif_is_animated(path) {
            bail!("animated AVIF inputs are not supported");
        }
        // Serialize full AVIF decodes so parallel scan workers never hold multiple 16-bit buffers.
        let (width, height, has_alpha) = {
            let _guard = avif_decode_lock.lock().expect("avif decode lock poisoned");
            let (image, _, _) = decode_source_image(path)?;
            (image.width(), image.height(), image.color().has_alpha())
        };
        return Ok(InputImage {
            path: path.to_path_buf(),
            relative_path,
            size_bytes,
            width,
            height,
            sha256: String::new(),
            stats: VisualStats::default(),
            chroma: None,
            has_alpha,
        });
    }

    let mut file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let format = ImageFormat::from_extension(extension)
        .with_context(|| format!("unsupported extension for {}", path.display()))?;
    let (raw_width, raw_height, color_type, orientation) = {
        let mut decoder = ImageReader::with_format(BufReader::new(&mut file), format)
            .into_decoder()
            .with_context(|| format!("reading header of {}", path.display()))?;
        let dims = decoder.dimensions();
        let color_type = decoder.original_color_type();
        let orientation = decoder.orientation()?;
        (dims.0, dims.1, color_type, orientation)
    };
    let has_alpha = validate_color_type(color_type, path)?;
    if extension == "png"
        && let Some(metadata) = png_color_metadata(path)?
        && metadata.requires_normalization()
    {
        png_source_profile(metadata)?;
    }
    let (width, height) = oriented_dimensions(raw_width, raw_height, orientation);
    Ok(InputImage {
        path: path.to_path_buf(),
        relative_path,
        size_bytes,
        width,
        height,
        sha256: String::new(),
        stats: VisualStats::default(),
        chroma: None,
        has_alpha,
    })
}

fn webp_is_animated(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 12];
    if file.read_exact(&mut header).is_err() || &header[..4] != b"RIFF" || &header[8..12] != b"WEBP"
    {
        return false;
    }
    let mut chunk_header = [0u8; 8];
    while file.read_exact(&mut chunk_header).is_ok() {
        if &chunk_header[..4] == b"ANIM" {
            return true;
        }
        let length = u32::from_le_bytes(chunk_header[4..8].try_into().unwrap()) as i64;
        let skip = length + (length & 1);
        if file.seek(SeekFrom::Current(skip)).is_err() {
            return false;
        }
    }
    false
}

pub fn avif_is_animated(path: &Path) -> bool {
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
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut sig = [0u8; 8];
    if file.read_exact(&mut sig).is_err() || &sig != b"\x89PNG\r\n\x1a\n" {
        return false;
    }
    let mut chunk_header = [0u8; 8];
    while file.read_exact(&mut chunk_header).is_ok() {
        let length = u32::from_be_bytes(chunk_header[..4].try_into().unwrap()) as i64;
        match &chunk_header[4..8] {
            b"acTL" => return true,
            b"IDAT" => return false,
            _ => {}
        }
        if file.seek(SeekFrom::Current(length + 4)).is_err() {
            return false;
        }
    }
    false
}

fn tiff_has_multiple_pages(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    let read = file.read(&mut header).unwrap_or(0);
    if read < 8 {
        return false;
    }
    let little = match &header[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };
    let u16_from = |bytes: [u8; 2]| {
        if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    };
    let u32_from = |bytes: [u8; 4]| {
        if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };
    let u64_from = |bytes: [u8; 8]| {
        if little {
            u64::from_le_bytes(bytes)
        } else {
            u64::from_be_bytes(bytes)
        }
    };
    let magic = u16_from([header[2], header[3]]);
    let (mut offset, big) = match magic {
        42 => (
            u64::from(u32_from([header[4], header[5], header[6], header[7]])),
            false,
        ),
        43 if read >= 16 && u16_from([header[4], header[5]]) == 8 => {
            (u64_from(header[8..16].try_into().unwrap()), true)
        }
        _ => return false,
    };
    let mut pages = 0;
    while offset != 0 && pages < 2 {
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return false;
        }
        let (count, entry_size, count_size) = if big {
            let mut bytes = [0u8; 8];
            if file.read_exact(&mut bytes).is_err() {
                return false;
            }
            (u64_from(bytes), 20_u64, 8_u64)
        } else {
            let mut bytes = [0u8; 2];
            if file.read_exact(&mut bytes).is_err() {
                return false;
            }
            (u64::from(u16_from(bytes)), 12_u64, 2_u64)
        };
        let Some(next_offset_position) = offset.checked_add(count_size).and_then(|position| {
            count
                .checked_mul(entry_size)
                .and_then(|size| position.checked_add(size))
        }) else {
            return false;
        };
        if file.seek(SeekFrom::Start(next_offset_position)).is_err() {
            return false;
        }
        offset = if big {
            let mut bytes = [0u8; 8];
            if file.read_exact(&mut bytes).is_err() {
                0
            } else {
                u64_from(bytes)
            }
        } else {
            let mut bytes = [0u8; 4];
            if file.read_exact(&mut bytes).is_err() {
                0
            } else {
                u64::from(u32_from(bytes))
            }
        };
        pages += 1;
    }
    pages >= 2
}

fn extract_jpeg_exif_thumbnail(path: &Path) -> Option<Vec<u8>> {
    let mut reader = BufReader::with_capacity(64 * 1024, fs::File::open(path).ok()?);
    let mut soi = [0u8; 2];
    reader.read_exact(&mut soi).ok()?;
    if soi != [0xff, 0xd8] {
        return None;
    }
    loop {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte).ok()?;
        if byte[0] != 0xff {
            continue;
        }
        let mut marker = 0xff;
        while marker == 0xff {
            reader.read_exact(&mut byte).ok()?;
            marker = byte[0];
        }
        if marker == 0xda || marker == 0xd9 {
            return None;
        }
        if marker == 0x00 || marker == 0x01 || matches!(marker, 0xd0..=0xd7) || marker == 0xd8 {
            continue;
        }
        let mut len_bytes = [0u8; 2];
        reader.read_exact(&mut len_bytes).ok()?;
        let length = u16::from_be_bytes(len_bytes) as usize;
        if length < 2 {
            return None;
        }
        let payload_len = length - 2;
        if marker == 0xe1 && payload_len > 14 {
            let mut payload = vec![0u8; payload_len];
            reader.read_exact(&mut payload).ok()?;
            if payload.starts_with(b"Exif\0\0") {
                return parse_exif_thumbnail(&payload[6..]);
            }
        } else {
            reader.seek_relative(payload_len as i64).ok()?;
        }
    }
}

fn parse_exif_thumbnail(tiff: &[u8]) -> Option<Vec<u8>> {
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |offset: usize| -> Option<u16> {
        let b = tiff.get(offset..offset.checked_add(2)?)?;
        Some(if little {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |offset: usize| -> Option<u32> {
        let b = tiff.get(offset..offset.checked_add(4)?)?;
        Some(if little {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd0 = u32_at(4)? as usize;
    let ifd0_count = u16_at(ifd0)? as usize;
    let ifd1 = u32_at(
        ifd0.checked_add(2)?
            .checked_add(ifd0_count.checked_mul(12)?)?,
    )? as usize;
    if ifd1 == 0 {
        return None;
    }
    let ifd1_count = u16_at(ifd1)? as usize;
    let mut thumb_offset: Option<usize> = None;
    let mut thumb_len: Option<usize> = None;
    for index in 0..ifd1_count {
        let entry = ifd1.checked_add(2)?.checked_add(index.checked_mul(12)?)?;
        let tag = u16_at(entry)?;
        let field_type = u16_at(entry + 2)?;
        let value = match field_type {
            3 => u32::from(u16_at(entry + 8)?),
            4 => u32_at(entry + 8)?,
            _ => continue,
        } as usize;
        match tag {
            0x0201 => thumb_offset = Some(value),
            0x0202 => thumb_len = Some(value),
            _ => {}
        }
    }
    let start = thumb_offset?;
    let end = start.checked_add(thumb_len?)?;
    let slice = tiff.get(start..end)?;
    if slice.starts_with(&[0xff, 0xd8]) {
        Some(slice.to_vec())
    } else {
        None
    }
}

struct DecodeMemoryGate {
    budget: u64,
    in_use: Mutex<u64>,
    ready: Condvar,
}

struct DecodeMemoryPermit<'a> {
    gate: &'a DecodeMemoryGate,
    reserved: u64,
}

impl Drop for DecodeMemoryPermit<'_> {
    fn drop(&mut self) {
        let mut in_use = self.gate.in_use.lock().expect("decode gate poisoned");
        *in_use = in_use.saturating_sub(self.reserved);
        self.gate.ready.notify_all();
    }
}

impl DecodeMemoryGate {
    fn new(budget: u64) -> Self {
        Self {
            budget,
            in_use: Mutex::new(0),
            ready: Condvar::new(),
        }
    }

    fn acquire(&self, bytes: u64) -> DecodeMemoryPermit<'_> {
        let mut in_use = self.in_use.lock().expect("decode gate poisoned");
        while *in_use > 0 && in_use.saturating_add(bytes) > self.budget {
            in_use = self.ready.wait(in_use).expect("decode gate poisoned");
        }
        *in_use = in_use.saturating_add(bytes);
        DecodeMemoryPermit {
            gate: self,
            reserved: bytes,
        }
    }
}

fn compute_visual_stats_for_image(image: &InputImage, gate: &DecodeMemoryGate) -> VisualStats {
    let path = &image.path;
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "jpg" | "jpeg")
        && let Some(thumbnail) = extract_jpeg_exif_thumbnail(path)
        && let Ok(thumb) =
            ImageReader::with_format(Cursor::new(thumbnail), ImageFormat::Jpeg).decode()
        && thumb.width() >= 16
        && thumb.height() >= 16
    {
        return visual_stats(&thumb);
    }
    // Reserve 24 bytes/pixel to cover 16-bit RGBA decoding plus temporary color-normalization buffers.
    let estimated_bytes = u64::from(image.width)
        .saturating_mul(u64::from(image.height))
        .saturating_mul(24);
    let _permit = gate.acquire(estimated_bytes);
    match decode_source_image(path) {
        Ok((decoded, _, _)) => visual_stats(&decoded),
        Err(_) => VisualStats::default(),
    }
}

pub fn visual_stats(image: &DynamicImage) -> VisualStats {
    let owned;
    let (raw, width, height, channels): (&[u8], usize, usize, usize) = match image {
        DynamicImage::ImageRgb8(rgb) => {
            (rgb.as_raw(), rgb.width() as usize, rgb.height() as usize, 3)
        }
        DynamicImage::ImageRgba8(rgba) => (
            rgba.as_raw(),
            rgba.width() as usize,
            rgba.height() as usize,
            4,
        ),
        _ => {
            owned = image.to_rgb8();
            (
                owned.as_raw(),
                owned.width() as usize,
                owned.height() as usize,
                3,
            )
        }
    };
    let pixels = width.saturating_mul(height);
    if pixels == 0 {
        return VisualStats::default();
    }
    // Sample up to ~262K pixels (exact stride=1 for <=512x512) so large photos stay fast.
    let step = if pixels > 262_144 {
        ((pixels as f64 / 262_144.0).sqrt().ceil() as usize).max(1)
    } else {
        1
    };
    let sampled_width = width.div_ceil(step);
    let mut prev_row = vec![0u8; sampled_width];
    let mut count = 0u64;
    let mut sum = 0u64;
    let mut sum_sq = 0u64;
    let mut rg_sum = 0i64;
    let mut yb_sum_2x = 0i64;
    let mut histogram = [0usize; 256];
    let mut edges = 0usize;
    let mut comparisons = 0usize;
    let row_stride = width * channels;

    for (sy, y) in (0..height).step_by(step).enumerate() {
        let row_base = y * row_stride;
        let mut prev_luma = 0u8;
        for (sx, x) in (0..width).step_by(step).enumerate() {
            let offset = row_base + x * channels;
            let red = i32::from(raw[offset]);
            let green = i32::from(raw[offset + 1]);
            let blue = i32::from(raw[offset + 2]);
            let luma = ((54 * red + 183 * green + 19 * blue + 128) >> 8) as u8;
            let luma_u64 = u64::from(luma);
            sum += luma_u64;
            sum_sq += luma_u64 * luma_u64;
            count += 1;
            histogram[luma as usize] += 1;
            rg_sum += i64::from(red - green);
            yb_sum_2x += i64::from(red + green - 2 * blue);
            if sx > 0 && sy > 0 {
                let left_diff = luma.abs_diff(prev_luma);
                let up_diff = luma.abs_diff(prev_row[sx]);
                if left_diff > 24 || up_diff > 24 {
                    edges += 1;
                }
                comparisons += 1;
            }
            prev_row[sx] = luma;
            prev_luma = luma;
        }
    }
    let count_f = count as f64;
    let brightness = sum as f64 / count_f;
    let variance = (sum_sq as f64 / count_f) - brightness * brightness;
    let mut entropy = 0.0;
    for occurrences in histogram {
        if occurrences > 0 {
            let probability = occurrences as f64 / count_f;
            entropy -= probability * probability.log2();
        }
    }
    VisualStats {
        brightness,
        contrast: variance.max(0.0).sqrt(),
        edge_density: edges as f64 / comparisons.max(1) as f64,
        colorfulness: ((rg_sum as f64 / count_f).abs() + (0.5 * yb_sum_2x as f64 / count_f).abs())
            / 255.0,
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
    write_decoded_canonical_png(&image, icc, destination)
}

pub(crate) fn write_decoded_canonical_png(
    image: &DynamicImage,
    icc: Option<Vec<u8>>,
    destination: &Path,
) -> Result<(u32, u32)> {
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

fn dedup_key(image: &InputImage) -> Cow<'_, str> {
    if !image.sha256.is_empty() {
        Cow::Borrowed(&image.sha256)
    } else {
        Cow::Owned(format!(
            "size:{}:{}",
            image.size_bytes,
            image.relative_path.display()
        ))
    }
}

fn populate_missing_hashes(images: &mut [InputImage]) {
    images.par_iter_mut().for_each(|image| {
        if image.sha256.is_empty()
            && image.path.is_file()
            && let Ok(hash) = hash_file(&image.path)
        {
            image.sha256 = hash;
        }
    });
}

pub fn select_benchmark_images(
    images: &[InputImage],
    exhaustive_threshold: usize,
    sampled_total: usize,
    screening_count: usize,
    validation_count: usize,
) -> (Vec<InputImage>, Vec<InputImage>, bool) {
    let mut measurable: Vec<_> = images
        .iter()
        .filter(|image| image.width >= 8 && image.height >= 8)
        .cloned()
        .collect();

    // Size-bucketed exact deduplication: only hash files whose byte length appears more than once.
    let mut size_counts: HashMap<u64, usize> = HashMap::new();
    for image in &measurable {
        *size_counts.entry(image.size_bytes).or_insert(0) += 1;
    }
    measurable.par_iter_mut().for_each(|image| {
        if size_counts[&image.size_bytes] > 1
            && image.sha256.is_empty()
            && image.path.is_file()
            && let Ok(hash) = hash_file(&image.path)
        {
            image.sha256 = hash;
        }
    });

    let mut remaining = measurable.clone();
    remaining.sort_by(|left, right| dedup_key(left).cmp(&dedup_key(right)));
    remaining.dedup_by(|next, previous| dedup_key(next) == dedup_key(previous));
    if remaining.len() <= exhaustive_threshold {
        populate_missing_hashes(&mut measurable);
        return (measurable.clone(), measurable, true);
    }
    const SAMPLING_DECODE_BUDGET: u64 = 512 * 1024 * 1024;
    let gate = DecodeMemoryGate::new(SAMPLING_DECODE_BUDGET);
    remaining.par_iter_mut().for_each(|image| {
        if image.stats.is_unset() && image.path.is_file() {
            image.stats = compute_visual_stats_for_image(image, &gate);
        }
    });
    let target_total = sampled_total.min(remaining.len());
    let screening_target = if target_total > 1 {
        screening_count.min(target_total - 1)
    } else {
        screening_count.min(target_total)
    };
    let validation_target = validation_count.min(target_total.saturating_sub(screening_target));
    let mut selected_indices: Vec<usize> = Vec::with_capacity(target_total);
    if !remaining.is_empty() {
        selected_indices.push(0);
    }
    while selected_indices.len() < target_total && selected_indices.len() < remaining.len() {
        let mut best_index = 0usize;
        let mut best_distance = -1.0;
        for (index, candidate) in remaining.iter().enumerate() {
            if selected_indices.contains(&index) {
                continue;
            }
            let distance = selected_indices
                .iter()
                .map(|&selected_index| feature_distance(candidate, &remaining[selected_index]))
                .fold(f64::INFINITY, f64::min);
            if distance > best_distance {
                best_distance = distance;
                best_index = index;
            }
        }
        selected_indices.push(best_index);
    }
    let mut selected: Vec<InputImage> = selected_indices
        .into_iter()
        .map(|index| remaining[index].clone())
        .collect();
    populate_missing_hashes(&mut selected);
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

    #[test]
    fn scan_collection_reads_jpeg_orientation_chroma_and_exact_sha256() {
        let directory = tempfile::tempdir().unwrap();
        let raw_jpeg_path = directory.path().join("a_plain.jpg");
        let rotated_jpeg_path = directory.path().join("b_rotated.jpg");
        let corrupt_jpeg_path = directory.path().join("c_corrupt.jpg");
        let alpha_png_path = directory.path().join("d_alpha.png");

        let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(32, 16, Rgb([40, 120, 200])));
        img.save(&raw_jpeg_path).unwrap();

        // Build a valid JPEG with an APP1 EXIF Orientation=6 (Rotate90) + >64 KiB padding COM segment
        // to exercise multi-chunk single-pass HashingReader + orientation dimension swapping.
        let mut jpeg_bytes = fs::read(&raw_jpeg_path).unwrap();
        let mut exif = b"Exif\0\0II\x2a\x00\x08\x00\x00\x00".to_vec();
        exif.extend_from_slice(&1u16.to_le_bytes()); // 1 IFD0 entry
        exif.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation tag
        exif.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        exif.extend_from_slice(&1u32.to_le_bytes()); // count
        exif.extend_from_slice(&6u16.to_le_bytes()); // Rotate90
        exif.extend_from_slice(&0u16.to_le_bytes());
        exif.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
        let mut app1 = vec![0xff, 0xe1];
        app1.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        app1.extend_from_slice(&exif);

        // Two 40 KiB COM segments (> 64 KiB total before SOF/SOS)
        let mut com = vec![0xff, 0xfe];
        com.extend_from_slice(&40_002u16.to_be_bytes());
        com.resize(com.len() + 40_000, 0x42);

        let mut rotated = Vec::new();
        rotated.extend_from_slice(&jpeg_bytes[..2]);
        rotated.extend_from_slice(&app1);
        rotated.extend_from_slice(&com);
        rotated.extend_from_slice(&com);
        rotated.extend_from_slice(&jpeg_bytes[2..]);
        fs::write(&rotated_jpeg_path, &rotated).unwrap();
        jpeg_bytes.clear();

        fs::write(&corrupt_jpeg_path, b"not a jpeg at all").unwrap();

        let rgba = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            12,
            10,
            image::Rgba([10, 20, 30, 128]),
        ));
        rgba.save(&alpha_png_path).unwrap();

        let inventory = scan_collection(directory.path()).unwrap();
        assert_eq!(inventory.images.len(), 3);
        assert_eq!(inventory.unsupported.len(), 1);
        assert_eq!(
            inventory.unsupported[0].relative_path,
            PathBuf::from("c_corrupt.jpg")
        );

        assert_eq!(
            inventory.images[0].relative_path,
            PathBuf::from("a_plain.jpg")
        );
        assert_eq!(
            (inventory.images[0].width, inventory.images[0].height),
            (32, 16)
        );
        assert!(inventory.images[0].sha256.is_empty());
        assert!(!inventory.images[0].has_alpha);

        assert_eq!(
            inventory.images[1].relative_path,
            PathBuf::from("b_rotated.jpg")
        );
        assert_eq!(
            (inventory.images[1].width, inventory.images[1].height),
            (16, 32)
        );
        assert!(inventory.images[1].sha256.is_empty());

        assert_eq!(
            inventory.images[2].relative_path,
            PathBuf::from("d_alpha.png")
        );
        assert_eq!(
            (inventory.images[2].width, inventory.images[2].height),
            (12, 10)
        );
        assert!(inventory.images[2].has_alpha);
        assert!(inventory.images[2].sha256.is_empty());

        let (screening, _, exhaustive) = select_benchmark_images(&inventory.images, 10, 10, 10, 10);
        assert!(exhaustive);
        assert_eq!(screening[0].sha256, hash_file(&raw_jpeg_path).unwrap());
        assert_eq!(screening[1].sha256, hash_file(&rotated_jpeg_path).unwrap());
        assert_eq!(screening[2].sha256, hash_file(&alpha_png_path).unwrap());
    }

    #[test]
    fn size_bucketed_lazy_dedup_collapses_exact_duplicates_and_keeps_same_size_distinct_files() {
        let directory = tempfile::tempdir().unwrap();
        let copy_a = directory.path().join("a_copy.png");
        let copy_b = directory.path().join("b_copy.png");
        let same_size_diff = directory.path().join("c_same_size_diff.png");
        let unique_size = directory.path().join("d_unique.png");

        // Use raw uncompressed-like identical-size PNGs (solid colors of 16x16 produce equal sizes).
        DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 16, Rgb([10, 20, 30])))
            .save(&copy_a)
            .unwrap();
        fs::copy(&copy_a, &copy_b).unwrap();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 16, Rgb([200, 150, 100])))
            .save(&same_size_diff)
            .unwrap();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(24, 24, Rgb([50, 90, 130])))
            .save(&unique_size)
            .unwrap();

        let inventory = scan_collection(directory.path()).unwrap();
        assert_eq!(inventory.images.len(), 4);
        assert!(inventory.images.iter().all(|img| img.sha256.is_empty()));

        // Exhaustive threshold = 2: 3 unique files (copy_a == copy_b collapsed) triggers sampling.
        let (screening, validation, exhaustive) =
            select_benchmark_images(&inventory.images, 2, 3, 2, 1);
        assert!(!exhaustive);
        assert_eq!(screening.len() + validation.len(), 3);
        let hashes: std::collections::HashSet<_> = screening
            .iter()
            .chain(&validation)
            .map(|img| img.sha256.as_str())
            .collect();
        assert_eq!(hashes.len(), 3);
        assert!(hashes.iter().all(|h| h.len() == 64));
    }

    #[test]
    fn select_benchmark_images_populates_visual_stats_lazily_when_sampling() {
        let directory = tempfile::tempdir().unwrap();
        for (name, rgb) in [
            ("dark.png", [20, 20, 20]),
            ("mid.png", [120, 120, 120]),
            ("bright.png", [240, 240, 240]),
        ] {
            let img = DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 16, Rgb(rgb)));
            img.save(directory.path().join(name)).unwrap();
        }
        let inventory = scan_collection(directory.path()).unwrap();
        assert!(inventory.images.iter().all(|img| img.stats.is_unset()));

        let (screening, validation, exhaustive) =
            select_benchmark_images(&inventory.images, 1, 3, 1, 2);
        assert!(!exhaustive);
        assert!(
            screening
                .iter()
                .chain(&validation)
                .all(|img| img.stats.brightness > 0.0)
        );
    }

    #[test]
    fn rgb_jpeg_with_adobe_app14_transform_zero_is_accepted() {
        let directory = tempfile::tempdir().unwrap();
        let plain = directory.path().join("plain.jpg");
        let rgb_adobe = directory.path().join("rgb_adobe.jpg");
        DynamicImage::ImageRgb8(RgbImage::from_pixel(16, 16, Rgb([60, 120, 180])))
            .save(&plain)
            .unwrap();
        let raw = fs::read(&plain).unwrap();
        let _ = fs::remove_file(&plain);

        // Adobe APP14 segment with transform=0 (RGB for 3-component JPEGs, CMYK only for 4-component).
        let mut app14 = vec![0xff, 0xee, 0x00, 0x0e];
        app14.extend_from_slice(b"Adobe");
        app14.extend_from_slice(&[0, 100, 0, 0, 0, 0, 0]);
        let mut patched = Vec::new();
        patched.extend_from_slice(&raw[..2]);
        patched.extend_from_slice(&app14);
        patched.extend_from_slice(&raw[2..]);
        fs::write(&rgb_adobe, patched).unwrap();

        let inventory = scan_collection(directory.path()).unwrap();
        assert_eq!(inventory.images.len(), 1);
        assert!(inventory.unsupported.is_empty());
    }

    #[test]
    fn decode_memory_gate_bounds_concurrency_and_allows_oversized_single_decode() {
        let gate = DecodeMemoryGate::new(100);
        // Oversized single decode must proceed when nothing else is in flight.
        let oversized = gate.acquire(250);
        drop(oversized);

        let peak = AtomicU64::new(0);
        let active = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let _permit = gate.acquire(60);
                    let now = active.fetch_add(60, Ordering::SeqCst) + 60;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    active.fetch_sub(60, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(peak.load(Ordering::SeqCst), 60);
    }
}
