use color_eyre::eyre::{bail, Result, WrapErr};
use opencv::{
    core::Mat,
    prelude::{MatTraitConst, VideoCaptureTrait, VideoCaptureTraitConst},
    videoio::{VideoCapture, CAP_ANY, CAP_PROP_FPS, CAP_PROP_FRAME_HEIGHT, CAP_PROP_FRAME_WIDTH},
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
        if self.fps == 0 {
            bail!("camera frame rate must be greater than zero");
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeReport {
    pub width: i32,
    pub height: i32,
    pub fps: f64,
    pub channels: i32,
}

pub fn probe(config: CameraConfig) -> Result<ProbeReport> {
    let config = config.validate()?;
    let mut capture = VideoCapture::new(config.device, CAP_ANY)
        .wrap_err_with(|| format!("failed to create camera device {}", config.device))?;

    if !capture.is_opened()? {
        bail!("camera device {} could not be opened", config.device);
    }

    capture.set(CAP_PROP_FRAME_WIDTH, f64::from(config.width))?;
    capture.set(CAP_PROP_FRAME_HEIGHT, f64::from(config.height))?;
    capture.set(CAP_PROP_FPS, f64::from(config.fps))?;

    let mut frame = Mat::default();
    for _ in 0..config.warmup_frames {
        if !capture.read(&mut frame)? {
            bail!("camera device {} stopped during warmup", config.device);
        }
    }

    if !capture.read(&mut frame)? || frame.empty() {
        bail!("camera device {} returned an empty frame", config.device);
    }

    let size = frame.size()?;
    Ok(ProbeReport {
        width: size.width,
        height: size.height,
        fps: capture.get(CAP_PROP_FPS)?,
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
