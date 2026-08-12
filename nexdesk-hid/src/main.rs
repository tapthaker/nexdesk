mod backlog;
mod bluetooth_hid;
mod diagnostics;
mod hci_latency;
mod hci_monitor;
mod hid;
mod input;
mod keyboard;
mod routing;
mod session;
mod trackpad_hid;
mod usb_keyboard;

use std::{num::NonZeroU32, path::PathBuf, time::Duration};

use bluer::Address;
use bluetooth_hid::{RoutingOptions, ServerOptions};
use clap::{Parser, Subcommand};
use color_eyre::eyre::Result;
use input::{CaptureOptions, MonitorOptions, DEFAULT_HID_NAME};
use routing::Destination;

#[derive(Debug, Parser)]
#[command(version, about = "Low-latency manual Bluetooth HID input switch")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Route the SliceMK and hot-plugged USB keyboards to one Bluetooth host.
    Route {
        /// BlueZ adapter name or permanent Bluetooth address.
        #[arg(long, default_value = "hci0")]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = "Nexdesk Keyboard")]
        alias: String,

        /// Raw HID device path; omit to discover the device by name.
        #[arg(long)]
        device: Option<PathBuf>,

        /// Exact raw HID name used for automatic discovery.
        #[arg(long, default_value = DEFAULT_HID_NAME)]
        name: String,

        /// Disable automatic capture of hot-plugged USB keyboards.
        #[arg(long)]
        no_usb_keyboards: bool,

        /// Bluetooth address selected by Command/Super+[.
        #[arg(long)]
        left_host: Address,

        /// Bluetooth address selected by Command/Super+].
        #[arg(long)]
        right_host: Address,

        /// Initial destination, either left or right.
        #[arg(long, default_value = "left")]
        selected: String,

        /// File updated atomically whenever the selected destination changes.
        #[arg(long)]
        route_state: Option<PathBuf>,
    },

    /// Run the Bluetooth HID server, optionally opening a bounded pairing window.
    HidServer {
        /// BlueZ adapter name or permanent Bluetooth address.
        #[arg(long, default_value = "hci0")]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = "Nexdesk Keyboard")]
        alias: String,

        /// Enable discovery and pairing for this many seconds.
        #[arg(long)]
        pairing_seconds: Option<NonZeroU32>,
    },

    /// Route a physical Magic Trackpad through an isolated Bluetooth identity.
    TrackpadRoute {
        /// BlueZ adapter name or permanent Bluetooth address.
        #[arg(long)]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = "Nexdesk Trackpad")]
        alias: String,

        /// Physical Apple Magic Trackpad Bluetooth address.
        #[arg(long)]
        trackpad: Address,

        /// Bluetooth address selected by Command/Super+[.
        #[arg(long)]
        left_host: Address,

        /// Bluetooth address selected by Command/Super+].
        #[arg(long)]
        right_host: Address,

        /// Route-state file published by the keyboard service.
        #[arg(long, default_value = "/run/nexdesk-hid/selected")]
        route_state: PathBuf,
    },

    /// Run the isolated trackpad HID server for a bounded pairing window.
    TrackpadServer {
        /// BlueZ adapter name or permanent Bluetooth address.
        #[arg(long)]
        adapter: String,

        /// Bluetooth name advertised to host computers.
        #[arg(long, default_value = "Nexdesk Trackpad")]
        alias: String,

        /// Enable discovery and pairing for this many seconds.
        #[arg(long)]
        pairing_seconds: Option<NonZeroU32>,
    },

    /// Print native SliceMK reports without taking exclusive control of the device.
    InputMonitor {
        /// Raw HID device path; omit to discover the device by name.
        #[arg(long)]
        device: Option<PathBuf>,

        /// Exact raw HID name used for automatic discovery.
        #[arg(long, default_value = DEFAULT_HID_NAME)]
        name: String,

        /// Stop after this many native HID reports.
        #[arg(long)]
        events: Option<NonZeroU32>,

        /// Also print the bytes of each native HID report.
        #[arg(long)]
        hid_reports: bool,
    },
}

fn main() -> Result<()> {
    color_eyre::install()?;
    let command = Cli::parse().command;
    match &command {
        Command::Route { .. } | Command::HidServer { .. } => diagnostics::init("keyboard"),
        Command::TrackpadRoute { .. } | Command::TrackpadServer { .. } => {
            diagnostics::init("trackpad")
        }
        Command::InputMonitor { .. } => {}
    }
    let result = match command {
        Command::Route {
            adapter,
            alias,
            device,
            name,
            no_usb_keyboards,
            left_host,
            right_host,
            selected,
            route_state,
        } => bluetooth_hid::serve_routed(
            ServerOptions {
                adapter,
                alias,
                pairing_window: None,
            },
            RoutingOptions {
                destinations: destinations(left_host, right_host),
                selected,
                route_state,
                input: CaptureOptions { device, name },
                usb_keyboards: !no_usb_keyboards,
            },
        ),
        Command::HidServer {
            adapter,
            alias,
            pairing_seconds,
        } => bluetooth_hid::serve(ServerOptions {
            adapter,
            alias,
            pairing_window: pairing_seconds
                .map(|seconds| Duration::from_secs(u64::from(seconds.get()))),
        }),
        Command::TrackpadRoute {
            adapter,
            alias,
            trackpad,
            left_host,
            right_host,
            route_state,
        } => trackpad_hid::serve_routed(
            trackpad_hid::ServerOptions {
                adapter,
                alias,
                pairing_window: None,
            },
            trackpad_hid::RoutingOptions {
                destinations: destinations(left_host, right_host),
                trackpad,
                route_state,
            },
        ),
        Command::TrackpadServer {
            adapter,
            alias,
            pairing_seconds,
        } => trackpad_hid::serve(trackpad_hid::ServerOptions {
            adapter,
            alias,
            pairing_window: pairing_seconds
                .map(|seconds| Duration::from_secs(u64::from(seconds.get()))),
        }),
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
        }),
    };
    if let Err(error) = &result {
        diagnostics::error(format!(
            "nexdesk-hid state=stopped cause=fatal-error error={error:#?}"
        ));
    }
    result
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
                no_usb_keyboards,
                left_host,
                right_host,
                selected,
                ..
            } => {
                assert_eq!(adapter, "hci0");
                assert_eq!(name, DEFAULT_HID_NAME);
                assert!(!no_usb_keyboards);
                assert_eq!(left_host.to_string(), "E8:BF:B8:59:59:06");
                assert_eq!(right_host.to_string(), "68:5E:DD:55:7F:56");
                assert_eq!(selected, "left");
            }
            _ => panic!("expected route command"),
        }
    }

    #[test]
    fn parses_usb_keyboard_opt_out() {
        let cli = Cli::try_parse_from([
            "nexdesk-hid",
            "route",
            "--left-host",
            "E8:BF:B8:59:59:06",
            "--right-host",
            "68:5E:DD:55:7F:56",
            "--no-usb-keyboards",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Route {
                no_usb_keyboards: true,
                ..
            }
        ));
    }

    #[test]
    fn parses_trackpad_route() {
        let cli = Cli::try_parse_from([
            "nexdesk-hid",
            "trackpad-route",
            "--adapter",
            "6C:4C:BC:B5:44:FE",
            "--trackpad",
            "00:81:2A:90:96:9A",
            "--left-host",
            "E8:BF:B8:59:59:06",
            "--right-host",
            "68:5E:DD:55:7F:56",
        ])
        .unwrap();
        match cli.command {
            Command::TrackpadRoute {
                adapter,
                trackpad,
                route_state,
                ..
            } => {
                assert_eq!(adapter, "6C:4C:BC:B5:44:FE");
                assert_eq!(trackpad.to_string(), "00:81:2A:90:96:9A");
                assert_eq!(route_state, PathBuf::from("/run/nexdesk-hid/selected"));
            }
            _ => panic!("expected trackpad-route command"),
        }
    }

    #[test]
    fn rejects_zero_pairing_window() {
        assert!(
            Cli::try_parse_from(["nexdesk-hid", "hid-server", "--pairing-seconds", "0"]).is_err()
        );
    }
}
