mod camera;

use camera::CameraConfig;
use clap::{Parser, Subcommand};
use color_eyre::eyre::Result;

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open a camera and report the negotiated capture format.
    Probe {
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
    },
}

fn main() -> Result<()> {
    color_eyre::install()?;

    match Cli::parse().command {
        Command::Probe {
            device,
            width,
            height,
            fps,
            warmup_frames,
        } => {
            let report = camera::probe(CameraConfig {
                device,
                width,
                height,
                fps,
                warmup_frames,
            })?;
            println!(
                "camera={device} resolution={}x{} fps={:.2} channels={}",
                report.width, report.height, report.fps, report.channels
            );
        }
    }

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
            Command::Probe {
                device,
                width,
                height,
                fps,
                warmup_frames,
            } => {
                assert_eq!(device, 0);
                assert_eq!((width, height, fps, warmup_frames), (640, 480, 30, 5));
            }
        }
    }
}
