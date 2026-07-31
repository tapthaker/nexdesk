mod bluetooth_hid;
mod hid;
mod input;
mod routing;

use std::{num::NonZeroU32, path::PathBuf, time::Duration};

use bluer::Address;
use bluetooth_hid::{RoutingOptions, ServerOptions};
use clap::{Parser, Subcommand};
use color_eyre::eyre::Result;
use input::{CaptureOptions, MonitorOptions, DEFAULT_KEYBOARD_NAME};
use routing::Destination;

const DEFAULT_ALIAS: &str = "Nexdesk Input";

#[derive(Debug, Parser)]
#[command(version, about = "Low-latency manual Bluetooth HID keyboard switch")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Route the SliceMK to one of two Bluetooth hosts.
    Route {
        /// BlueZ adapter name or permanent Bluetooth address.
        #[arg(long, default_value = "hci0")]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = DEFAULT_ALIAS)]
        alias: String,

        /// Input event device path; omit to discover the device by name.
        #[arg(long)]
        device: Option<PathBuf>,

        /// Exact input device name used for automatic discovery.
        #[arg(long, default_value = DEFAULT_KEYBOARD_NAME)]
        name: String,

        /// Apple Magic Trackpad Bluetooth address.
        #[arg(long)]
        trackpad: Address,

        /// Bluetooth address selected by Command/Super+[.
        #[arg(long)]
        left_host: Address,

        /// Bluetooth address selected by Command/Super+].
        #[arg(long)]
        right_host: Address,

        /// Initial destination, either left or right.
        #[arg(long, default_value = "left")]
        selected: String,
    },

    /// Run the Bluetooth HID server, optionally opening a bounded pairing window.
    HidServer {
        /// BlueZ adapter name or permanent Bluetooth address.
        #[arg(long, default_value = "hci0")]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = DEFAULT_ALIAS)]
        alias: String,

        /// Enable discovery and pairing for this many seconds.
        #[arg(long)]
        pairing_seconds: Option<NonZeroU32>,
    },

    /// Print SliceMK events without taking exclusive control of the keyboard.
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

        /// Also print each encoded Bluetooth HID report.
        #[arg(long)]
        hid_reports: bool,
    },
}

fn main() -> Result<()> {
    color_eyre::install()?;
    match Cli::parse().command {
        Command::Route {
            adapter,
            alias,
            device,
            name,
            trackpad,
            left_host,
            right_host,
            selected,
        } => bluetooth_hid::serve_routed(
            ServerOptions {
                adapter,
                alias,
                pairing_window: None,
            },
            RoutingOptions {
                destinations: destinations(left_host, right_host),
                selected,
                trackpad,
                input: CaptureOptions { device, name },
            },
        )?,
        Command::HidServer {
            adapter,
            alias,
            pairing_seconds,
        } => bluetooth_hid::serve(ServerOptions {
            adapter,
            alias,
            pairing_window: pairing_seconds
                .map(|seconds| Duration::from_secs(u64::from(seconds.get()))),
        })?,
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
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_route_defaults() {
        let cli = Cli::try_parse_from([
            "nexdesk-hid",
            "route",
            "--trackpad",
            "00:81:2A:90:96:9A",
            "--left-host",
            "E8:BF:B8:59:59:06",
            "--right-host",
            "68:5E:DD:55:7F:56",
        ])
        .unwrap();
        match cli.command {
            Command::Route {
                adapter,
                name,
                trackpad,
                left_host,
                right_host,
                selected,
                ..
            } => {
                assert_eq!(adapter, "hci0");
                assert_eq!(name, DEFAULT_KEYBOARD_NAME);
                assert_eq!(trackpad.to_string(), "00:81:2A:90:96:9A");
                assert_eq!(left_host.to_string(), "E8:BF:B8:59:59:06");
                assert_eq!(right_host.to_string(), "68:5E:DD:55:7F:56");
                assert_eq!(selected, "left");
            }
            _ => panic!("expected route command"),
        }
    }

    #[test]
    fn rejects_zero_pairing_window() {
        assert!(
            Cli::try_parse_from(["nexdesk-hid", "hid-server", "--pairing-seconds", "0"]).is_err()
        );
    }
}
