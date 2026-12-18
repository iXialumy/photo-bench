use crate::benchmark::{Stage, VariantMeasurement};
use crate::codec::{CodecKind, CodecRegistry, FidelityClass};
use anyhow::{Result, bail};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct BenchmarkDatabase {
    connection: Connection,
}

impl BenchmarkDatabase {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS runs (
                id INTEGER PRIMARY KEY,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                input_root TEXT NOT NULL,
                workdir TEXT NOT NULL,
                profile_name TEXT NOT NULL,
                profile_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS measurements (
                run_id INTEGER NOT NULL,
                image_sha256 TEXT NOT NULL,
                image_path TEXT NOT NULL,
                stage TEXT NOT NULL,
                codec TEXT NOT NULL,
                fidelity TEXT NOT NULL,
                settings_json TEXT NOT NULL,
                approximation INTEGER NOT NULL,
                encode_ms INTEGER NOT NULL,
                output_size INTEGER NOT NULL,
                ssimulacra2 REAL,
                butteraugli_max REAL,
                butteraugli_pnorm REAL,
                error TEXT
            );
            CREATE INDEX IF NOT EXISTS measurements_lookup
                ON measurements(run_id, image_sha256, stage, codec, fidelity, settings_json);",
        )?;
        ensure_column(
            &connection,
            "runs",
            "tool_versions_json",
            "ALTER TABLE runs ADD COLUMN tool_versions_json TEXT NOT NULL DEFAULT ''",
        )?;
        Ok(Self { connection })
    }

    pub fn insert_run(
        &self,
        input_root: &Path,
        workdir: &Path,
        profile_name: &str,
        profile_json: &str,
        tool_versions_json: &str,
    ) -> Result<i64> {
        self.connection.execute(
            "INSERT INTO runs(input_root, workdir, profile_name, profile_json, tool_versions_json) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                input_root.to_string_lossy(),
                workdir.to_string_lossy(),
                profile_name,
                profile_json,
                tool_versions_json
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    pub fn insert_measurements(
        &self,
        run_id: i64,
        measurements: &[VariantMeasurement],
    ) -> Result<()> {
        let transaction = self.connection.unchecked_transaction()?;
        {
            let mut statement = transaction.prepare(
                "INSERT INTO measurements(
                    run_id, image_sha256, image_path, stage, codec, fidelity, settings_json,
                    approximation, encode_ms, output_size, ssimulacra2, butteraugli_max,
                    butteraugli_pnorm, error
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            for measurement in measurements {
                statement.execute(params![
                    run_id,
                    measurement.image_sha256,
                    measurement.image_path.to_string_lossy(),
                    stage_name(measurement.stage),
                    measurement.codec.to_string(),
                    measurement.fidelity.to_string(),
                    serde_json::to_string(&measurement.settings)?,
                    measurement.approximation as i64,
                    measurement.encode_ms as i64,
                    measurement.output_size as i64,
                    finite_option(measurement.ssimulacra2),
                    finite_option(measurement.butteraugli_max),
                    finite_option(measurement.butteraugli_pnorm),
                    measurement.error,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn load_reusable_measurements(
        &self,
        input_root: &Path,
        workdir: &Path,
        tool_versions_json: &str,
        codecs: &CodecRegistry,
    ) -> Result<Vec<VariantMeasurement>> {
        let mut statement = self.connection.prepare(
            "SELECT m.image_sha256, m.image_path, m.stage, m.codec, m.fidelity, m.settings_json,
                    m.approximation, m.encode_ms, m.output_size, m.ssimulacra2, m.butteraugli_max,
                    m.butteraugli_pnorm, m.error, r.tool_versions_json
             FROM measurements m
             JOIN runs r ON r.id = m.run_id
             WHERE r.input_root = ?1 AND r.workdir = ?2",
        )?;
        let rows = statement.query_map(
            params![input_root.to_string_lossy(), workdir.to_string_lossy()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, Option<f64>>(9)?,
                    row.get::<_, Option<f64>>(10)?,
                    row.get::<_, Option<f64>>(11)?,
                    row.get::<_, Option<String>>(12)?,
                    row.get::<_, String>(13)?,
                ))
            },
        )?;
        let mut measurements = Vec::new();
        for row in rows {
            let (
                image_sha256,
                image_path,
                stage,
                codec,
                fidelity,
                settings_json,
                approximation,
                encode_ms,
                output_size,
                ssimulacra2,
                butteraugli_max,
                butteraugli_pnorm,
                error,
                stored_tool_versions_json,
            ) = row?;
            let codec_kind: CodecKind = codec.parse()?;
            let image_path = PathBuf::from(image_path);
            if !tool_versions_compatible(
                &stored_tool_versions_json,
                tool_versions_json,
                codec_kind,
                &image_path,
                codecs,
            ) {
                continue;
            }
            measurements.push(VariantMeasurement {
                image_sha256,
                image_path,
                stage: parse_stage(&stage)?,
                codec: codec_kind,
                fidelity: parse_fidelity(&fidelity)?,
                settings: serde_json::from_str::<BTreeMap<String, Value>>(&settings_json)?,
                approximation: approximation != 0,
                encode_ms: encode_ms as u64,
                output_size: output_size as u64,
                ssimulacra2: ssimulacra2.unwrap_or(f64::NAN),
                butteraugli_max: butteraugli_max.unwrap_or(f64::NAN),
                butteraugli_pnorm: butteraugli_pnorm.unwrap_or(f64::NAN),
                error,
            });
        }
        Ok(measurements)
    }
}

fn ensure_column(
    connection: &Connection,
    table: &str,
    column: &str,
    alteration: &str,
) -> Result<()> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = statement.query_map([], |row| row.get::<_, String>(1))?;
    if columns
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .any(|name| name == column)
    {
        return Ok(());
    }
    connection.execute(alteration, [])?;
    Ok(())
}

fn tool_versions_compatible(
    stored_json: &str,
    current_json: &str,
    codec: CodecKind,
    image_path: &Path,
    codecs: &CodecRegistry,
) -> bool {
    let Ok(stored) = serde_json::from_str::<BTreeMap<String, String>>(stored_json) else {
        return false;
    };
    let Ok(current) = serde_json::from_str::<BTreeMap<String, String>>(current_json) else {
        return false;
    };
    let Ok(adapter) = codecs.get(codec) else {
        return false;
    };
    let mut relevant = vec![
        "ssimulacra2",
        "butteraugli_main",
        adapter.encoder_tool(),
        adapter.decoder_tool(),
    ];
    if image_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("avif"))
    {
        relevant.push("avifdec");
    }
    relevant.into_iter().all(|tool| {
        matches!(
            (stored.get(tool), current.get(tool)),
            (Some(stored_version), Some(current_version))
                if stored_version == current_version
        )
    })
}

fn finite_option(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Screening => "screening",
        Stage::Validation => "validation",
    }
}

fn parse_stage(value: &str) -> Result<Stage> {
    match value {
        "screening" => Ok(Stage::Screening),
        "validation" => Ok(Stage::Validation),
        other => bail!("unknown stage `{other}`"),
    }
}

fn parse_fidelity(value: &str) -> Result<FidelityClass> {
    match value {
        "full-chroma" => Ok(FidelityClass::FullChroma),
        "quarter-chroma" => Ok(FidelityClass::QuarterChroma),
        "source-exact" => Ok(FidelityClass::SourceExact),
        other => bail!("unknown fidelity `{other}`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reusable_measurements_ignore_unrelated_tool_changes() {
        let stored = serde_json::json!({
            "ssimulacra2": "a",
            "butteraugli_main": "b",
            "cwebp": "c",
            "dwebp": "d",
            "cjxl": "old"
        })
        .to_string();
        let current = serde_json::json!({
            "ssimulacra2": "a",
            "butteraugli_main": "b",
            "cwebp": "c",
            "dwebp": "d"
        })
        .to_string();
        let codecs = CodecRegistry::builtin();
        assert!(tool_versions_compatible(
            &stored,
            &current,
            CodecKind::WebP,
            Path::new("photo.jpg"),
            &codecs,
        ));
        let changed = current.replace("\"d\"", "\"changed\"");
        assert!(!tool_versions_compatible(
            &stored,
            &changed,
            CodecKind::WebP,
            Path::new("photo.jpg"),
            &codecs,
        ));
    }
}
