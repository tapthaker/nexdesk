mod camera;
mod vision;

use std::{num::NonZeroU32, path::PathBuf, time::Instant};

use camera::{Camera, CameraConfig};
use clap::{Args, Parser, Subcommand};
use color_eyre::eyre::Result;
use opencv::{core::Size, prelude::MatTraitConst};
use vision::{primary_face, DetectorConfig, HeadFeatures, YuNetDetector};

const DEFAULT_MODEL_PATH: &str =
    "/usr/local/share/nexdesk/models/face_detection_yunet_2023mar.onnx";

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, Args, PartialEq, Eq)]
struct CameraArgs {
    /// OpenCV camera device index, usually 0 for /dev/video0.
    #[arg(long, default_value_t = 0)]
    device: i32,

    #[arg(long, default_value_t = 640)]
    width: u32,

    #[arg(long, default_value_t = 480)]
    height: u32,

    #[arg(long, default_value_t = 30)]
    fps: u32,

    /// Frames discarded while exposure and focus settle.
    #[arg(long, default_value_t = 5)]
    warmup_frames: u32,
}

impl From<CameraArgs> for CameraConfig {
    fn from(args: CameraArgs) -> Self {
        Self {
            device: args.device,
            width: args.width,
            height: args.height,
            fps: args.fps,
            warmup_frames: args.warmup_frames,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open a camera and report the negotiated capture format.
    Probe {
        #[command(flatten)]
        camera: CameraArgs,
    },

    /// Run YuNet face and landmark detection on camera frames.
    Detect {
        #[command(flatten)]
        camera: CameraArgs,

        /// Number of frames to process before reporting a summary.
        #[arg(long, default_value = "30")]
        frames: NonZeroU32,

        /// Maximum frame width passed to YuNet, preserving the camera aspect ratio.
        #[arg(long, default_value = "640")]
        inference_width: NonZeroU32,

        /// Path to the YuNet ONNX model.
        #[arg(long, default_value = DEFAULT_MODEL_PATH)]
        model: PathBuf,
    },
}

fn main() -> Result<()> {
    color_eyre::install()?;

    match Cli::parse().command {
        Command::Probe { camera } => {
            let device = camera.device;
            let report = camera::probe(camera.into())?;
            println!(
                "camera={device} resolution={}x{} fps={:.2} channels={}",
                report.width, report.height, report.fps, report.channels
            );
        }
        Command::Detect {
            camera,
            frames,
            inference_width,
            model,
        } => detect(camera, frames, inference_width, model)?,
    }

    Ok(())
}

fn detect(
    camera_args: CameraArgs,
    frames: NonZeroU32,
    inference_width: NonZeroU32,
    model: PathBuf,
) -> Result<()> {
    let mut camera = Camera::open(camera_args.into())?;
    let mut detector = YuNetDetector::load(
        &model,
        Size::new(camera_args.width as i32, camera_args.height as i32),
        DetectorConfig::default(),
    )?;
    let started = Instant::now();
    let mut frames_with_faces = 0_u32;
    let mut total_faces = 0_usize;

    for frame_number in 1..=frames.get() {
        let frame = camera.read()?;
        let detections = detector.detect_resized(&frame, inference_width.get())?;
        total_faces += detections.len();
        if let Some(face) = primary_face(&detections) {
            frames_with_faces += 1;
            let [right_eye, left_eye, nose, right_mouth, left_mouth] = face.landmarks;
            let features = HeadFeatures::from_detection(face, frame.size()?)?;
            println!(
                "frame={frame_number} faces={} score={:.3} box=({:.1},{:.1},{:.1},{:.1}) right_eye=({:.1},{:.1}) left_eye=({:.1},{:.1}) nose=({:.1},{:.1}) right_mouth=({:.1},{:.1}) left_mouth=({:.1},{:.1}) nose_offset=({:.4},{:.4}) mouth_offset=({:.4},{:.4}) roll={:.4} face_center=({:.4},{:.4}) face_width={:.4}",
                detections.len(),
                face.score,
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
                features.nose_x,
                features.nose_y,
                features.mouth_x,
                features.mouth_y,
                features.roll_radians,
                features.face_center_x,
                features.face_center_y,
                features.face_width,
            );
        } else {
            println!("frame={frame_number} faces=0");
        }
    }

    let elapsed_seconds = started.elapsed().as_secs_f64();
    println!(
        "summary frames={} inference_width={} frames_with_faces={frames_with_faces} total_faces={total_faces} elapsed_seconds={elapsed_seconds:.3} processing_fps={:.2}",
        frames,
        inference_width,
        f64::from(frames.get()) / elapsed_seconds
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_probe_defaults() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "probe"]).unwrap();
        match cli.command {
            Command::Probe { camera } => {
                assert_eq!(
                    camera,
                    CameraArgs {
                        device: 0,
                        width: 640,
                        height: 480,
                        fps: 30,
                        warmup_frames: 5,
                    }
                );
            }
            Command::Detect { .. } => panic!("expected probe command"),
        }
    }

    #[test]
    fn parses_detect_defaults() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "detect"]).unwrap();
        match cli.command {
            Command::Detect {
                frames,
                inference_width,
                model,
                ..
            } => {
                assert_eq!(frames.get(), 30);
                assert_eq!(inference_width.get(), 640);
                assert_eq!(model, PathBuf::from(DEFAULT_MODEL_PATH));
            }
            Command::Probe { .. } => panic!("expected detect command"),
        }
    }

    #[test]
    fn rejects_zero_detect_frames() {
        assert!(Cli::try_parse_from(["nexdesk-pi", "detect", "--frames", "0"]).is_err());
    }
}
