use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Write},
    path::Path,
};

use color_eyre::eyre::{bail, Result, WrapErr};
use serde::{Deserialize, Serialize};

use crate::vision::{HeadFeatures, HEAD_FEATURE_COUNT};

pub const CALIBRATION_SCHEMA_VERSION: u32 = 1;
const DEFAULT_PROTOTYPE: &str = "center";

fn default_prototype() -> String {
    DEFAULT_PROTOTYPE.to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationProfile {
    pub label: String,
    #[serde(default = "default_prototype")]
    pub prototype: String,
    pub sample_count: u32,
    pub mean: HeadFeatures,
    pub standard_deviation: HeadFeatures,
}

impl CalibrationProfile {
    pub fn from_samples(label: String, samples: &[HeadFeatures]) -> Result<Self> {
        Self::from_prototype_samples(label, DEFAULT_PROTOTYPE.to_owned(), samples)
    }

    pub fn from_prototype_samples(
        label: String,
        prototype: String,
        samples: &[HeadFeatures],
    ) -> Result<Self> {
        validate_label(&label)?;
        validate_prototype(&prototype)?;
        if samples.is_empty() {
            bail!("calibration requires at least one face sample");
        }
        if samples.len() > u32::MAX as usize {
            bail!("calibration sample count exceeds storage limits");
        }

        let mut mean = [0.0_f64; HEAD_FEATURE_COUNT];
        let mut squared_differences = [0.0_f64; HEAD_FEATURE_COUNT];
        for (index, sample) in samples.iter().enumerate() {
            let count = (index + 1) as f64;
            for (feature_index, value) in sample.to_array().into_iter().enumerate() {
                if !value.is_finite() {
                    bail!("calibration features must be finite");
                }
                let value = f64::from(value);
                let delta = value - mean[feature_index];
                mean[feature_index] += delta / count;
                let delta_after_mean = value - mean[feature_index];
                squared_differences[feature_index] += delta * delta_after_mean;
            }
        }

        let variance_divisor = samples.len().saturating_sub(1) as f64;
        let mut standard_deviation = [0.0_f32; HEAD_FEATURE_COUNT];
        if variance_divisor > 0.0 {
            for (output, squared_difference) in
                standard_deviation.iter_mut().zip(squared_differences)
            {
                *output = (squared_difference / variance_divisor).sqrt() as f32;
            }
        }

        Ok(Self {
            label,
            prototype,
            sample_count: samples.len() as u32,
            mean: HeadFeatures::from_array(mean.map(|value| value as f32)),
            standard_deviation: HeadFeatures::from_array(standard_deviation),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationSet {
    pub schema_version: u32,
    pub profiles: Vec<CalibrationProfile>,
}

impl Default for CalibrationSet {
    fn default() -> Self {
        Self {
            schema_version: CALIBRATION_SCHEMA_VERSION,
            profiles: Vec::new(),
        }
    }
}

impl CalibrationSet {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let file = File::open(path)
            .wrap_err_with(|| format!("failed to open calibration: {}", path.display()))?;
        let calibration: Self = serde_json::from_reader(BufReader::new(file))
            .wrap_err_with(|| format!("failed to parse calibration: {}", path.display()))?;
        if calibration.schema_version != CALIBRATION_SCHEMA_VERSION {
            bail!(
                "unsupported calibration schema version {}; expected {}",
                calibration.schema_version,
                CALIBRATION_SCHEMA_VERSION
            );
        }
        Ok(calibration)
    }

    pub fn upsert(&mut self, profile: CalibrationProfile) {
        if let Some(existing) = self.profiles.iter_mut().find(|existing| {
            existing.label == profile.label && existing.prototype == profile.prototype
        }) {
            *existing = profile;
        } else {
            self.profiles.push(profile);
        }
        self.profiles.sort_unstable_by(|left, right| {
            (&left.label, &left.prototype).cmp(&(&right.label, &right.prototype))
        });
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).wrap_err_with(|| {
                format!(
                    "failed to create calibration directory: {}",
                    parent.display()
                )
            })?;
        }
        let temporary_path = path.with_extension(format!("tmp.{}", std::process::id()));
        let result = (|| -> Result<()> {
            let file = File::create(&temporary_path).wrap_err_with(|| {
                format!(
                    "failed to create temporary calibration: {}",
                    temporary_path.display()
                )
            })?;
            let mut writer = BufWriter::new(file);
            serde_json::to_writer_pretty(&mut writer, self)?;
            writer.write_all(b"\n")?;
            writer.flush()?;
            writer.get_ref().sync_all()?;
            fs::rename(&temporary_path, path)
                .wrap_err_with(|| format!("failed to install calibration: {}", path.display()))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary_path);
        }
        result
    }
}

pub fn validate_label(label: &str) -> Result<()> {
    validate_name(label, "calibration label")
}

fn validate_prototype(prototype: &str) -> Result<()> {
    validate_name(prototype, "calibration prototype")
}

fn validate_name(value: &str, description: &str) -> Result<()> {
    if value.trim() != value || value.is_empty() {
        bail!("{description} must be non-empty and have no surrounding whitespace");
    }
    if value.len() > 64 || value.chars().any(char::is_control) {
        bail!("{description} must be at most 64 bytes and contain no control characters");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn features(value: f32) -> HeadFeatures {
        HeadFeatures::from_array([value; HEAD_FEATURE_COUNT])
    }

    #[test]
    fn summarizes_samples_with_sample_standard_deviation() {
        let profile = CalibrationProfile::from_samples(
            "left".to_owned(),
            &[features(1.0), features(2.0), features(3.0)],
        )
        .unwrap();
        assert_eq!(profile.prototype, "center");
        assert_eq!(profile.sample_count, 3);
        assert_eq!(profile.mean, features(2.0));
        assert_eq!(profile.standard_deviation, features(1.0));
    }

    #[test]
    fn rejects_invalid_profiles() {
        assert!(CalibrationProfile::from_samples("".to_owned(), &[features(1.0)]).is_err());
        assert!(CalibrationProfile::from_samples(" left".to_owned(), &[features(1.0)]).is_err());
        assert!(CalibrationProfile::from_samples("left".to_owned(), &[]).is_err());
        assert!(
            CalibrationProfile::from_samples("left".to_owned(), &[features(f32::NAN)]).is_err()
        );
    }

    #[test]
    fn upserts_and_sorts_profiles_by_label_and_prototype() {
        let mut calibration = CalibrationSet::default();
        let right = CalibrationProfile::from_samples("right".to_owned(), &[features(2.0)]).unwrap();
        let left = CalibrationProfile::from_samples("left".to_owned(), &[features(1.0)]).unwrap();
        let left_edge = CalibrationProfile::from_prototype_samples(
            "left".to_owned(),
            "left-edge".to_owned(),
            &[features(0.0)],
        )
        .unwrap();
        let updated_left =
            CalibrationProfile::from_samples("left".to_owned(), &[features(3.0)]).unwrap();
        calibration.upsert(right);
        calibration.upsert(left);
        calibration.upsert(left_edge.clone());
        calibration.upsert(updated_left.clone());

        assert_eq!(calibration.profiles.len(), 3);
        assert_eq!(calibration.profiles[0], updated_left);
        assert_eq!(calibration.profiles[1], left_edge);
        assert_eq!(calibration.profiles[2].label, "right");
    }

    #[test]
    fn defaults_old_profiles_to_center_prototype() {
        let json = r#"{"label":"left","sample_count":1,"mean":{"nose_x":0.0,"nose_y":0.0,"mouth_x":0.0,"mouth_y":0.0,"roll_radians":0.0,"face_center_x":0.0,"face_center_y":0.0,"face_width":0.0},"standard_deviation":{"nose_x":0.0,"nose_y":0.0,"mouth_x":0.0,"mouth_y":0.0,"roll_radians":0.0,"face_center_x":0.0,"face_center_y":0.0,"face_width":0.0}}"#;
        let profile: CalibrationProfile = serde_json::from_str(json).unwrap();
        assert_eq!(profile.prototype, "center");
    }

    #[test]
    fn round_trips_json() {
        let mut calibration = CalibrationSet::default();
        calibration.upsert(
            CalibrationProfile::from_samples("display-1".to_owned(), &[features(1.0)]).unwrap(),
        );
        let json = serde_json::to_string(&calibration).unwrap();
        let decoded: CalibrationSet = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, calibration);
    }

    #[test]
    fn saves_and_loads_calibration_atomically() {
        let sequence = TEST_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "nexdesk-calibration-test-{}-{sequence}",
            std::process::id()
        ));
        let path = directory.join("nested/calibration.json");
        let mut calibration = CalibrationSet::default();
        calibration.upsert(
            CalibrationProfile::from_samples("display-1".to_owned(), &[features(1.0)]).unwrap(),
        );

        calibration.save(&path).unwrap();
        assert_eq!(CalibrationSet::load(&path).unwrap(), calibration);
        assert!(!path
            .with_extension(format!("tmp.{}", std::process::id()))
            .exists());
        fs::remove_dir_all(directory).unwrap();
    }
}
