use color_eyre::eyre::{bail, Result, WrapErr};
use opencv::{
    core::{Mat, Point2f, Scalar, Size, Vector, BORDER_CONSTANT, CV_32F},
    dnn::{self, Net, NetTrait},
    imgproc,
    prelude::{MatTrait, MatTraitConst, MatTraitConstManual, NetTraitConst, VectorToVec},
};

use crate::{embedded_models, vision::FaceDetection};

const INPUT_SIZE: i32 = 256;
const LANDMARK_DIMS: usize = 3;
const LANDMARK_COUNT: usize = 478;
const LEFT_IRIS_CENTER: usize = 468;
const RIGHT_IRIS_CENTER: usize = 473;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GazeFeatures {
    pub left_horizontal: f32,
    pub left_vertical: f32,
    pub right_horizontal: f32,
    pub right_vertical: f32,
    pub horizontal: f32,
    pub vertical: f32,
    pub presence: f32,
}

pub struct AttentionMesh {
    net: Net,
    output_names: Vector<String>,
}

impl AttentionMesh {
    pub fn load_embedded() -> Result<Self> {
        let model = Vector::from_slice(embedded_models::FACE_LANDMARKER);
        let net = dnn::read_net_from_onnx_buffer(&model)
            .wrap_err("failed to load the embedded face-landmarker ONNX model")?;
        let output_names = net
            .get_unconnected_out_layers_names()
            .wrap_err("failed to inspect face-landmarker outputs")?;
        for name in ["landmarks", "score"] {
            if !output_names.iter().any(|output| output == name) {
                bail!("face-landmarker model is missing output {name:?}");
            }
        }
        Ok(Self { net, output_names })
    }

    pub fn output_names(&self) -> Vec<String> {
        self.output_names.to_vec()
    }

    pub fn estimate(&mut self, frame: &Mat, face: &FaceDetection) -> Result<GazeFeatures> {
        if frame.empty() {
            bail!("cannot estimate gaze from an empty frame");
        }
        let crop = normalized_face_crop(frame, face)?;
        let blob = dnn::blob_from_image(
            &crop,
            1.0 / 255.0,
            Size::new(INPUT_SIZE, INPUT_SIZE),
            Scalar::default(),
            true,
            false,
            CV_32F,
        )?;
        self.net.set_input_def(&blob)?;
        let mut outputs = Vector::<Mat>::new();
        self.net.forward(&mut outputs, &self.output_names)?;

        let output = |name: &str| -> Result<Mat> {
            let index = self
                .output_names
                .iter()
                .position(|output| output == name)
                .ok_or_else(|| color_eyre::eyre::eyre!("missing landmarker output {name:?}"))?;
            outputs
                .get(index)
                .wrap_err_with(|| format!("failed to read landmarker output {name:?}"))
        };
        let landmarks = output("landmarks")?;
        let score = output("score")?;
        gaze_from_outputs(landmarks.data_typed::<f32>()?, score.data_typed::<f32>()?)
    }
}

fn normalized_face_crop(frame: &Mat, face: &FaceDetection) -> Result<Mat> {
    let bounds = face.bounding_box;
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        bail!("face dimensions must be positive");
    }
    let [right_eye, left_eye, ..] = face.landmarks;
    let angle = f64::from(
        (left_eye.y - right_eye.y)
            .atan2(left_eye.x - right_eye.x)
            .to_degrees(),
    );
    let side = 1.5 * bounds.width.max(bounds.height);
    let center = Point2f::new(
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    );
    let mut transform =
        imgproc::get_rotation_matrix_2d(center, angle, f64::from(INPUT_SIZE as f32 / side))?;
    *transform.at_2d_mut::<f64>(0, 2)? += f64::from(INPUT_SIZE) * 0.5 - f64::from(center.x);
    *transform.at_2d_mut::<f64>(1, 2)? += f64::from(INPUT_SIZE) * 0.5 - f64::from(center.y);

    let mut crop = Mat::default();
    imgproc::warp_affine(
        frame,
        &mut crop,
        &transform,
        Size::new(INPUT_SIZE, INPUT_SIZE),
        imgproc::INTER_LINEAR,
        BORDER_CONSTANT,
        Scalar::default(),
    )?;
    Ok(crop)
}

fn gaze_from_outputs(landmarks: &[f32], scores: &[f32]) -> Result<GazeFeatures> {
    if landmarks.len() != LANDMARK_COUNT * LANDMARK_DIMS {
        bail!(
            "unexpected face-landmarker output length {}; expected {}",
            landmarks.len(),
            LANDMARK_COUNT * LANDMARK_DIMS
        );
    }
    let Some(&score_logit) = scores.first() else {
        bail!("face-landmarker score output is empty");
    };
    let point = |index: usize| {
        Point2f::new(
            landmarks[index * LANDMARK_DIMS],
            landmarks[index * LANDMARK_DIMS + 1],
        )
    };
    let left = normalized_eye_position(
        point(LEFT_IRIS_CENTER),
        point(33),
        point(133),
        point(159),
        point(145),
    )?;
    let right = normalized_eye_position(
        point(RIGHT_IRIS_CENTER),
        point(362),
        point(263),
        point(386),
        point(374),
    )?;
    Ok(GazeFeatures {
        left_horizontal: left.x,
        left_vertical: left.y,
        right_horizontal: right.x,
        right_vertical: right.y,
        horizontal: (left.x + right.x) * 0.5,
        vertical: (left.y + right.y) * 0.5,
        presence: sigmoid(score_logit),
    })
}

fn normalized_eye_position(
    iris: Point2f,
    horizontal_start: Point2f,
    horizontal_end: Point2f,
    vertical_start: Point2f,
    vertical_end: Point2f,
) -> Result<Point2f> {
    let project = |start: Point2f, end: Point2f| -> Result<f32> {
        let axis = Point2f::new(end.x - start.x, end.y - start.y);
        let length_squared = axis.x * axis.x + axis.y * axis.y;
        if !length_squared.is_finite() || length_squared <= 1.0 {
            bail!("face landmarker produced a degenerate eye axis");
        }
        Ok(((iris.x - start.x) * axis.x + (iris.y - start.y) * axis.y) / length_squared)
    };
    let position = Point2f::new(
        project(horizontal_start, horizontal_end)?,
        project(vertical_start, vertical_end)?,
    );
    if !position.x.is_finite() || !position.y.is_finite() {
        bail!("face landmarker produced non-finite iris coordinates");
    }
    Ok(position)
}

fn sigmoid(value: f32) -> f32 {
    1.0 / (1.0 + (-value).exp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_iris_against_eye_axes() {
        let position = normalized_eye_position(
            Point2f::new(15.0, 35.0),
            Point2f::new(10.0, 20.0),
            Point2f::new(30.0, 20.0),
            Point2f::new(10.0, 20.0),
            Point2f::new(10.0, 40.0),
        )
        .unwrap();
        assert!((position.x - 0.25).abs() < f32::EPSILON);
        assert!((position.y - 0.75).abs() < f32::EPSILON);
    }

    #[test]
    fn rejects_degenerate_eye_axes() {
        assert!(normalized_eye_position(
            Point2f::new(1.0, 1.0),
            Point2f::new(1.0, 1.0),
            Point2f::new(1.0, 1.0),
            Point2f::new(1.0, 1.0),
            Point2f::new(1.0, 1.0),
        )
        .is_err());
    }

    #[test]
    fn converts_presence_logit_to_probability() {
        assert!((sigmoid(0.0) - 0.5).abs() < f32::EPSILON);
        assert!(sigmoid(10.0) > 0.99);
        assert!(sigmoid(-10.0) < 0.01);
    }
}
