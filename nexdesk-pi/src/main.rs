mod attention;
mod bluetooth_hid;
mod calibration;
mod camera;
#[cfg(target_arch = "x86_64")]
mod cuda_runtime;
mod embedded_models;
mod event_log;
mod gaze;
mod hid;
mod input;
mod routing;
mod vision;

use std::{
    io::{self, Write},
    num::{NonZeroU32, NonZeroU64},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use attention::{AttentionClassifier, AttentionTracker, PresenceTracker, PresenceTransition};
use bluer::Address;
use calibration::{validate_label, CalibrationProfile, CalibrationSet};
use camera::{Camera, CameraConfig};
use clap::{Args, Parser, Subcommand};
use color_eyre::eyre::{bail, eyre, Result};
use gaze::AttentionMesh;
use input::{CaptureOptions, MonitorOptions, DEFAULT_KEYBOARD_NAME};
use opencv::{core::Size, imgcodecs, prelude::MatTraitConst};
use routing::Destination;
use vision::{primary_face, DetectorConfig, HeadFeatures, YuNetDetector};

const DEFAULT_MODEL_PATH: &str =
    "/usr/local/share/nexdesk/models/face_detection_yunet_2023mar.onnx";
const DEFAULT_CALIBRATION_PATH: &str = "/var/lib/nexdesk/calibration.json";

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

    /// Print refined iris positions from the embedded face-landmarker model.
    Gaze {
        #[command(flatten)]
        camera: CameraArgs,

        /// Number of frames to process before reporting a summary.
        #[arg(long, default_value = "30")]
        frames: NonZeroU32,

        /// Maximum frame width passed to YuNet face detection.
        #[arg(long, default_value = "640")]
        inference_width: NonZeroU32,
    },

    /// Print refined iris positions from a still image.
    GazeImage {
        /// JPEG or PNG image to inspect.
        image: PathBuf,

        /// Maximum image width passed to YuNet face detection.
        #[arg(long, default_value = "640")]
        inference_width: NonZeroU32,
    },

    /// Capture a labeled head-feature profile while looking at one display.
    Calibrate {
        /// Stable display name, such as left, center, or right.
        label: String,

        #[command(flatten)]
        camera: CameraArgs,

        /// Number of valid face samples to collect.
        #[arg(long, default_value = "60")]
        samples: NonZeroU32,

        /// Seconds to wait before collecting samples.
        #[arg(long, default_value_t = 3)]
        settle_seconds: u64,

        /// Maximum frame width passed to YuNet.
        #[arg(long, default_value = "640")]
        inference_width: NonZeroU32,

        /// Path to the YuNet ONNX model.
        #[arg(long, default_value = DEFAULT_MODEL_PATH)]
        model: PathBuf,

        /// Calibration JSON file to create or update.
        #[arg(long, default_value = DEFAULT_CALIBRATION_PATH)]
        output: PathBuf,
    },

    /// Learn three personalized gaze prototypes while sweeping across one display.
    CalibrateSweep {
        /// Stable destination name, normally left or right.
        label: String,

        #[command(flatten)]
        camera: CameraArgs,

        /// Number of alternating edge-to-edge gaze sweeps.
        #[arg(long, default_value = "5")]
        swipes: NonZeroU32,

        /// Seconds allowed for each edge-to-edge sweep.
        #[arg(long, default_value = "3")]
        seconds_per_swipe: NonZeroU64,

        /// Seconds to wait before starting the first sweep.
        #[arg(long, default_value_t = 3)]
        settle_seconds: u64,

        /// Maximum frame width passed to YuNet.
        #[arg(long, default_value = "640")]
        inference_width: NonZeroU32,

        /// Path to the YuNet ONNX model.
        #[arg(long, default_value = DEFAULT_MODEL_PATH)]
        model: PathBuf,

        /// Calibration JSON file to create or update.
        #[arg(long, default_value = DEFAULT_CALIBRATION_PATH)]
        output: PathBuf,
    },

    /// Present the Pi as a Bluetooth Classic HID keyboard.
    HidServer {
        /// BlueZ adapter name or permanent Bluetooth address.
        #[arg(long, default_value = "hci0")]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = "Nexdesk Keyboard")]
        alias: String,

        /// Enable pairing and discovery for this many seconds.
        #[arg(long)]
        pairing_seconds: Option<NonZeroU64>,
    },

    /// Route the physical keyboard to the host selected by calibrated attention.
    Route {
        #[command(flatten)]
        camera: CameraArgs,

        /// BlueZ adapter used for virtual HID output.
        #[arg(long, default_value = "hci0")]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = "Nexdesk Keyboard")]
        alias: String,

        /// Input event device path; omit to discover the device by name.
        #[arg(long = "input-device")]
        input_device: Option<PathBuf>,

        /// Exact input device name used for automatic discovery.
        #[arg(long, default_value = DEFAULT_KEYBOARD_NAME)]
        name: String,

        /// Bluetooth address routed by the left attention label.
        #[arg(long)]
        left_host: Address,

        /// Bluetooth address routed by the right attention label.
        #[arg(long)]
        right_host: Address,

        /// Ignore automatic attention changes briefly after a force-switch shortcut.
        #[arg(long, default_value_t = 2000)]
        manual_override_ms: u64,

        /// Maximum frame width passed to YuNet.
        #[arg(long, default_value = "640")]
        inference_width: NonZeroU32,

        /// Maximum normalized distance accepted as a calibrated display.
        #[arg(long, default_value_t = 4.0)]
        maximum_distance: f32,

        /// Minimum distance advantage over the next-nearest display.
        #[arg(long, default_value_t = 0.5)]
        minimum_margin: f32,

        /// Maximum distance eligible for the fast high-confidence dwell path.
        #[arg(long, default_value_t = 2.0)]
        fast_maximum_distance: f32,

        /// Minimum margin eligible for the fast high-confidence dwell path.
        #[arg(long, default_value_t = 2.0)]
        fast_minimum_margin: f32,

        /// Minimum interval between attention inference samples.
        #[arg(long, default_value_t = 200)]
        sample_interval_ms: u64,

        /// Enter low-power presence probing after this many seconds without a face.
        #[arg(long, default_value = "10")]
        idle_after_seconds: NonZeroU64,

        /// Seconds between face-presence probes while nobody is present.
        #[arg(long, default_value = "5")]
        idle_probe_seconds: NonZeroU64,

        /// Continuous normal-confidence attention required before changing focus.
        #[arg(long, default_value_t = 300)]
        dwell_ms: u64,

        /// Continuous high-confidence attention required before changing focus.
        #[arg(long, default_value_t = 100)]
        fast_dwell_ms: u64,

        /// Minimum time between focus changes.
        #[arg(long, default_value_t = 500)]
        cooldown_ms: u64,

        /// Print every per-frame classification in addition to focus changes.
        #[arg(long)]
        verbose: bool,

        /// Path to the YuNet ONNX model.
        #[arg(long, default_value = DEFAULT_MODEL_PATH)]
        model: PathBuf,

        /// Calibration JSON file to load.
        #[arg(long, default_value = DEFAULT_CALIBRATION_PATH)]
        calibration: PathBuf,
    },

    /// Forward the physical keyboard exclusively to one Bluetooth host.
    RouteKeyboard {
        /// BlueZ adapter used for virtual HID output.
        #[arg(long, default_value = "hci0")]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = "Nexdesk Keyboard")]
        alias: String,

        /// Input event device path; omit to discover the device by name.
        #[arg(long)]
        device: Option<PathBuf>,

        /// Exact input device name used for automatic discovery.
        #[arg(long, default_value = DEFAULT_KEYBOARD_NAME)]
        name: String,

        /// Bluetooth address routed by the left attention label.
        #[arg(long)]
        left_host: Address,

        /// Bluetooth address routed by the right attention label.
        #[arg(long)]
        right_host: Address,

        /// Initial destination label, either left or right.
        #[arg(long, default_value = "left")]
        selected: String,
    },

    /// Print keyboard events without taking exclusive control of the device.
    InputMonitor {
        /// Input event device path; omit to discover the device by name.
        #[arg(long)]
        device: Option<PathBuf>,

        /// Exact input device name used for automatic discovery.
        #[arg(long, default_value = DEFAULT_KEYBOARD_NAME)]
        name: String,

        /// Stop after this many key press, release, or repeat events.
        #[arg(long)]
        events: Option<NonZeroU32>,

        /// Also print the encoded Bluetooth HID packet after each state change.
        #[arg(long)]
        hid_reports: bool,
    },

    /// Classify attention continuously using calibrated display profiles.
    Track {
        #[command(flatten)]
        camera: CameraArgs,

        /// Stop after this many frames; omit to run continuously.
        #[arg(long)]
        frames: Option<NonZeroU32>,

        /// Maximum frame width passed to YuNet.
        #[arg(long, default_value = "640")]
        inference_width: NonZeroU32,

        /// Maximum normalized distance accepted as a calibrated display.
        #[arg(long, default_value_t = 4.0)]
        maximum_distance: f32,

        /// Minimum distance advantage over the next-nearest display.
        #[arg(long, default_value_t = 0.5)]
        minimum_margin: f32,

        /// Continuous attention required before changing focus.
        #[arg(long, default_value_t = 300)]
        dwell_ms: u64,

        /// Minimum time between focus changes.
        #[arg(long, default_value_t = 500)]
        cooldown_ms: u64,

        /// Print every per-frame classification in addition to focus changes.
        #[arg(long)]
        verbose: bool,

        /// Path to the YuNet ONNX model.
        #[arg(long, default_value = DEFAULT_MODEL_PATH)]
        model: PathBuf,

        /// Calibration JSON file to load.
        #[arg(long, default_value = DEFAULT_CALIBRATION_PATH)]
        calibration: PathBuf,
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
        Command::Gaze {
            camera,
            frames,
            inference_width,
        } => gaze(camera, frames, inference_width)?,
        Command::GazeImage {
            image,
            inference_width,
        } => gaze_image(image, inference_width)?,
        Command::Calibrate {
            label,
            camera,
            samples,
            settle_seconds,
            inference_width,
            model,
            output,
        } => calibrate(
            label,
            camera,
            samples,
            settle_seconds,
            inference_width,
            model,
            output,
        )?,
        Command::CalibrateSweep {
            label,
            camera,
            swipes,
            seconds_per_swipe,
            settle_seconds,
            inference_width,
            model,
            output,
        } => calibrate_sweep(
            label,
            camera,
            SweepCalibrationOptions {
                swipes,
                seconds_per_swipe,
                settle_seconds,
                inference_width,
                model,
                output,
            },
        )?,
        Command::HidServer {
            adapter,
            alias,
            pairing_seconds,
        } => bluetooth_hid::serve(bluetooth_hid::ServerOptions {
            adapter,
            alias,
            pairing_window: pairing_seconds.map(|seconds| Duration::from_secs(seconds.get())),
        })?,
        Command::Route {
            camera,
            adapter,
            alias,
            input_device,
            name,
            left_host,
            right_host,
            manual_override_ms,
            inference_width,
            maximum_distance,
            minimum_margin,
            fast_maximum_distance,
            fast_minimum_margin,
            sample_interval_ms,
            idle_after_seconds,
            idle_probe_seconds,
            dwell_ms,
            fast_dwell_ms,
            cooldown_ms,
            verbose,
            model,
            calibration,
        } => route(
            camera,
            TrackOptions {
                frames: None,
                inference_width,
                maximum_distance,
                minimum_margin,
                fast_maximum_distance,
                fast_minimum_margin,
                sample_interval: Duration::from_millis(sample_interval_ms),
                presence: Some(PresenceOptions {
                    idle_after: Duration::from_secs(idle_after_seconds.get()),
                    probe_interval: Duration::from_secs(idle_probe_seconds.get()),
                }),
                dwell: Duration::from_millis(dwell_ms),
                fast_dwell: Duration::from_millis(fast_dwell_ms),
                cooldown: Duration::from_millis(cooldown_ms),
                verbose,
                model,
                calibration,
            },
            bluetooth_hid::ServerOptions {
                adapter,
                alias,
                pairing_window: None,
            },
            CaptureOptions {
                device: input_device,
                name,
            },
            destinations(left_host, right_host),
            Duration::from_millis(manual_override_ms),
        )?,
        Command::RouteKeyboard {
            adapter,
            alias,
            device,
            name,
            left_host,
            right_host,
            selected,
        } => bluetooth_hid::serve_routed(
            bluetooth_hid::ServerOptions {
                adapter,
                alias,
                pairing_window: None,
            },
            bluetooth_hid::RoutingOptions {
                destinations: destinations(left_host, right_host),
                selected: Some(selected),
                selection_updates: None,
                manual_override: Duration::ZERO,
                input: CaptureOptions { device, name },
            },
        )?,
        Command::InputMonitor {
            device,
            name,
            events,
            hid_reports,
        } => input::monitor(MonitorOptions {
            device,
            name,
            events,
            hid_reports,
        })?,
        Command::Track {
            camera,
            frames,
            inference_width,
            maximum_distance,
            minimum_margin,
            dwell_ms,
            cooldown_ms,
            verbose,
            model,
            calibration,
        } => track(
            camera,
            TrackOptions {
                frames,
                inference_width,
                maximum_distance,
                minimum_margin,
                fast_maximum_distance: maximum_distance,
                fast_minimum_margin: minimum_margin,
                sample_interval: Duration::ZERO,
                presence: None,
                dwell: Duration::from_millis(dwell_ms),
                fast_dwell: Duration::from_millis(dwell_ms),
                cooldown: Duration::from_millis(cooldown_ms),
                verbose,
                model,
                calibration,
            },
        )?,
    }

    Ok(())
}

fn load_detector(model: &std::path::Path, input_size: Size) -> Result<YuNetDetector> {
    if model == std::path::Path::new(DEFAULT_MODEL_PATH) {
        YuNetDetector::load_embedded(
            embedded_models::YUNET,
            input_size,
            DetectorConfig::default(),
        )
    } else {
        YuNetDetector::load(model, input_size, DetectorConfig::default())
    }
}

fn attention_features(
    frame: &opencv::core::Mat,
    face: &vision::FaceDetection,
    face_landmarker: &mut AttentionMesh,
) -> Result<Option<HeadFeatures>> {
    let gaze = face_landmarker.estimate(frame, face)?;
    if gaze.presence < 0.9 {
        return Ok(None);
    }
    Ok(Some(
        HeadFeatures::from_detection(face, frame.size()?)?
            .with_gaze(gaze.horizontal, gaze.vertical)?,
    ))
}

fn tolerate_attention_error<T>(result: Result<Option<T>>) -> Option<T> {
    match result {
        Ok(observation) => observation,
        Err(error) => {
            eprintln!("attention observation=unknown reason={error:#}");
            None
        }
    }
}

fn detect(
    camera_args: CameraArgs,
    frames: NonZeroU32,
    inference_width: NonZeroU32,
    model: PathBuf,
) -> Result<()> {
    let mut camera = Camera::open(camera_args.into())?;
    let mut detector = load_detector(
        &model,
        Size::new(camera_args.width as i32, camera_args.height as i32),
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

fn gaze(camera_args: CameraArgs, frames: NonZeroU32, inference_width: NonZeroU32) -> Result<()> {
    let mut camera = Camera::open(camera_args.into())?;
    let mut detector = load_detector(
        std::path::Path::new(DEFAULT_MODEL_PATH),
        Size::new(camera_args.width as i32, camera_args.height as i32),
    )?;
    let mut attention_mesh = AttentionMesh::load_embedded()?;
    println!(
        "gaze model=face-landmarker backend={} outputs={:?}",
        attention_mesh.backend_name(),
        attention_mesh.output_names()
    );
    let mut valid = 0_u32;
    for frame_number in 1..=frames.get() {
        let frame = camera.read()?;
        let detections = detector.detect_resized(&frame, inference_width.get())?;
        let Some(face) = primary_face(&detections) else {
            println!("frame={frame_number} gaze=unknown reason=no-face");
            continue;
        };
        match attention_mesh.estimate(&frame, face) {
            Ok(gaze) => {
                valid += 1;
                println!(
                    "frame={frame_number} gaze=detected presence={:.4} horizontal={:.4} vertical={:.4} left=({:.4},{:.4}) right=({:.4},{:.4})",
                    gaze.presence,
                    gaze.horizontal,
                    gaze.vertical,
                    gaze.left_horizontal,
                    gaze.left_vertical,
                    gaze.right_horizontal,
                    gaze.right_vertical,
                );
            }
            Err(error) => println!("frame={frame_number} gaze=unknown reason={error}"),
        }
    }
    println!("summary frames={frames} gaze_frames={valid}");
    Ok(())
}

fn gaze_image(image: PathBuf, inference_width: NonZeroU32) -> Result<()> {
    if !image.is_file() {
        bail!("gaze image not found: {}", image.display());
    }
    let image_path = image
        .to_str()
        .ok_or_else(|| eyre!("gaze image path is not valid UTF-8"))?;
    let frame = imgcodecs::imread(image_path, imgcodecs::IMREAD_COLOR)?;
    if frame.empty() {
        bail!("failed to decode gaze image: {}", image.display());
    }
    let mut detector = load_detector(std::path::Path::new(DEFAULT_MODEL_PATH), frame.size()?)?;
    let detections = detector.detect_resized(&frame, inference_width.get())?;
    let face = primary_face(&detections)
        .ok_or_else(|| eyre!("no face detected in gaze image: {}", image.display()))?;
    let mut face_landmarker = AttentionMesh::load_embedded()?;
    let gaze = face_landmarker.estimate(&frame, face)?;
    println!(
        "image={} resolution={}x{} presence={:.4} horizontal={:.4} vertical={:.4} left=({:.4},{:.4}) right=({:.4},{:.4})",
        image.display(),
        frame.cols(),
        frame.rows(),
        gaze.presence,
        gaze.horizontal,
        gaze.vertical,
        gaze.left_horizontal,
        gaze.left_vertical,
        gaze.right_horizontal,
        gaze.right_vertical,
    );
    Ok(())
}

fn calibrate(
    label: String,
    camera_args: CameraArgs,
    sample_count: NonZeroU32,
    settle_seconds: u64,
    inference_width: NonZeroU32,
    model: PathBuf,
    output: PathBuf,
) -> Result<()> {
    validate_label(&label)?;
    let mut camera = Camera::open(camera_args.into())?;
    let mut detector = load_detector(
        &model,
        Size::new(camera_args.width as i32, camera_args.height as i32),
    )?;
    let mut face_landmarker = AttentionMesh::load_embedded()?;

    println!("Look steadily at display '{label}'. Collection starts in {settle_seconds} seconds.");
    io::stdout().flush()?;
    thread::sleep(Duration::from_secs(settle_seconds));

    let required_samples = sample_count.get() as usize;
    let maximum_attempts = sample_count.get().saturating_mul(5);
    let mut samples = Vec::with_capacity(required_samples);
    for attempt in 1..=maximum_attempts {
        let sample_started = Instant::now();
        let frame = camera.read()?;
        let detections = detector.detect_resized(&frame, inference_width.get())?;
        if let Some(features) = primary_face(&detections).and_then(|face| {
            tolerate_attention_error(attention_features(&frame, face, &mut face_landmarker))
        }) {
            samples.push(features);
            if samples.len() % 10 == 0 || samples.len() == required_samples {
                println!(
                    "calibration label={label} samples={}/{required_samples}",
                    samples.len()
                );
            }
            if samples.len() == required_samples {
                break;
            }
        }
        if attempt == maximum_attempts {
            bail!(
                "collected only {} of {required_samples} face samples after {maximum_attempts} frames",
                samples.len()
            );
        }
        thread::sleep(Duration::from_millis(200).saturating_sub(sample_started.elapsed()));
    }

    let profile = CalibrationProfile::from_samples(label.clone(), &samples)?;
    let mut calibration = CalibrationSet::load(&output)?;
    calibration.upsert(profile);
    calibration.save(&output)?;
    println!(
        "saved calibration label={label} samples={} path={}",
        samples.len(),
        output.display()
    );
    Ok(())
}

struct SweepCalibrationOptions {
    swipes: NonZeroU32,
    seconds_per_swipe: NonZeroU64,
    settle_seconds: u64,
    inference_width: NonZeroU32,
    model: PathBuf,
    output: PathBuf,
}

fn calibrate_sweep(
    label: String,
    camera_args: CameraArgs,
    options: SweepCalibrationOptions,
) -> Result<()> {
    validate_label(&label)?;
    let sweep_duration = Duration::from_secs(options.seconds_per_swipe.get())
        .checked_mul(options.swipes.get())
        .ok_or_else(|| eyre!("calibration sweep duration is too large"))?;
    let mut camera = Camera::open(camera_args.into())?;
    let mut detector = load_detector(
        &options.model,
        Size::new(camera_args.width as i32, camera_args.height as i32),
    )?;
    let mut face_landmarker = AttentionMesh::load_embedded()?;

    println!(
        "Look at the LEFT edge of display '{label}'. After {} seconds, sweep steadily to the opposite edge in {} seconds, reverse direction at each edge, and complete {} edge-to-edge swipes.",
        options.settle_seconds,
        options.seconds_per_swipe,
        options.swipes,
    );
    io::stdout().flush()?;
    thread::sleep(Duration::from_secs(options.settle_seconds));

    let started = Instant::now();
    let mut samples = Vec::new();
    let mut announced_swipe = 0_u32;
    while started.elapsed() < sweep_duration {
        let sample_started = Instant::now();
        let frame = camera.read()?;
        let detections = detector.detect_resized(&frame, options.inference_width.get())?;
        if let Some(features) = primary_face(&detections).and_then(|face| {
            tolerate_attention_error(attention_features(&frame, face, &mut face_landmarker))
        }) {
            samples.push(features);
        }
        let elapsed_swipes = (started.elapsed().as_secs() / options.seconds_per_swipe.get()) as u32;
        let elapsed_swipes = elapsed_swipes.min(options.swipes.get());
        if elapsed_swipes > announced_swipe {
            announced_swipe = elapsed_swipes;
            println!(
                "calibration label={label} swipes={announced_swipe}/{} samples={}",
                options.swipes,
                samples.len()
            );
            io::stdout().flush()?;
        }
        thread::sleep(Duration::from_millis(200).saturating_sub(sample_started.elapsed()));
    }

    if samples.len() < 15 {
        bail!(
            "calibration sweep collected only {} valid face-and-iris samples; at least 15 are required",
            samples.len()
        );
    }
    samples.sort_unstable_by(|left, right| left.gaze_horizontal.total_cmp(&right.gaze_horizontal));
    let gaze_span = samples.last().unwrap().gaze_horizontal - samples[0].gaze_horizontal;
    if !gaze_span.is_finite() || gaze_span < 0.025 {
        bail!(
            "calibration sweep iris range {gaze_span:.4} is too small; move your gaze between both display edges"
        );
    }

    let first_boundary = samples.len() / 3;
    let second_boundary = samples.len() * 2 / 3;
    let groups = [
        ("left-edge", &samples[..first_boundary]),
        ("center", &samples[first_boundary..second_boundary]),
        ("right-edge", &samples[second_boundary..]),
    ];
    let mut calibration = CalibrationSet::load(&options.output)?;
    for (prototype, group) in groups {
        let profile =
            CalibrationProfile::from_prototype_samples(label.clone(), prototype.to_owned(), group)?;
        println!(
            "calibration label={label} prototype={prototype} samples={} gaze_horizontal={:.4}",
            profile.sample_count, profile.mean.gaze_horizontal
        );
        calibration.upsert(profile);
    }
    calibration.save(&options.output)?;
    println!(
        "saved calibration label={label} prototypes=3 swipes={} samples={} gaze_span={gaze_span:.4} path={}",
        options.swipes,
        samples.len(),
        options.output.display()
    );
    Ok(())
}

fn destinations(left_host: Address, right_host: Address) -> Vec<Destination> {
    vec![
        Destination {
            label: "left".to_owned(),
            address: left_host.to_string(),
        },
        Destination {
            label: "right".to_owned(),
            address: right_host.to_string(),
        },
    ]
}

#[derive(Debug, Clone, Copy)]
struct PresenceOptions {
    idle_after: Duration,
    probe_interval: Duration,
}

struct TrackOptions {
    frames: Option<NonZeroU32>,
    inference_width: NonZeroU32,
    maximum_distance: f32,
    minimum_margin: f32,
    fast_maximum_distance: f32,
    fast_minimum_margin: f32,
    sample_interval: Duration,
    presence: Option<PresenceOptions>,
    dwell: Duration,
    fast_dwell: Duration,
    cooldown: Duration,
    verbose: bool,
    model: PathBuf,
    calibration: PathBuf,
}

fn route(
    camera_args: CameraArgs,
    track_options: TrackOptions,
    server_options: bluetooth_hid::ServerOptions,
    input_options: CaptureOptions,
    destinations: Vec<Destination>,
    manual_override: Duration,
) -> Result<()> {
    let (selection_tx, selection_rx) = mpsc::channel();
    thread::Builder::new()
        .name("attention-tracker".to_owned())
        .spawn(move || {
            let callback_tx = selection_tx.clone();
            if let Err(error) = track_with_focus(camera_args, track_options, move |label| {
                callback_tx
                    .send(bluetooth_hid::SelectionUpdate::Focus(label.to_owned()))
                    .map_err(|_| eyre!("keyboard router stopped"))
            }) {
                let _ =
                    selection_tx.send(bluetooth_hid::SelectionUpdate::Failed(format!("{error:#}")));
            }
        })?;

    bluetooth_hid::serve_routed(
        server_options,
        bluetooth_hid::RoutingOptions {
            destinations,
            selected: None,
            selection_updates: Some(selection_rx),
            manual_override,
            input: input_options,
        },
    )
}

fn track(camera_args: CameraArgs, options: TrackOptions) -> Result<()> {
    track_with_focus(camera_args, options, |_| Ok(()))
}

fn track_with_focus(
    camera_args: CameraArgs,
    options: TrackOptions,
    mut handle_focus: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let calibration = CalibrationSet::load(&options.calibration)?;
    let classifier = AttentionClassifier::new(
        &calibration,
        options.maximum_distance,
        options.minimum_margin,
    )?;
    if !options.fast_maximum_distance.is_finite()
        || options.fast_maximum_distance <= 0.0
        || options.fast_maximum_distance > options.maximum_distance
    {
        bail!("fast maximum distance must be positive and no greater than maximum distance");
    }
    if !options.fast_minimum_margin.is_finite()
        || options.fast_minimum_margin < options.minimum_margin
    {
        bail!("fast minimum margin must be no less than minimum margin");
    }
    let adaptive_dwell = options.fast_dwell < options.dwell;
    let mut tracker = if adaptive_dwell {
        AttentionTracker::with_fast_dwell(options.dwell, options.fast_dwell, options.cooldown)
    } else {
        AttentionTracker::new(options.dwell, options.cooldown)
    };
    let mut camera = Camera::open(camera_args.into())?;
    let mut detector = load_detector(
        &options.model,
        Size::new(camera_args.width as i32, camera_args.height as i32),
    )?;
    let mut face_landmarker = AttentionMesh::load_embedded()?;
    let started = Instant::now();
    let mut presence = options
        .presence
        .map(|presence| PresenceTracker::new(presence.idle_after));
    let mut frame_number = 0_u32;

    while options
        .frames
        .is_none_or(|maximum| frame_number < maximum.get())
    {
        let sample_started = Instant::now();
        frame_number += 1;
        let frame = camera.read()?;
        let detections = detector.detect_resized(&frame, options.inference_width.get())?;
        let face = primary_face(&detections);
        if let Some(presence) = presence.as_mut() {
            match presence.observe(face.is_some(), started.elapsed()) {
                PresenceTransition::EnteredIdle => println!(
                    "presence state=idle probe_interval_seconds={}",
                    options
                        .presence
                        .expect("presence options exist")
                        .probe_interval
                        .as_secs()
                ),
                PresenceTransition::BecameActive => println!("presence state=active"),
                PresenceTransition::None => {}
            }
        }
        let classification = face
            .and_then(|face| {
                tolerate_attention_error(attention_features(&frame, face, &mut face_landmarker))
            })
            .and_then(|features| classifier.classify(features));

        let high_confidence = classification.as_ref().is_some_and(|classification| {
            classification.distance <= options.fast_maximum_distance
                && classification.margin >= options.fast_minimum_margin
        });
        if options.verbose {
            if let Some(classification) = &classification {
                println!(
                    "frame={frame_number} attention={} confidence={} distance={:.3} margin={:.3}",
                    classification.label,
                    if high_confidence { "high" } else { "normal" },
                    classification.distance,
                    classification.margin
                );
            } else {
                println!("frame={frame_number} attention=unknown");
            }
        }

        let observed = classification
            .as_ref()
            .map(|classification| classification.label.as_str());
        let now = started.elapsed();
        let change = if adaptive_dwell {
            tracker.observe_confident(observed, high_confidence, now)
        } else {
            tracker.observe(observed, now)
        };
        if let Some(change) = change {
            event_log::focus(&change.current);
            println!(
                "focus previous={} current={}",
                change.previous.as_deref().unwrap_or("none"),
                change.current
            );
            io::stdout().flush()?;
            handle_focus(&change.current)?;
        }

        let next_interval = if presence.as_ref().is_some_and(PresenceTracker::is_idle) {
            options
                .presence
                .expect("presence options exist")
                .probe_interval
        } else {
            options.sample_interval
        };
        thread::sleep(next_interval.saturating_sub(sample_started.elapsed()));
    }

    println!(
        "summary frames={frame_number} current={}",
        tracker.current().unwrap_or("none")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn transient_attention_errors_become_unknown_observations() {
        let error = Err::<Option<u8>, _>(eyre!("degenerate eye axis"));
        assert_eq!(tolerate_attention_error(error), None);
        assert_eq!(tolerate_attention_error(Ok(Some(7))), Some(7));
    }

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
            _ => panic!("expected probe command"),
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
            _ => panic!("expected detect command"),
        }
    }

    #[test]
    fn parses_gaze_defaults() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "gaze"]).unwrap();
        match cli.command {
            Command::Gaze {
                camera,
                frames,
                inference_width,
            } => {
                assert_eq!(camera.width, 640);
                assert_eq!(frames.get(), 30);
                assert_eq!(inference_width.get(), 640);
            }
            _ => panic!("expected gaze command"),
        }
    }

    #[test]
    fn parses_gaze_image() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "gaze-image", "frame.jpg"]).unwrap();
        match cli.command {
            Command::GazeImage {
                image,
                inference_width,
            } => {
                assert_eq!(image, PathBuf::from("frame.jpg"));
                assert_eq!(inference_width.get(), 640);
            }
            _ => panic!("expected gaze-image command"),
        }
    }

    #[test]
    fn parses_calibration_defaults() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "calibrate", "left"]).unwrap();
        match cli.command {
            Command::Calibrate {
                label,
                samples,
                settle_seconds,
                inference_width,
                output,
                ..
            } => {
                assert_eq!(label, "left");
                assert_eq!(samples.get(), 60);
                assert_eq!(settle_seconds, 3);
                assert_eq!(inference_width.get(), 640);
                assert_eq!(output, PathBuf::from(DEFAULT_CALIBRATION_PATH));
            }
            _ => panic!("expected calibrate command"),
        }
    }

    #[test]
    fn parses_hid_server_defaults() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "hid-server"]).unwrap();
        match cli.command {
            Command::HidServer {
                adapter,
                alias,
                pairing_seconds,
            } => {
                assert_eq!(adapter, "hci0");
                assert_eq!(alias, "Nexdesk Keyboard");
                assert_eq!(pairing_seconds, None);
            }
            _ => panic!("expected hid-server command"),
        }
    }

    #[test]
    fn parses_attention_route_defaults() {
        let cli = Cli::try_parse_from([
            "nexdesk-pi",
            "route",
            "--left-host",
            "E8:BF:B8:59:59:06",
            "--right-host",
            "68:5E:DD:55:7F:56",
        ])
        .unwrap();
        match cli.command {
            Command::Route {
                camera,
                adapter,
                input_device,
                name,
                left_host,
                right_host,
                manual_override_ms,
                inference_width,
                fast_maximum_distance,
                fast_minimum_margin,
                sample_interval_ms,
                idle_after_seconds,
                idle_probe_seconds,
                dwell_ms,
                fast_dwell_ms,
                cooldown_ms,
                calibration,
                ..
            } => {
                assert_eq!(camera.width, 640);
                assert_eq!(adapter, "hci0");
                assert_eq!(input_device, None);
                assert_eq!(name, DEFAULT_KEYBOARD_NAME);
                assert_eq!(left_host.to_string(), "E8:BF:B8:59:59:06");
                assert_eq!(right_host.to_string(), "68:5E:DD:55:7F:56");
                assert_eq!(manual_override_ms, 2000);
                assert_eq!(inference_width.get(), 640);
                assert_eq!(fast_maximum_distance, 2.0);
                assert_eq!(fast_minimum_margin, 2.0);
                assert_eq!(sample_interval_ms, 200);
                assert_eq!(idle_after_seconds.get(), 10);
                assert_eq!(idle_probe_seconds.get(), 5);
                assert_eq!(dwell_ms, 300);
                assert_eq!(fast_dwell_ms, 100);
                assert_eq!(cooldown_ms, 500);
                assert_eq!(calibration, PathBuf::from(DEFAULT_CALIBRATION_PATH));
            }
            _ => panic!("expected route command"),
        }
    }

    #[test]
    fn parses_route_keyboard() {
        let cli = Cli::try_parse_from([
            "nexdesk-pi",
            "route-keyboard",
            "--left-host",
            "E8:BF:B8:59:59:06",
            "--right-host",
            "68:5E:DD:55:7F:56",
        ])
        .unwrap();
        match cli.command {
            Command::RouteKeyboard {
                adapter,
                device,
                name,
                left_host,
                right_host,
                selected,
                ..
            } => {
                assert_eq!(adapter, "hci0");
                assert_eq!(device, None);
                assert_eq!(name, DEFAULT_KEYBOARD_NAME);
                assert_eq!(left_host.to_string(), "E8:BF:B8:59:59:06");
                assert_eq!(right_host.to_string(), "68:5E:DD:55:7F:56");
                assert_eq!(selected, "left");
            }
            _ => panic!("expected route-keyboard command"),
        }
    }

    #[test]
    fn parses_input_monitor_defaults() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "input-monitor"]).unwrap();
        match cli.command {
            Command::InputMonitor {
                device,
                name,
                events,
                hid_reports,
            } => {
                assert_eq!(device, None);
                assert_eq!(name, DEFAULT_KEYBOARD_NAME);
                assert_eq!(events, None);
                assert!(!hid_reports);
            }
            _ => panic!("expected input-monitor command"),
        }
    }

    #[test]
    fn parses_input_monitor_overrides() {
        let cli = Cli::try_parse_from([
            "nexdesk-pi",
            "input-monitor",
            "--device",
            "/dev/input/event7",
            "--name",
            "Other keyboard",
            "--events",
            "4",
            "--hid-reports",
        ])
        .unwrap();
        match cli.command {
            Command::InputMonitor {
                device,
                name,
                events,
                hid_reports,
            } => {
                assert_eq!(device, Some(PathBuf::from("/dev/input/event7")));
                assert_eq!(name, "Other keyboard");
                assert_eq!(events.map(NonZeroU32::get), Some(4));
                assert!(hid_reports);
            }
            _ => panic!("expected input-monitor command"),
        }
    }

    #[test]
    fn parses_calibration_sweep_defaults() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "calibrate-sweep", "left"]).unwrap();
        match cli.command {
            Command::CalibrateSweep {
                label,
                camera,
                swipes,
                seconds_per_swipe,
                settle_seconds,
                inference_width,
                output,
                ..
            } => {
                assert_eq!(label, "left");
                assert_eq!(camera.width, 640);
                assert_eq!(camera.height, 480);
                assert_eq!(swipes.get(), 5);
                assert_eq!(seconds_per_swipe.get(), 3);
                assert_eq!(settle_seconds, 3);
                assert_eq!(inference_width.get(), 640);
                assert_eq!(output, PathBuf::from(DEFAULT_CALIBRATION_PATH));
            }
            _ => panic!("expected calibrate-sweep command"),
        }
    }

    #[test]
    fn parses_track_defaults() {
        let cli = Cli::try_parse_from(["nexdesk-pi", "track"]).unwrap();
        match cli.command {
            Command::Track {
                frames,
                inference_width,
                maximum_distance,
                minimum_margin,
                dwell_ms,
                cooldown_ms,
                verbose,
                calibration,
                ..
            } => {
                assert_eq!(frames, None);
                assert_eq!(inference_width.get(), 640);
                assert_eq!(maximum_distance, 4.0);
                assert_eq!(minimum_margin, 0.5);
                assert_eq!(dwell_ms, 300);
                assert_eq!(cooldown_ms, 500);
                assert!(!verbose);
                assert_eq!(calibration, PathBuf::from(DEFAULT_CALIBRATION_PATH));
            }
            _ => panic!("expected track command"),
        }
    }

    #[test]
    fn rejects_zero_detect_frames() {
        assert!(Cli::try_parse_from(["nexdesk-pi", "detect", "--frames", "0"]).is_err());
    }

    #[test]
    fn rejects_zero_input_events() {
        assert!(Cli::try_parse_from(["nexdesk-pi", "input-monitor", "--events", "0"]).is_err());
    }

    #[test]
    fn rejects_zero_pairing_window() {
        assert!(
            Cli::try_parse_from(["nexdesk-pi", "hid-server", "--pairing-seconds", "0"]).is_err()
        );
    }
}
