use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppConfig {
    pub general: GeneralConfig,
    pub benchmark: BenchmarkConfig,
    pub selection: SelectionConfig,
    pub codecs: CodecConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub default_profile: String,
    pub copy_unsupported: bool,
    pub strict_metadata: bool,
    pub remove_gps: bool,
    pub allow_tool_version_drift: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BenchmarkConfig {
    pub exhaustive_threshold: usize,
    pub sampled_total: usize,
    pub screening_images: usize,
    pub validation_images: usize,
    pub refinement_budget: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectionConfig {
    pub near_tie_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CodecConfig {
    pub allowlist: Vec<String>,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            default_profile: "default".to_string(),
            copy_unsupported: false,
            strict_metadata: false,
            remove_gps: false,
            allow_tool_version_drift: false,
        }
    }
}

impl Default for BenchmarkConfig {
    fn default() -> Self {
        Self {
            exhaustive_threshold: 50,
            sampled_total: 100,
            screening_images: 30,
            validation_images: 70,
            refinement_budget: 12,
        }
    }
}

impl Default for SelectionConfig {
    fn default() -> Self {
        Self {
            near_tie_percent: 1.0,
        }
    }
}

impl Default for CodecConfig {
    fn default() -> Self {
        Self {
            allowlist: vec![
                "jxl".to_string(),
                "avif".to_string(),
                "webp".to_string(),
                "mozjpeg".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_file: PathBuf,
    pub profiles_dir: PathBuf,
    pub tool_cache: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .context("HOME is not set")?;
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let cache_home = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"));
        let root = config_home.join("photo-bench");
        Ok(Self {
            config_file: root.join("config.toml"),
            profiles_dir: root.join("profiles"),
            tool_cache: cache_home.join("photo-bench").join("tools"),
        })
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.profiles_dir)?;
        fs::create_dir_all(&self.tool_cache)?;
        Ok(())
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

impl AppConfig {
    pub fn load(paths: &AppPaths) -> Result<Self> {
        if !paths.config_file.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(&paths.config_file)
            .with_context(|| format!("reading {}", paths.config_file.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", paths.config_file.display()))
    }

    pub fn write_default(paths: &AppPaths) -> Result<()> {
        paths.ensure_dirs()?;
        if paths.config_file.exists() {
            return Ok(());
        }
        let text = toml::to_string_pretty(&Self::default())?;
        fs::write(&paths.config_file, text)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_aligned_policy() {
        let config = AppConfig::default();
        assert_eq!(config.benchmark.exhaustive_threshold, 50);
        assert_eq!(config.benchmark.screening_images, 30);
        assert_eq!(config.benchmark.validation_images, 70);
        assert_eq!(config.benchmark.refinement_budget, 12);
        assert_eq!(config.selection.near_tie_percent, 1.0);
        assert_eq!(config.codecs.allowlist, ["jxl", "avif", "webp", "mozjpeg"]);
    }

    #[test]
    fn config_round_trips_toml() {
        let config = AppConfig::default();
        let text = toml::to_string(&config).unwrap();
        let parsed: AppConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.general.default_profile, "default");
    }
}
