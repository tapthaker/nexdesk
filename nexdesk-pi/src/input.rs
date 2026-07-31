use std::{
    io::{self, Write},
    num::NonZeroU32,
    path::{Path, PathBuf},
};

use color_eyre::eyre::{bail, Result, WrapErr};
use evdev::{Device, InputEventKind};

pub const DEFAULT_KEYBOARD_NAME: &str = "SliceMK ErgoDox Keyboard";

pub struct MonitorOptions {
    pub device: Option<PathBuf>,
    pub name: String,
    pub events: Option<NonZeroU32>,
}

pub fn monitor(options: MonitorOptions) -> Result<()> {
    let (path, mut device) = open_device(options.device.as_deref(), &options.name)?;
    let name = device.name().unwrap_or("unknown");
    println!(
        "input device={} name={name:?} mode=non-grabbing",
        path.display()
    );
    io::stdout().flush()?;

    let mut event_count = 0_u32;
    while options
        .events
        .is_none_or(|maximum| event_count < maximum.get())
    {
        for event in device
            .fetch_events()
            .wrap_err_with(|| format!("failed to read input events from {}", path.display()))?
        {
            let InputEventKind::Key(key) = event.kind() else {
                continue;
            };

            println!(
                "key code={} name={key:?} action={} value={}",
                event.code(),
                key_action(event.value()),
                event.value()
            );
            io::stdout().flush()?;
            event_count += 1;
            if options
                .events
                .is_some_and(|maximum| event_count >= maximum.get())
            {
                break;
            }
        }
    }

    println!("summary key_events={event_count}");
    Ok(())
}

fn open_device(path: Option<&Path>, expected_name: &str) -> Result<(PathBuf, Device)> {
    if let Some(path) = path {
        let device = Device::open(path)
            .wrap_err_with(|| format!("failed to open input device {}", path.display()))?;
        return Ok((path.to_path_buf(), device));
    }

    let mut available = Vec::new();
    for (path, device) in evdev::enumerate() {
        let name = device.name().unwrap_or("unknown");
        if name == expected_name {
            return Ok((path, device));
        }
        available.push(format!("{} ({name})", path.display()));
    }

    let available = if available.is_empty() {
        "none".to_owned()
    } else {
        available.join(", ")
    };
    bail!("input device named {expected_name:?} was not found; available devices: {available}")
}

fn key_action(value: i32) -> &'static str {
    match value {
        0 => "release",
        1 => "press",
        2 => "repeat",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_linux_key_values() {
        assert_eq!(key_action(0), "release");
        assert_eq!(key_action(1), "press");
        assert_eq!(key_action(2), "repeat");
        assert_eq!(key_action(3), "unknown");
    }
}
