use crate::pipeline::ToolPaths;
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy)]
pub struct MetricValues {
    pub ssimulacra2: f64,
    pub butteraugli_max: f64,
    pub butteraugli_pnorm: f64,
}

pub fn measure(reference: &Path, distorted: &Path, tools: &ToolPaths) -> Result<MetricValues> {
    let (butteraugli_max, butteraugli_pnorm) = butteraugli(reference, distorted, tools)?;
    Ok(MetricValues {
        ssimulacra2: ssimulacra2(reference, distorted, tools)?,
        butteraugli_max,
        butteraugli_pnorm,
    })
}

pub fn ssimulacra2(reference: &Path, distorted: &Path, tools: &ToolPaths) -> Result<f64> {
    let output = Command::new(tools.get("ssimulacra2")?)
        .arg(reference)
        .arg(distorted)
        .output()
        .context("running ssimulacra2")?;
    if !output.status.success() {
        bail!(
            "ssimulacra2 failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    parse_first_float(&output.stdout)
        .ok_or_else(|| anyhow::anyhow!("could not parse ssimulacra2 output"))
}

pub fn butteraugli(reference: &Path, distorted: &Path, tools: &ToolPaths) -> Result<(f64, f64)> {
    let output = Command::new(tools.get("butteraugli_main")?)
        .arg(reference)
        .arg(distorted)
        .output()
        .context("running butteraugli_main")?;
    if !output.status.success() {
        bail!(
            "butteraugli_main failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let max = text
        .lines()
        .next()
        .and_then(|line| line.trim().parse::<f64>().ok())
        .ok_or_else(|| anyhow::anyhow!("could not parse butteraugli max-norm"))?;
    let pnorm = text
        .lines()
        .find_map(|line| line.strip_prefix("3-norm:")?.trim().parse::<f64>().ok())
        .unwrap_or(f64::NAN);
    Ok((max, pnorm))
}

fn parse_first_float(bytes: &[u8]) -> Option<f64> {
    String::from_utf8_lossy(bytes)
        .split_whitespace()
        .find_map(|token| token.parse::<f64>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_first_float() {
        assert_eq!(parse_first_float(b"95.25000000\n"), Some(95.25));
    }
}
