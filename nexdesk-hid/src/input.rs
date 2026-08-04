use std::{
    fs::{self, File},
    io::{self, Read, Write},
    num::NonZeroU32,
    path::{Path, PathBuf},
};

use color_eyre::eyre::{bail, Result, WrapErr};
use evdev::Device;

use crate::hid::{HidReport, SLICEMK_REPORT_DESCRIPTOR};

pub const DEFAULT_HID_NAME: &str = "SliceMK ErgoDox";

pub struct MonitorOptions {
    pub device: Option<PathBuf>,
    pub name: String,
    pub events: Option<NonZeroU32>,
    pub hid_reports: bool,
}

#[derive(Clone)]
pub struct CaptureOptions {
    pub device: Option<PathBuf>,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HidrawIdentity {
    name: String,
    physical_path: String,
    unique_name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HidrawCandidate {
    path: PathBuf,
    sysfs_path: PathBuf,
    identity: HidrawIdentity,
}

pub fn monitor(options: MonitorOptions) -> Result<()> {
    let (candidate, mut device) = open_hidraw(options.device.as_deref(), &options.name)?;
    println!(
        "input device={} name={:?} mode=non-grabbing",
        candidate.path.display(),
        candidate.identity.name
    );
    io::stdout().flush()?;

    let mut report_count = 0_u32;
    let mut buffer = [0_u8; 64];
    while options
        .events
        .is_none_or(|maximum| report_count < maximum.get())
    {
        let (report, length) = read_report(&mut device, &candidate.path, &mut buffer)?;
        println!(
            "report id={} kind={} bytes={length}",
            report.report_id(),
            report_kind(report)
        );
        if options.hid_reports {
            println!("hid source_report={:02x?}", &buffer[..length]);
        }
        io::stdout().flush()?;
        report_count += 1;
    }

    println!("summary hid_reports={report_count}");
    Ok(())
}

pub fn capture(
    options: CaptureOptions,
    mut handle_ready: impl FnMut() -> Result<()>,
    mut handle_report: impl FnMut(HidReport) -> Result<()>,
) -> Result<()> {
    let (candidate, mut device) = open_hidraw(options.device.as_deref(), &options.name)?;
    let grabbed_devices = grab_matching_event_devices(&candidate.identity)?;
    let grabbed = grabbed_devices
        .iter()
        .map(|(path, device)| {
            format!(
                "{} ({:?})",
                path.display(),
                device.name().unwrap_or("unknown")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    println!(
        "input device={} name={:?} mode=raw-proxy grabbed=[{}]",
        candidate.path.display(),
        candidate.identity.name,
        grabbed
    );
    io::stdout().flush()?;
    handle_ready()?;

    let mut buffer = [0_u8; 64];
    loop {
        let (report, _) = read_report(&mut device, &candidate.path, &mut buffer)?;
        handle_report(report)?;
    }
}

fn open_hidraw(path: Option<&Path>, expected_name: &str) -> Result<(HidrawCandidate, File)> {
    let candidate = match path {
        Some(path) => candidate_for_path(path)?,
        None => discover_hidraw(expected_name)?,
    };
    let descriptor = fs::read(candidate.sysfs_path.join("device/report_descriptor"))
        .wrap_err_with(|| {
            format!(
                "failed to read HID descriptor for {}",
                candidate.path.display()
            )
        })?;
    if descriptor != SLICEMK_REPORT_DESCRIPTOR {
        bail!(
            "HID descriptor for {} does not match the mirrored SliceMK descriptor (actual_bytes={}, expected_bytes={})",
            candidate.path.display(),
            descriptor.len(),
            SLICEMK_REPORT_DESCRIPTOR.len()
        );
    }
    let device = File::open(&candidate.path)
        .wrap_err_with(|| format!("failed to open raw HID device {}", candidate.path.display()))?;
    Ok((candidate, device))
}

fn discover_hidraw(expected_name: &str) -> Result<HidrawCandidate> {
    let mut candidates = fs::read_dir("/sys/class/hidraw")
        .wrap_err("failed to enumerate raw HID devices")?
        .map(|entry| {
            let entry = entry.wrap_err("failed to read a raw HID sysfs entry")?;
            candidate_for_sysfs_path(&entry.path())
        })
        .collect::<Result<Vec<_>>>()?;
    candidates.sort_by(|left, right| left.path.cmp(&right.path));

    if let Some(candidate) = candidates
        .iter()
        .find(|candidate| candidate.identity.name == expected_name)
    {
        return Ok(candidate.clone());
    }

    let available = if candidates.is_empty() {
        "none".to_owned()
    } else {
        candidates
            .iter()
            .map(|candidate| {
                format!(
                    "{} ({:?})",
                    candidate.path.display(),
                    candidate.identity.name
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    bail!("raw HID device named {expected_name:?} was not found; available devices: {available}")
}

fn candidate_for_path(path: &Path) -> Result<HidrawCandidate> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| color_eyre::eyre::eyre!("invalid raw HID device path {}", path.display()))?;
    let sysfs_path = Path::new("/sys/class/hidraw").join(name);
    if !sysfs_path.exists() {
        bail!(
            "{} is not backed by /sys/class/hidraw/{name}",
            path.display()
        );
    }
    let mut candidate = candidate_for_sysfs_path(&sysfs_path)?;
    candidate.path = path.to_owned();
    Ok(candidate)
}

fn candidate_for_sysfs_path(sysfs_path: &Path) -> Result<HidrawCandidate> {
    let name = sysfs_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            color_eyre::eyre::eyre!("invalid raw HID sysfs path {}", sysfs_path.display())
        })?;
    let uevent = fs::read_to_string(sysfs_path.join("device/uevent")).wrap_err_with(|| {
        format!(
            "failed to read raw HID identity from {}",
            sysfs_path.display()
        )
    })?;
    Ok(HidrawCandidate {
        path: Path::new("/dev").join(name),
        sysfs_path: sysfs_path.to_owned(),
        identity: parse_hid_uevent(&uevent)?,
    })
}

fn parse_hid_uevent(uevent: &str) -> Result<HidrawIdentity> {
    let property = |key: &str| {
        uevent
            .lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(candidate, value)| (candidate == key).then(|| value.to_owned()))
    };
    Ok(HidrawIdentity {
        name: property("HID_NAME")
            .ok_or_else(|| color_eyre::eyre::eyre!("raw HID identity is missing HID_NAME"))?,
        physical_path: property("HID_PHYS")
            .ok_or_else(|| color_eyre::eyre::eyre!("raw HID identity is missing HID_PHYS"))?,
        unique_name: property("HID_UNIQ")
            .ok_or_else(|| color_eyre::eyre::eyre!("raw HID identity is missing HID_UNIQ"))?,
    })
}

fn grab_matching_event_devices(identity: &HidrawIdentity) -> Result<Vec<(PathBuf, Device)>> {
    let mut grabbed = Vec::new();
    for (path, mut device) in evdev::enumerate() {
        if device.physical_path() != Some(identity.physical_path.as_str())
            || device.unique_name() != Some(identity.unique_name.as_str())
        {
            continue;
        }
        device
            .grab()
            .wrap_err_with(|| format!("failed to grab input device {}", path.display()))?;
        grabbed.push((path, device));
    }
    if grabbed.is_empty() {
        bail!(
            "no input event devices belong to raw HID source {:?} ({})",
            identity.name,
            identity.unique_name
        );
    }
    Ok(grabbed)
}

fn read_report(
    device: &mut File,
    path: &Path,
    buffer: &mut [u8; 64],
) -> Result<(HidReport, usize)> {
    let length = device
        .read(buffer)
        .wrap_err_with(|| format!("failed to read raw HID reports from {}", path.display()))?;
    if length == 0 {
        bail!("raw HID device {} closed", path.display());
    }
    let report = HidReport::from_source_packet(&buffer[..length]).wrap_err_with(|| {
        format!(
            "invalid raw HID report from {} (bytes={length})",
            path.display()
        )
    })?;
    Ok((report, length))
}

fn report_kind(report: HidReport) -> &'static str {
    match report {
        HidReport::Keyboard(_) => "keyboard",
        HidReport::Consumer(_) => "consumer",
        HidReport::Mouse(_) => "mouse",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_slicemk_hid_identity() {
        let identity = parse_hid_uevent(
            "DRIVER=hid-generic\nHID_NAME=SliceMK ErgoDox\nHID_PHYS=88:a2:9e:5e:6d:88\nHID_UNIQ=cb:2c:0c:c4:dd:35\n",
        )
        .unwrap();
        assert_eq!(
            identity,
            HidrawIdentity {
                name: DEFAULT_HID_NAME.to_owned(),
                physical_path: "88:a2:9e:5e:6d:88".to_owned(),
                unique_name: "cb:2c:0c:c4:dd:35".to_owned(),
            }
        );
    }

    #[test]
    fn rejects_incomplete_hid_identity() {
        assert!(parse_hid_uevent("HID_NAME=SliceMK ErgoDox\n").is_err());
    }

    #[test]
    fn labels_native_report_kinds() {
        assert_eq!(report_kind(HidReport::neutral_keyboard()), "keyboard");
        assert_eq!(report_kind(HidReport::neutral_consumer()), "consumer");
        assert_eq!(report_kind(HidReport::neutral_mouse()), "mouse");
    }
}
