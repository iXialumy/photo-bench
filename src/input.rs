use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageReader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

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
    if !root.is_dir() {
        bail!("input directory {} does not exist", root.display());
    }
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
        }
    }
    paths.sort();
    for path in paths {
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
    }
    Ok(InputInventory {
        images,
        unsupported,
        sidecars,
    })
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
        let icc = png_decoder.icc_profile()?;
        let image = DynamicImage::from_decoder(png_decoder)?;
        let _ = fs::remove_file(temporary);
        // avifdec applies orientation while writing PNG.
        return Ok((image, icc, true));
    }
    let mut decoder = ImageReader::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let icc = decoder.icc_profile()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok((image, icc, false))
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path)?;
    Ok(Sha256::digest(&bytes)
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

fn avif_is_animated(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut bytes = [0u8; 256];
    let Ok(length) = file.read(&mut bytes) else {
        return false;
    };
    bytes[..length].windows(4).any(|window| window == b"avis")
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
        let file = fs::File::options()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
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

        let avif = b"\0\0\0\x20ftypavis\0\0\0\0avifavis";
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
