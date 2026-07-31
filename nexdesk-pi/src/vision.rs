#[cfg(target_arch = "x86_64")]
use std::mem::ManuallyDrop;
use std::path::Path;

use color_eyre::eyre::{bail, Result, WrapErr};
#[cfg(target_arch = "x86_64")]
use opencv::{
    core::{self, Rect, Scalar, BORDER_CONSTANT},
    dnn,
    prelude::MatTraitConstManual,
};
use opencv::{
    core::{Mat, Point2f, Ptr, Rect2f, Size, Vector},
    imgproc,
    objdetect::{FaceDetectorYN, FaceDetectorYNTrait},
    prelude::MatTraitConst,
};
#[cfg(target_arch = "x86_64")]
use ort::{session::Session, value::Tensor};
use serde::{Deserialize, Serialize};

#[cfg(target_arch = "x86_64")]
use crate::cuda_runtime;
pub const LANDMARK_COUNT: usize = 5;
pub const HEAD_FEATURE_COUNT: usize = 10;

fn neutral_gaze() -> f32 {
    0.5
}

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

    fn scale_coordinates(&mut self, factor: f32) {
        self.bounding_box.x *= factor;
        self.bounding_box.y *= factor;
        self.bounding_box.width *= factor;
        self.bounding_box.height *= factor;
        for landmark in &mut self.landmarks {
            landmark.x *= factor;
            landmark.y *= factor;
        }
    }
}

pub fn primary_face(detections: &[FaceDetection]) -> Option<&FaceDetection> {
    detections.iter().max_by(|left, right| {
        left.area()
            .total_cmp(&right.area())
            .then_with(|| left.score.total_cmp(&right.score))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeadFeatures {
    /// Nose position along the eye line, relative to the eye midpoint and distance.
    pub nose_x: f32,
    /// Nose position perpendicular to the eye line, normalized by eye distance.
    pub nose_y: f32,
    /// Mouth midpoint position along the eye line, normalized by eye distance.
    pub mouth_x: f32,
    /// Mouth midpoint position perpendicular to the eye line, normalized by eye distance.
    pub mouth_y: f32,
    pub roll_radians: f32,
    pub face_center_x: f32,
    pub face_center_y: f32,
    pub face_width: f32,
    /// Iris center along the visible eye width, averaged across both eyes.
    #[serde(default = "neutral_gaze")]
    pub gaze_horizontal: f32,
    /// Iris center along the visible eye height, averaged across both eyes.
    #[serde(default = "neutral_gaze")]
    pub gaze_vertical: f32,
}

impl HeadFeatures {
    pub fn to_array(self) -> [f32; HEAD_FEATURE_COUNT] {
        [
            self.nose_x,
            self.nose_y,
            self.mouth_x,
            self.mouth_y,
            self.roll_radians,
            self.face_center_x,
            self.face_center_y,
            self.face_width,
            self.gaze_horizontal,
            self.gaze_vertical,
        ]
    }

    pub fn from_array(values: [f32; HEAD_FEATURE_COUNT]) -> Self {
        Self {
            nose_x: values[0],
            nose_y: values[1],
            mouth_x: values[2],
            mouth_y: values[3],
            roll_radians: values[4],
            face_center_x: values[5],
            face_center_y: values[6],
            face_width: values[7],
            gaze_horizontal: values[8],
            gaze_vertical: values[9],
        }
    }

    pub fn from_detection(face: &FaceDetection, frame_size: Size) -> Result<Self> {
        if frame_size.width <= 0 || frame_size.height <= 0 {
            bail!("frame dimensions must be greater than zero");
        }
        if face.bounding_box.width <= 0.0 || face.bounding_box.height <= 0.0 {
            bail!("face bounding box dimensions must be greater than zero");
        }

        let [right_eye, left_eye, nose, right_mouth, left_mouth] = face.landmarks;
        let eye_dx = left_eye.x - right_eye.x;
        let eye_dy = left_eye.y - right_eye.y;
        let eye_distance = eye_dx.hypot(eye_dy);
        if !eye_distance.is_finite() || eye_distance <= f32::EPSILON {
            bail!("eye landmarks must be finite and distinct");
        }
        let values = [
            face.bounding_box.x,
            face.bounding_box.y,
            face.bounding_box.width,
            face.bounding_box.height,
            right_eye.x,
            right_eye.y,
            left_eye.x,
            left_eye.y,
            nose.x,
            nose.y,
            right_mouth.x,
            right_mouth.y,
            left_mouth.x,
            left_mouth.y,
        ];
        if values.iter().any(|value| !value.is_finite()) {
            bail!("face detection coordinates must be finite");
        }

        let eye_midpoint = Point2f::new(
            (right_eye.x + left_eye.x) * 0.5,
            (right_eye.y + left_eye.y) * 0.5,
        );
        let mouth_midpoint = Point2f::new(
            (right_mouth.x + left_mouth.x) * 0.5,
            (right_mouth.y + left_mouth.y) * 0.5,
        );
        let eye_axis = Point2f::new(eye_dx / eye_distance, eye_dy / eye_distance);
        let down_axis = Point2f::new(-eye_axis.y, eye_axis.x);
        let project = |point: Point2f| {
            let dx = point.x - eye_midpoint.x;
            let dy = point.y - eye_midpoint.y;
            (
                (dx * eye_axis.x + dy * eye_axis.y) / eye_distance,
                (dx * down_axis.x + dy * down_axis.y) / eye_distance,
            )
        };
        let (nose_x, nose_y) = project(nose);
        let (mouth_x, mouth_y) = project(mouth_midpoint);

        Ok(Self {
            nose_x,
            nose_y,
            mouth_x,
            mouth_y,
            roll_radians: eye_dy.atan2(eye_dx),
            face_center_x: (face.bounding_box.x + face.bounding_box.width * 0.5)
                / frame_size.width as f32,
            face_center_y: (face.bounding_box.y + face.bounding_box.height * 0.5)
                / frame_size.height as f32,
            face_width: face.bounding_box.width / frame_size.width as f32,
            gaze_horizontal: neutral_gaze(),
            gaze_vertical: neutral_gaze(),
        })
    }

    pub fn with_gaze(mut self, horizontal: f32, vertical: f32) -> Result<Self> {
        if !horizontal.is_finite() || !vertical.is_finite() {
            bail!("gaze features must be finite");
        }
        self.gaze_horizontal = horizontal;
        self.gaze_vertical = vertical;
        Ok(self)
    }
}

enum YuNetBackend {
    OpenCv(Ptr<FaceDetectorYN>),
    // See the equivalent face-landmarker note: retain the dynamically loaded
    // CUDA session for the lifetime of the process to avoid provider teardown crashes.
    #[cfg(target_arch = "x86_64")]
    Cuda {
        session: ManuallyDrop<Session>,
        config: DetectorConfig,
    },
}

pub struct YuNetDetector {
    backend: YuNetBackend,
}

impl YuNetDetector {
    pub fn load_embedded(model: &[u8], input_size: Size, config: DetectorConfig) -> Result<Self> {
        let config = config.validate()?;
        if model.is_empty() {
            bail!("embedded YuNet model is empty");
        }
        let requested = std::env::var("NEXDESK_DETECTOR_BACKEND")
            .unwrap_or_else(|_| "auto".to_owned())
            .to_ascii_lowercase();
        if !matches!(requested.as_str(), "auto" | "cuda" | "opencv") {
            bail!("NEXDESK_DETECTOR_BACKEND must be auto, cuda, or opencv");
        }

        #[cfg(target_arch = "x86_64")]
        if requested != "opencv" {
            match cuda_runtime::session(model) {
                Ok(session) => {
                    println!("face-detector backend=cuda");
                    return Ok(Self {
                        backend: YuNetBackend::Cuda {
                            session: ManuallyDrop::new(session),
                            config,
                        },
                    });
                }
                Err(error) if requested == "auto" => {
                    eprintln!("face-detector backend=cuda state=unavailable error={error:#}");
                }
                Err(error) => return Err(error.wrap_err("failed to load YuNet with CUDA")),
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        if requested == "cuda" {
            bail!("CUDA face detection is available only on x86_64 builds");
        }

        let model = Vector::from_slice(model);
        let detector = FaceDetectorYN::create_1(
            "onnx",
            &model,
            &Vector::new(),
            input_size,
            config.score_threshold,
            config.nms_threshold,
            config.top_k,
            0,
            0,
        )
        .wrap_err("failed to load embedded YuNet model")?;
        println!("face-detector backend=opencv");
        Ok(Self {
            backend: YuNetBackend::OpenCv(detector),
        })
    }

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
        println!("face-detector backend=opencv source=custom-model");
        Ok(Self {
            backend: YuNetBackend::OpenCv(detector),
        })
    }

    pub fn detect(&mut self, frame: &Mat) -> Result<Vec<FaceDetection>> {
        if frame.empty() {
            bail!("cannot detect faces in an empty frame");
        }
        match &mut self.backend {
            YuNetBackend::OpenCv(detector) => {
                detector.set_input_size(frame.size()?)?;
                let mut faces = Mat::default();
                detector.detect(frame, &mut faces)?;
                parse_faces(&faces)
            }
            #[cfg(target_arch = "x86_64")]
            YuNetBackend::Cuda { session, config } => cuda_detect(session, *config, frame),
        }
    }

    pub fn detect_resized(
        &mut self,
        frame: &Mat,
        maximum_width: u32,
    ) -> Result<Vec<FaceDetection>> {
        if maximum_width == 0 || maximum_width > i32::MAX as u32 {
            bail!("inference width must be within OpenCV limits");
        }
        if frame.empty() {
            bail!("cannot detect faces in an empty frame");
        }
        if frame.cols() <= maximum_width as i32 {
            return self.detect(frame);
        }

        let resize_factor = maximum_width as f64 / f64::from(frame.cols());
        let resized_height = (f64::from(frame.rows()) * resize_factor).round() as i32;
        let mut resized = Mat::default();
        imgproc::resize(
            frame,
            &mut resized,
            Size::new(maximum_width as i32, resized_height.max(1)),
            0.0,
            0.0,
            imgproc::INTER_AREA,
        )?;
        let mut detections = self.detect(&resized)?;
        let source_scale = (1.0 / resize_factor) as f32;
        for detection in &mut detections {
            detection.scale_coordinates(source_scale);
        }
        Ok(detections)
    }
}

#[cfg(target_arch = "x86_64")]
fn cuda_detect(
    session: &mut Session,
    config: DetectorConfig,
    frame: &Mat,
) -> Result<Vec<FaceDetection>> {
    let width = frame.cols();
    let height = frame.rows();
    const YUNET_INPUT_SIZE: i32 = 640;
    if width > YUNET_INPUT_SIZE || height > YUNET_INPUT_SIZE {
        bail!("CUDA YuNet input must fit within 640x640");
    }
    // This ONNX export has a fixed 640x640 input. OpenCV DNN can reshape it to
    // smaller padded heights, while ONNX Runtime requires the declared square.
    // Extra bottom/right anchors see only zero padding and are removed by score/NMS.
    let padded_width = YUNET_INPUT_SIZE;
    let padded_height = YUNET_INPUT_SIZE;
    let mut padded = Mat::default();
    core::copy_make_border(
        frame,
        &mut padded,
        0,
        padded_height - height,
        0,
        padded_width - width,
        BORDER_CONSTANT,
        Scalar::default(),
    )?;
    let blob = dnn::blob_from_image_def(&padded)?;
    let input = Tensor::from_array((
        [1_usize, 3, padded_height as usize, padded_width as usize],
        blob.data_typed::<f32>()?.to_vec(),
    ))?;
    let outputs = session.run(ort::inputs!["input" => input])?;

    let mut candidates = Vec::new();
    for stride in [8_i32, 16, 32] {
        let count = (padded_width / stride * (padded_height / stride)) as usize;
        let cls_name = format!("cls_{stride}");
        let obj_name = format!("obj_{stride}");
        let bbox_name = format!("bbox_{stride}");
        let kps_name = format!("kps_{stride}");
        let cls = outputs[cls_name.as_str()].try_extract_tensor::<f32>()?.1;
        let obj = outputs[obj_name.as_str()].try_extract_tensor::<f32>()?.1;
        let bbox = outputs[bbox_name.as_str()].try_extract_tensor::<f32>()?.1;
        let kps = outputs[kps_name.as_str()].try_extract_tensor::<f32>()?.1;
        if cls.len() != count
            || obj.len() != count
            || bbox.len() != count * 4
            || kps.len() != count * 10
        {
            bail!("YuNet CUDA output dimensions do not match stride {stride}");
        }
        decode_yunet_stride(
            &mut candidates,
            padded_width / stride,
            stride,
            config.score_threshold,
            cls,
            obj,
            bbox,
            kps,
        );
    }

    let boxes = candidates
        .iter()
        .map(|face| {
            Rect::new(
                face.bounding_box.x as i32,
                face.bounding_box.y as i32,
                face.bounding_box.width as i32,
                face.bounding_box.height as i32,
            )
        })
        .collect::<Vector<_>>();
    let scores = candidates
        .iter()
        .map(|face| face.score)
        .collect::<Vector<_>>();
    let mut indices = Vector::<i32>::new();
    dnn::nms_boxes(
        &boxes,
        &scores,
        config.score_threshold,
        config.nms_threshold,
        &mut indices,
        1.0,
        config.top_k,
    )?;
    Ok(indices
        .iter()
        .filter_map(|index| candidates.get(index as usize).copied())
        .collect())
}

#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
fn decode_yunet_stride(
    output: &mut Vec<FaceDetection>,
    columns: i32,
    stride: i32,
    score_threshold: f32,
    cls: &[f32],
    obj: &[f32],
    bbox: &[f32],
    kps: &[f32],
) {
    for index in 0..cls.len() {
        let score = (cls[index].clamp(0.0, 1.0) * obj[index].clamp(0.0, 1.0)).sqrt();
        if score < score_threshold {
            continue;
        }
        let row = index as i32 / columns;
        let column = index as i32 % columns;
        let center_x = (column as f32 + bbox[index * 4]) * stride as f32;
        let center_y = (row as f32 + bbox[index * 4 + 1]) * stride as f32;
        let width = bbox[index * 4 + 2].exp() * stride as f32;
        let height = bbox[index * 4 + 3].exp() * stride as f32;
        let mut landmarks = [Point2f::default(); LANDMARK_COUNT];
        for (landmark_index, landmark) in landmarks.iter_mut().enumerate() {
            landmark.x = (kps[index * 10 + landmark_index * 2] + column as f32) * stride as f32;
            landmark.y = (kps[index * 10 + landmark_index * 2 + 1] + row as f32) * stride as f32;
        }
        output.push(FaceDetection {
            bounding_box: Rect2f::new(
                center_x - width * 0.5,
                center_y - height * 0.5,
                width,
                height,
            ),
            landmarks,
            score,
        });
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

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn decodes_cuda_yunet_stride_output() {
        let mut output = Vec::new();
        decode_yunet_stride(
            &mut output,
            2,
            8,
            0.9,
            &[0.0, 1.0],
            &[0.0, 1.0],
            &[0.0; 8],
            &[0.0; 20],
        );
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].bounding_box, Rect2f::new(4.0, -4.0, 8.0, 8.0));
        assert_eq!(output[0].landmarks, [Point2f::new(8.0, 0.0); 5]);
        assert_eq!(output[0].score, 1.0);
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
    fn rescales_detection_coordinates() {
        let mut face = FaceDetection {
            bounding_box: Rect2f::new(10.0, 20.0, 30.0, 40.0),
            landmarks: [Point2f::new(5.0, 6.0); LANDMARK_COUNT],
            score: 0.95,
        };
        face.scale_coordinates(2.0);
        assert_eq!(face.bounding_box, Rect2f::new(20.0, 40.0, 60.0, 80.0));
        assert_eq!(face.landmarks[0], Point2f::new(10.0, 12.0));
        assert_eq!(face.score, 0.95);
    }

    #[test]
    fn extracts_normalized_head_features() {
        let face = FaceDetection {
            bounding_box: Rect2f::new(0.0, 0.0, 100.0, 200.0),
            landmarks: [
                Point2f::new(30.0, 50.0),
                Point2f::new(70.0, 50.0),
                Point2f::new(50.0, 70.0),
                Point2f::new(40.0, 90.0),
                Point2f::new(60.0, 90.0),
            ],
            score: 0.99,
        };
        let features = HeadFeatures::from_detection(&face, Size::new(200, 400)).unwrap();

        assert_eq!(features.nose_x, 0.0);
        assert_eq!(features.nose_y, 0.5);
        assert_eq!(features.mouth_x, 0.0);
        assert_eq!(features.mouth_y, 1.0);
        assert_eq!(features.roll_radians, 0.0);
        assert_eq!(features.face_center_x, 0.25);
        assert_eq!(features.face_center_y, 0.25);
        assert_eq!(features.face_width, 0.5);
    }

    #[test]
    fn rejects_degenerate_head_features() {
        let mut face = detection(100.0, 100.0, 0.99);
        face.landmarks = [Point2f::new(10.0, 10.0); LANDMARK_COUNT];
        assert!(HeadFeatures::from_detection(&face, Size::new(200, 200))
            .unwrap_err()
            .to_string()
            .contains("distinct"));
        assert!(HeadFeatures::from_detection(&face, Size::new(0, 200)).is_err());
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
