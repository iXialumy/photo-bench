use crate::config::AppPaths;
use crate::progress::{Progress, format_duration};
use anyhow::{Context, Result, bail};
use indicatif::ProgressBar;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Debug, Clone, Default)]
pub struct ToolPaths {
    paths: HashMap<String, PathBuf>,
}

impl ToolPaths {
    pub fn from_statuses(statuses: &[ToolStatus]) -> Self {
        Self {
            paths: statuses
                .iter()
                .filter_map(|status| status.path.clone().map(|path| (status.name.clone(), path)))
                .collect(),
        }
    }

    pub fn from_map(paths: HashMap<String, PathBuf>) -> Self {
        Self { paths }
    }

    pub fn get(&self, name: &str) -> Result<&Path> {
        self.paths
            .get(name)
            .map(PathBuf::as_path)
            .ok_or_else(|| anyhow::anyhow!("required tool `{name}` is missing"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolSource {
    System,
    Managed,
    Missing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolStatus {
    pub name: String,
    pub source: ToolSource,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
}

#[derive(Debug, Clone)]
struct PackageSpec {
    id: &'static str,
    version: &'static str,
    url: &'static str,
    sha256: &'static str,
    archive: ArchiveKind,
    provides: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
enum ArchiveKind {
    TarLzip,
    TarGzip,
    Zip,
    MozjpegSource,
    ExifToolSource,
}

const JXL_TOOLS: &[&str] = &["cjxl", "djxl", "ssimulacra2", "butteraugli_main", "jxlinfo"];
const AVIF_TOOLS: &[&str] = &["avifenc", "avifdec"];
const WEBP_TOOLS: &[&str] = &["cwebp", "dwebp"];
const MOZJPEG_TOOLS: &[&str] = &["cjpeg", "djpeg"];
const EXIFTOOLS: &[&str] = &["exiftool"];

pub fn required_tool_names() -> Vec<&'static str> {
    let mut names = Vec::new();
    names.extend(JXL_TOOLS);
    names.extend(AVIF_TOOLS);
    names.extend(WEBP_TOOLS);
    names.extend(MOZJPEG_TOOLS);
    names.extend(EXIFTOOLS);
    names
}

fn packages() -> Vec<PackageSpec> {
    vec![
        PackageSpec {
            id: "jxl",
            version: "0.13.0",
            url: "https://github.com/libjxl/libjxl/releases/download/v0.13.0/jxl-linux-x86_64-static.tar.lz",
            sha256: "637599dae477dbb4e6d6ee71b0554e8a65c20dc25fd2892cf2bebb935d54d527",
            archive: ArchiveKind::TarLzip,
            provides: JXL_TOOLS,
        },
        PackageSpec {
            id: "avif",
            version: "1.4.2",
            url: "https://github.com/AOMediaCodec/libavif/releases/download/v1.4.2/linux-artifacts.zip",
            sha256: "faf58a670ffbfdc0e3559e6d37592cff277c447dd39453f1cd1d7d7f5a20b8ef",
            archive: ArchiveKind::Zip,
            provides: AVIF_TOOLS,
        },
        PackageSpec {
            id: "webp",
            version: "1.6.0",
            url: "https://storage.googleapis.com/downloads.webmproject.org/releases/webp/libwebp-1.6.0-linux-x86-64.tar.gz",
            sha256: "1c5ffab71efecefa0e3c23516c3a3a1dccb45cc310ae1095c6f14ae268e38067",
            archive: ArchiveKind::TarGzip,
            provides: WEBP_TOOLS,
        },
        PackageSpec {
            id: "mozjpeg",
            version: "08265790774cd0714832c9e675522acbe5581437",
            url: "https://github.com/mozilla/mozjpeg/archive/08265790774cd0714832c9e675522acbe5581437.tar.gz",
            sha256: "b680167bd5d9afebdd576a12f8c49d2c9066a3b92ef96a2b2c5f7829b8600fe5",
            archive: ArchiveKind::MozjpegSource,
            provides: MOZJPEG_TOOLS,
        },
        PackageSpec {
            id: "exiftool",
            version: "13.68",
            url: "https://sourceforge.net/projects/exiftool/files/Image-ExifTool-13.68.tar.gz/download",
            sha256: "5924f8d1c12f1ac2327eaa0fc59516506d3ae14fdaf5e691b025a0946c2453ef",
            archive: ArchiveKind::ExifToolSource,
            provides: EXIFTOOLS,
        },
    ]
    .into_iter()
    .filter(|package| {
        std::env::consts::ARCH == "x86_64"
            || !matches!(package.id, "jxl" | "avif" | "webp")
    })
    .collect()
}

pub fn detect_tools(paths: &AppPaths) -> Vec<ToolStatus> {
    required_tool_names()
        .into_iter()
        .map(|name| detect_tool(paths, name))
        .collect()
}

fn detect_tool(paths: &AppPaths, name: &str) -> ToolStatus {
    let managed = paths.tool_cache.join("bin").join(name);
    let managed_status = managed.is_file().then(|| ToolStatus {
        name: name.to_string(),
        source: ToolSource::Managed,
        version: tool_version(&managed),
        path: Some(managed),
    });
    if managed_status
        .as_ref()
        .is_some_and(tool_version_is_acceptable)
    {
        return managed_status.expect("managed status checked");
    }
    if let Ok(path) = which::which(name) {
        let system_status = ToolStatus {
            name: name.to_string(),
            source: ToolSource::System,
            version: tool_version(&path),
            path: Some(path),
        };
        if tool_version_is_acceptable(&system_status) || managed_status.is_none() {
            return system_status;
        }
    }
    if let Some(managed_status) = managed_status {
        return managed_status;
    }
    ToolStatus {
        name: name.to_string(),
        source: ToolSource::Missing,
        path: None,
        version: None,
    }
}

fn tool_version(path: &Path) -> Option<String> {
    if path.file_name().is_some_and(|name| {
        name == "ssimulacra2" || name == "butteraugli_main" || name == "jxlinfo"
    }) {
        Command::new(path).output().ok()?;
        let bytes = fs::read(path).ok()?;
        let digest = Sha256::digest(&bytes);
        let fingerprint = digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let sibling_version = path
            .with_file_name("cjxl")
            .is_file()
            .then(|| tool_version(&path.with_file_name("cjxl")))
            .flatten();
        return Some(match sibling_version {
            Some(version) => format!("{version} binary-sha256:{fingerprint}"),
            None => format!("binary-sha256:{fingerprint}"),
        });
    }
    let attempts: &[&[&str]] = if path.file_name().is_some_and(|name| name == "exiftool") {
        &[&["-ver"], &["--version"], &["-version"]]
    } else {
        &[&["--version"], &["-version"], &["-ver"]]
    };
    for args in attempts {
        let Ok(output) = Command::new(path).args(*args).output() else {
            continue;
        };
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let text = format!("{stdout}{stderr}");
            if let Some(line) = text.lines().find(|line| !line.trim().is_empty()) {
                return Some(line.trim().chars().take(160).collect());
            }
        }
    }
    None
}

fn tool_version_is_acceptable(status: &ToolStatus) -> bool {
    if status.version.is_none() {
        return false;
    }
    if matches!(status.name.as_str(), "cjpeg" | "djpeg") {
        return status
            .version
            .as_deref()
            .is_some_and(|version| version.to_ascii_lowercase().contains("mozjpeg"));
    }
    if !matches!(status.name.as_str(), "avifenc" | "avifdec") {
        return true;
    }
    let Some(version) = &status.version else {
        return false;
    };
    let Some((major, minor, _)) = parse_semver(version) else {
        return false;
    };
    (major, minor) >= (1, 4)
}

fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let token = version
        .split_whitespace()
        .find(|token| token.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts
        .next()
        .and_then(|part| part.split('-').next()?.parse().ok())
        .unwrap_or(0);
    Some((major, minor, patch))
}

pub fn missing_tools(statuses: &[ToolStatus]) -> Vec<String> {
    statuses
        .iter()
        .filter(|status| {
            status.source == ToolSource::Missing || !tool_version_is_acceptable(status)
        })
        .map(|status| status.name.clone())
        .collect()
}

pub fn install_missing(
    paths: &AppPaths,
    statuses: &[ToolStatus],
    progress: &Progress,
) -> Result<Vec<String>> {
    let missing = missing_tools(statuses);
    if missing.is_empty() {
        return Ok(Vec::new());
    }
    let jobs: Vec<(PackageSpec, Vec<&'static str>)> = packages()
        .into_iter()
        .filter_map(|package| {
            let needed: Vec<_> = package
                .provides
                .iter()
                .copied()
                .filter(|tool| missing.iter().any(|missing| missing == tool))
                .collect();
            (!needed.is_empty()).then_some((package, needed))
        })
        .collect();
    let overall = progress.bar(
        jobs.len() as u64,
        "{spinner} installing [{bar:30}] {pos}/{len} packages  {elapsed}",
    );
    let results: Vec<Result<()>> = std::thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .iter()
            .map(|(package, _)| {
                let row = progress.detail_bar(0, "  {spinner} {prefix:<20} {msg}", &overall);
                row.set_prefix(format!("{} {:.12}", package.id, package.version));
                let overall = &overall;
                scope.spawn(move || {
                    let started = Instant::now();
                    let result = install_package(paths, package, &row);
                    row.finish_and_clear();
                    overall.inc(1);
                    progress.log(match &result {
                        Ok(()) => format!(
                            "✓ {} {}  {}",
                            package.id,
                            package.version,
                            format_duration(started.elapsed())
                        ),
                        Err(error) => format!("✗ {} {}: {error:#}", package.id, package.version),
                    });
                    result
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("tool install thread panicked"))
            .collect()
    });
    overall.finish_and_clear();
    let mut installed = Vec::new();
    let mut errors = Vec::new();
    for ((package, needed), result) in jobs.iter().zip(results) {
        match result {
            Ok(()) => installed.extend(needed.iter().map(|tool| tool.to_string())),
            Err(error) => errors.push(format!("{}: {error:#}", package.id)),
        }
    }
    if !errors.is_empty() {
        bail!("tool installation failed: {}", errors.join("; "));
    }

    let still_missing: Vec<_> = missing
        .iter()
        .filter(|tool| {
            let status = detect_tool(paths, tool);
            status.source == ToolSource::Missing || !tool_version_is_acceptable(&status)
        })
        .cloned()
        .collect();
    if !still_missing.is_empty() {
        bail!(
            "some tools could not be installed automatically: {}. Install them with your system package manager or inspect the tool cache error above.",
            still_missing.join(", ")
        );
    }
    Ok(installed)
}

fn install_package(paths: &AppPaths, package: &PackageSpec, step: &ProgressBar) -> Result<()> {
    paths.ensure_dirs()?;
    let downloads = paths.tool_cache.join("downloads");
    let packages_dir = paths.tool_cache.join("packages");
    let bin_dir = paths.tool_cache.join("bin");
    fs::create_dir_all(&downloads)?;
    fs::create_dir_all(&packages_dir)?;
    fs::create_dir_all(&bin_dir)?;

    let archive_path = downloads.join(format!(
        "{}-{}{}",
        package.id,
        package.version,
        archive_extension(package.archive)
    ));
    if !archive_path.exists() {
        step.set_message("downloading");
        download(package.url, &archive_path)?;
    }
    step.set_message("verifying");
    if let Err(error) = verify_sha256(&archive_path, package.sha256) {
        let _ = fs::remove_file(&archive_path);
        return Err(error
            .context("downloaded archive checksum mismatch; removed partial or corrupt archive"));
    }

    let package_dir = packages_dir.join(format!("{}-{}", package.id, package.version));
    if package_dir.exists() {
        fs::remove_dir_all(&package_dir)?;
    }
    fs::create_dir_all(&package_dir)?;
    step.set_message("extracting");
    extract_package(package, &archive_path, &package_dir)?;
    step.set_message(match package.archive {
        ArchiveKind::MozjpegSource => "building",
        _ => "installing",
    });
    install_provided_tools(package, &package_dir, &bin_dir)?;
    Ok(())
}

fn archive_extension(kind: ArchiveKind) -> &'static str {
    match kind {
        ArchiveKind::TarLzip => ".tar.lz",
        ArchiveKind::TarGzip | ArchiveKind::MozjpegSource | ArchiveKind::ExifToolSource => {
            ".tar.gz"
        }
        ArchiveKind::Zip => ".zip",
    }
}

fn download(url: &str, destination: &Path) -> Result<()> {
    let status = Command::new("curl")
        .args(["-L", "--fail", "--silent", "--show-error", "-o"])
        .arg(destination)
        .arg(url)
        .status()
        .context("running curl; install curl or install the missing tools manually")?;
    if !status.success() {
        bail!("download failed for {url}");
    }
    Ok(())
}

fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    let bytes = fs::read(path)?;
    let digest = Sha256::digest(&bytes);
    let actual = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if actual != expected {
        bail!(
            "checksum mismatch for {}: expected {expected}, got {actual}",
            path.display()
        );
    }
    Ok(())
}

fn extract_package(package: &PackageSpec, archive: &Path, destination: &Path) -> Result<()> {
    match package.archive {
        ArchiveKind::TarLzip => {
            let archive_file = fs::File::open(archive)?;
            let decoder = lzma_rust2::LzipReader::new(std::io::BufReader::new(archive_file));
            tar::Archive::new(decoder).unpack(destination)?;
            Ok(())
        }
        ArchiveKind::TarGzip | ArchiveKind::MozjpegSource | ArchiveKind::ExifToolSource => {
            run(Command::new("tar")
                .arg("-xzf")
                .arg(archive)
                .arg("-C")
                .arg(destination))
        }
        ArchiveKind::Zip => run(Command::new("unzip")
            .arg("-qq")
            .arg(archive)
            .arg("-d")
            .arg(destination)),
    }
}

fn run(command: &mut Command) -> Result<()> {
    let output = command.output()?;
    if !output.status.success() {
        bail!(
            "{:?} failed: {}",
            command,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn install_provided_tools(package: &PackageSpec, package_dir: &Path, bin_dir: &Path) -> Result<()> {
    match package.archive {
        ArchiveKind::MozjpegSource => install_mozjpeg(package, package_dir, bin_dir),
        ArchiveKind::ExifToolSource => install_exiftool(package_dir, bin_dir),
        _ => {
            for tool in package.provides {
                let source = find_file(package_dir, tool).ok_or_else(|| {
                    anyhow::anyhow!("{} not found in extracted {} package", tool, package.id)
                })?;
                let destination = bin_dir.join(tool);
                fs::copy(&source, &destination)?;
                make_executable(&destination)?;
            }
            Ok(())
        }
    }
}

fn install_mozjpeg(package: &PackageSpec, package_dir: &Path, bin_dir: &Path) -> Result<()> {
    if which::which("cmake").is_err() {
        bail!(
            "MozJPEG has no official Linux binary; managed installation needs cmake available on the system. Install cmake with your system package manager or install cjpeg/djpeg manually."
        );
    }
    let source = find_source_dir(package_dir, "mozjpeg")?;
    let build = package_dir.join("build");
    run(Command::new("cmake")
        .arg("-S")
        .arg(&source)
        .arg("-B")
        .arg(&build)
        .arg("-DCMAKE_BUILD_TYPE=Release")
        .arg("-DBUILD_SHARED_LIBS=FALSE")
        .arg("-DPNG_SUPPORTED=FALSE")
        .arg("-DWITH_SIMD=1"))?;
    run(Command::new("cmake")
        .arg("--build")
        .arg(&build)
        .arg("--parallel"))?;
    for tool in package.provides {
        let built_name = format!("{tool}-static");
        let source_path = find_file(&build, &built_name)
            .ok_or_else(|| anyhow::anyhow!("{} not found after MozJPEG build", built_name))?;
        let destination = bin_dir.join(tool);
        fs::copy(&source_path, &destination)?;
        make_executable(&destination)?;
    }
    Ok(())
}

fn install_exiftool(package_dir: &Path, bin_dir: &Path) -> Result<()> {
    let source = find_source_dir(package_dir, "Image-ExifTool")?;
    let target_dir = package_dir.join("exiftool-runtime");
    copy_directory(&source, &target_dir)?;
    let wrapper = bin_dir.join("exiftool");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexec perl \"{}\" \"$@\"\n",
            target_dir.join("exiftool").display()
        ),
    )?;
    make_executable(&wrapper)?;
    Ok(())
}

fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    for entry in walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|entry| entry.ok())
    {
        if entry.file_type().is_file() && entry.file_name() == name {
            return Some(entry.path().to_path_buf());
        }
    }
    None
}

fn find_source_dir(root: &Path, prefix: &str) -> Result<PathBuf> {
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.is_dir()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        {
            return Ok(path);
        }
    }
    bail!(
        "source directory starting with {prefix} not found in {}",
        root.display()
    )
}

fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    for entry in walkdir::WalkDir::new(source) {
        let entry = entry?;
        let relative = entry.path().strip_prefix(source)?;
        let target = destination.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn make_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_mode(permissions.mode() | 0o111);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_checksums_are_sha256_hex() {
        for package in packages() {
            assert_eq!(package.sha256.len(), 64);
            assert!(
                package
                    .sha256
                    .chars()
                    .all(|character| character.is_ascii_hexdigit())
            );
        }
    }

    #[test]
    fn all_required_tools_have_a_package() {
        let provided: Vec<_> = packages()
            .iter()
            .flat_map(|package| package.provides.iter().copied())
            .collect();
        for tool in required_tool_names() {
            assert!(provided.contains(&tool), "{tool} is not provided");
        }
    }
    #[test]
    fn jpeg_tools_must_be_mozjpeg() {
        fn status(version: &str) -> ToolStatus {
            ToolStatus {
                name: "cjpeg".into(),
                source: ToolSource::System,
                path: None,
                version: Some(version.into()),
            }
        }
        assert!(tool_version_is_acceptable(&status("mozjpeg version 5.0.0")));
        assert!(!tool_version_is_acceptable(&status(
            "libjpeg-turbo version 3.0.0"
        )));
    }

    #[test]
    fn avif_tool_versions_require_png_orientation_support() {
        assert!(parse_semver("Version: 1.4.2 (dav1d)").unwrap() >= (1, 4, 0));
        assert!(parse_semver("Version: 1.3.0").unwrap() < (1, 4, 0));
    }
}
