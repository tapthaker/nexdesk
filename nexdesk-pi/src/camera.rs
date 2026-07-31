use color_eyre::eyre::{bail, Result, WrapErr};
use opencv::{
    core::Mat,
    prelude::{MatTraitConst, VideoCaptureTrait, VideoCaptureTraitConst},
    videoio::{
        VideoCapture, CAP_GSTREAMER, CAP_PROP_FPS, CAP_PROP_FRAME_HEIGHT, CAP_PROP_FRAME_WIDTH,
        CAP_V4L2,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraConfig {
    pub device: i32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub warmup_frames: u32,
}

impl CameraConfig {
    pub fn validate(self) -> Result<Self> {
        if self.device < 0 {
            bail!("camera device index must be non-negative");
        }
        if self.width == 0 || self.height == 0 {
            bail!("camera dimensions must be greater than zero");
        }
        if self.width > i32::MAX as u32 || self.height > i32::MAX as u32 {
            bail!("camera dimensions exceed OpenCV limits");
        }
        if self.fps == 0 {
            bail!("camera frame rate must be greater than zero");
        }
        Ok(self)
    }
}

pub struct Camera {
    capture: VideoCapture,
    device: i32,
}

impl Camera {
    pub fn open(config: CameraConfig) -> Result<Self> {
        let config = config.validate()?;
        let backend = std::env::var("NEXDESK_CAMERA_BACKEND")
            .unwrap_or_else(|_| "v4l2".to_owned())
            .to_ascii_lowercase();
        let capture = match backend.as_str() {
            "v4l2" => {
                let mut capture =
                    VideoCapture::new(config.device, CAP_V4L2).wrap_err_with(|| {
                        format!("failed to create camera device {}", config.device)
                    })?;
                capture.set(CAP_PROP_FRAME_WIDTH, f64::from(config.width))?;
                capture.set(CAP_PROP_FRAME_HEIGHT, f64::from(config.height))?;
                capture.set(CAP_PROP_FPS, f64::from(config.fps))?;
                capture
            }
            "nvdec" => {
                let pipeline = nvdec_pipeline(config);
                VideoCapture::from_file(&pipeline, CAP_GSTREAMER)
                    .wrap_err("failed to create NVDEC GStreamer camera pipeline")?
            }
            _ => bail!("NEXDESK_CAMERA_BACKEND must be v4l2 or nvdec"),
        };

        if !capture.is_opened()? {
            bail!("camera device {} could not be opened", config.device);
        }
        println!("camera backend={backend}");

        let mut camera = Self {
            capture,
            device: config.device,
        };
        for _ in 0..config.warmup_frames {
            camera.read()?;
        }
        Ok(camera)
    }

    pub fn read(&mut self) -> Result<Mat> {
        let mut frame = Mat::default();
        if !self.capture.read(&mut frame)? || frame.empty() {
            bail!("camera device {} returned an empty frame", self.device);
        }
        Ok(frame)
    }

    pub fn negotiated_fps(&self) -> Result<f64> {
        Ok(self.capture.get(CAP_PROP_FPS)?)
    }
}

fn nvdec_pipeline(config: CameraConfig) -> String {
    format!(
        "v4l2src device=/dev/video{} io-mode=mmap ! video/x-h264,width={},height={},framerate={}/1 ! h264parse ! nvh264dec max-display-delay=0 ! cudaconvertscale ! video/x-raw(memory:CUDAMemory),format=BGR ! cudadownload ! video/x-raw,format=BGR ! appsink drop=true max-buffers=1 sync=false",
        config.device, config.width, config.height, config.fps
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeReport {
    pub width: i32,
    pub height: i32,
    pub fps: f64,
    pub channels: i32,
}

pub fn probe(config: CameraConfig) -> Result<ProbeReport> {
    let mut camera = Camera::open(config)?;
    let frame = camera.read()?;
    let size = frame.size()?;

    Ok(ProbeReport {
        width: size.width,
        height: size.height,
        fps: camera.negotiated_fps()?,
        channels: frame.channels(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_config() -> CameraConfig {
        CameraConfig {
            device: 0,
            width: 640,
            height: 480,
            fps: 30,
            warmup_frames: 5,
        }
    }

    #[test]
    fn builds_nvdec_pipeline_for_camera_configuration() {
        let pipeline = nvdec_pipeline(valid_config());
        assert!(pipeline.contains("device=/dev/video0"));
        assert!(pipeline.contains("video/x-h264,width=640,height=480,framerate=30/1"));
        assert!(pipeline.contains("nvh264dec max-display-delay=0"));
        assert!(pipeline.contains("video/x-raw(memory:CUDAMemory),format=BGR"));
        assert!(pipeline.ends_with("appsink drop=true max-buffers=1 sync=false"));
    }

    #[test]
    fn accepts_valid_camera_configuration() {
        assert_eq!(valid_config().validate().unwrap(), valid_config());
    }

    #[test]
    fn rejects_negative_device_index() {
        let config = CameraConfig {
            device: -1,
            ..valid_config()
        };
        assert!(config
            .validate()
            .unwrap_err()
            .to_string()
            .contains("non-negative"));
    }

    #[test]
    fn rejects_zero_dimensions() {
        for config in [
            CameraConfig {
                width: 0,
                ..valid_config()
            },
            CameraConfig {
                height: 0,
                ..valid_config()
            },
        ] {
            assert!(config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("dimensions"));
        }
    }

    #[test]
    fn rejects_dimensions_above_opencv_limits() {
        let config = CameraConfig {
            width: i32::MAX as u32 + 1,
            ..valid_config()
        };
        assert!(config
            .validate()
            .unwrap_err()
            .to_string()
            .contains("OpenCV limits"));
    }

    #[test]
    fn rejects_zero_frame_rate() {
        let config = CameraConfig {
            fps: 0,
            ..valid_config()
        };
        assert!(config
            .validate()
            .unwrap_err()
            .to_string()
            .contains("frame rate"));
    }
}
