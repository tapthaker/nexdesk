use std::path::Path;

use color_eyre::eyre::{bail, Result, WrapErr};
use opencv::{
    core::{Mat, Point2f, Ptr, Rect2f, Size},
    objdetect::{FaceDetectorYN, FaceDetectorYNTrait},
    prelude::MatTraitConst,
};

pub const LANDMARK_COUNT: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectorConfig {
    pub score_threshold: f32,
    pub nms_threshold: f32,
    pub top_k: i32,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self {
            score_threshold: 0.9,
            nms_threshold: 0.3,
            top_k: 5_000,
        }
    }
}

impl DetectorConfig {
    pub fn validate(self) -> Result<Self> {
        if !self.score_threshold.is_finite() || !(0.0..=1.0).contains(&self.score_threshold) {
            bail!("face score threshold must be between zero and one");
        }
        if !self.nms_threshold.is_finite() || !(0.0..=1.0).contains(&self.nms_threshold) {
            bail!("face NMS threshold must be between zero and one");
        }
        if self.top_k <= 0 {
            bail!("face detector top-k must be greater than zero");
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceDetection {
    pub bounding_box: Rect2f,
    /// Right eye, left eye, nose tip, right mouth corner, left mouth corner.
    pub landmarks: [Point2f; LANDMARK_COUNT],
    pub score: f32,
}

impl FaceDetection {
    pub fn area(self) -> f32 {
        self.bounding_box.width.max(0.0) * self.bounding_box.height.max(0.0)
    }
}

pub fn primary_face(detections: &[FaceDetection]) -> Option<&FaceDetection> {
    detections.iter().max_by(|left, right| {
        left.area()
            .total_cmp(&right.area())
            .then_with(|| left.score.total_cmp(&right.score))
    })
}

pub struct YuNetDetector {
    detector: Ptr<FaceDetectorYN>,
}

impl YuNetDetector {
    pub fn load(model_path: &Path, input_size: Size, config: DetectorConfig) -> Result<Self> {
        let config = config.validate()?;
        if !model_path.is_file() {
            bail!("YuNet model not found: {}", model_path.display());
        }
        let model_path = model_path
            .to_str()
            .ok_or_else(|| color_eyre::eyre::eyre!("YuNet model path is not valid UTF-8"))?;
        let detector = FaceDetectorYN::create(
            model_path,
            "",
            input_size,
            config.score_threshold,
            config.nms_threshold,
            config.top_k,
            0,
            0,
        )
        .wrap_err_with(|| format!("failed to load YuNet model: {model_path}"))?;
        Ok(Self { detector })
    }

    pub fn detect(&mut self, frame: &Mat) -> Result<Vec<FaceDetection>> {
        if frame.empty() {
            bail!("cannot detect faces in an empty frame");
        }
        self.detector.set_input_size(frame.size()?)?;
        let mut faces = Mat::default();
        self.detector.detect(frame, &mut faces)?;
        parse_faces(&faces)
    }
}

fn parse_faces(faces: &Mat) -> Result<Vec<FaceDetection>> {
    if faces.rows() == 0 {
        return Ok(Vec::new());
    }
    if faces.cols() < 15 {
        bail!(
            "YuNet returned {} columns; expected at least 15",
            faces.cols()
        );
    }

    let mut detections = Vec::with_capacity(faces.rows() as usize);
    for row in 0..faces.rows() {
        let value = |column| -> opencv::Result<f32> { Ok(*faces.at_2d::<f32>(row, column)?) };
        detections.push(FaceDetection {
            bounding_box: Rect2f::new(value(0)?, value(1)?, value(2)?, value(3)?),
            landmarks: [
                Point2f::new(value(4)?, value(5)?),
                Point2f::new(value(6)?, value(7)?),
                Point2f::new(value(8)?, value(9)?),
                Point2f::new(value(10)?, value(11)?),
                Point2f::new(value(12)?, value(13)?),
            ],
            score: value(14)?,
        });
    }
    Ok(detections)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detection(width: f32, height: f32, score: f32) -> FaceDetection {
        FaceDetection {
            bounding_box: Rect2f::new(0.0, 0.0, width, height),
            landmarks: [Point2f::default(); LANDMARK_COUNT],
            score,
        }
    }

    #[test]
    fn accepts_default_detector_configuration() {
        assert!(DetectorConfig::default().validate().is_ok());
    }

    #[test]
    fn rejects_invalid_detector_configuration() {
        for config in [
            DetectorConfig {
                score_threshold: f32::NAN,
                ..DetectorConfig::default()
            },
            DetectorConfig {
                nms_threshold: 1.1,
                ..DetectorConfig::default()
            },
            DetectorConfig {
                top_k: 0,
                ..DetectorConfig::default()
            },
        ] {
            assert!(config.validate().is_err());
        }
    }

    #[test]
    fn parses_yunet_output() {
        let row: [f32; 15] = [
            10.0, 20.0, 100.0, 120.0, 30.0, 40.0, 70.0, 40.0, 50.0, 60.0, 35.0, 90.0, 65.0, 90.0,
            0.98,
        ];
        let faces = Mat::from_slice_2d(&[&row]).unwrap();
        let parsed = parse_faces(&faces).unwrap();

        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0].bounding_box,
            Rect2f::new(10.0, 20.0, 100.0, 120.0)
        );
        assert_eq!(parsed[0].landmarks[2], Point2f::new(50.0, 60.0));
        assert_eq!(parsed[0].score, 0.98);
    }

    #[test]
    fn rejects_malformed_yunet_output() {
        let faces = Mat::from_slice_2d(&[&[0.0_f32; 14]]).unwrap();
        assert!(parse_faces(&faces)
            .unwrap_err()
            .to_string()
            .contains("expected at least 15"));
    }

    #[test]
    fn chooses_largest_face_then_highest_score() {
        let detections = [
            detection(10.0, 10.0, 0.99),
            detection(20.0, 20.0, 0.91),
            detection(20.0, 20.0, 0.95),
        ];
        assert_eq!(primary_face(&detections), Some(&detections[2]));
        assert_eq!(primary_face(&[]), None);
    }
}
