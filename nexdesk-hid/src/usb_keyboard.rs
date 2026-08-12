use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::mpsc::{self, RecvTimeoutError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use color_eyre::eyre::{eyre, Result, WrapErr};
use evdev::{AttributeSetRef, BusType, Device, InputEventKind, Key};

use crate::{
    hid::HidReport,
    keyboard::{supports_linux_key, EvdevKeyboardState},
};

const DISCOVERY_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct UsbKeyboardId {
    path: PathBuf,
    generation: u64,
}

impl UsbKeyboardId {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Debug)]
pub enum UsbKeyboardEvent {
    Connected {
        id: UsbKeyboardId,
        name: String,
    },
    Report {
        id: UsbKeyboardId,
        report: HidReport,
    },
    Disconnected {
        id: UsbKeyboardId,
        name: String,
        error: String,
    },
}

struct Worker {
    id: UsbKeyboardId,
    name: String,
    handle: JoinHandle<()>,
}

/// Watches Linux evdev for USB keyboard interfaces and captures each interface
/// exclusively. This function runs until the event consumer stops.
pub fn capture_hotplugged(
    mut handle_event: impl FnMut(UsbKeyboardEvent) -> Result<()>,
) -> Result<()> {
    let (worker_tx, worker_rx) = mpsc::channel();
    let mut workers = BTreeMap::<PathBuf, Worker>::new();
    let mut next_generation = 1_u64;
    let mut next_discovery = Instant::now();

    loop {
        if Instant::now() >= next_discovery {
            for path in workers
                .iter()
                .filter(|(_, worker)| worker.handle.is_finished())
                .map(|(path, _)| path.clone())
                .collect::<Vec<_>>()
            {
                let worker = workers
                    .remove(&path)
                    .expect("finished USB keyboard worker must remain registered");
                if worker.handle.join().is_err() {
                    handle_event(UsbKeyboardEvent::Disconnected {
                        id: worker.id,
                        name: worker.name,
                        error: "USB keyboard capture worker panicked".to_owned(),
                    })?;
                }
            }

            for (path, device) in discover_usb_keyboards() {
                if workers.contains_key(&path) {
                    continue;
                }
                let id = UsbKeyboardId {
                    path: path.clone(),
                    generation: next_generation,
                };
                next_generation = next_generation
                    .checked_add(1)
                    .ok_or_else(|| eyre!("USB keyboard generation counter overflowed"))?;
                let name = device.name().unwrap_or("unknown").to_owned();
                let device_tx = worker_tx.clone();
                match thread::Builder::new()
                    .name(format!("usb-keyboard-{}", id.generation))
                    .spawn({
                        let id = id.clone();
                        let name = name.clone();
                        move || run_device(id, name, device, device_tx)
                    }) {
                    Ok(handle) => {
                        workers.insert(path, Worker { id, name, handle });
                    }
                    Err(error) => {
                        handle_event(UsbKeyboardEvent::Disconnected {
                            id,
                            name,
                            error: format!("failed to start USB keyboard capture worker: {error}"),
                        })?;
                    }
                }
            }
            next_discovery = Instant::now() + DISCOVERY_INTERVAL;
        }

        let timeout = next_discovery.saturating_duration_since(Instant::now());
        match worker_rx.recv_timeout(timeout) {
            Ok(event) => handle_event(event)?,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(eyre!("all USB keyboard capture event senders stopped"));
            }
        }
    }
}

fn discover_usb_keyboards() -> Vec<(PathBuf, Device)> {
    evdev::enumerate()
        .filter(|(_, device)| is_supported_usb_keyboard(device))
        .collect()
}

fn is_supported_usb_keyboard(device: &Device) -> bool {
    has_forwardable_keys(device.input_id().bus_type(), device.supported_keys())
}

fn has_forwardable_keys(bus_type: BusType, keys: Option<&AttributeSetRef<Key>>) -> bool {
    bus_type == BusType::BUS_USB
        && keys.is_some_and(|keys| keys.iter().any(|key| supports_linux_key(key.code())))
}

fn run_device(
    id: UsbKeyboardId,
    name: String,
    mut device: Device,
    events: mpsc::Sender<UsbKeyboardEvent>,
) {
    let result = capture_device(&id, &name, &mut device, &events);
    let error = result
        .map(|()| "USB keyboard capture stopped unexpectedly".to_owned())
        .unwrap_or_else(|error| format!("{error:#}"));
    let _ = events.send(UsbKeyboardEvent::Disconnected { id, name, error });
}

fn capture_device(
    id: &UsbKeyboardId,
    name: &str,
    device: &mut Device,
    events: &mpsc::Sender<UsbKeyboardEvent>,
) -> Result<()> {
    device
        .grab()
        .wrap_err_with(|| format!("failed to grab USB keyboard {}", id.path.display()))?;
    events
        .send(UsbKeyboardEvent::Connected {
            id: id.clone(),
            name: name.to_owned(),
        })
        .map_err(|_| eyre!("keyboard router stopped"))?;

    let mut state = EvdevKeyboardState::default();
    loop {
        for event in device
            .fetch_events()
            .wrap_err_with(|| format!("failed to read USB keyboard {}", id.path.display()))?
        {
            if !matches!(event.kind(), InputEventKind::Key(_)) {
                continue;
            }
            if let Some(report) = state.apply_linux_key(event.code(), event.value()) {
                events
                    .send(UsbKeyboardEvent::Report {
                        id: id.clone(),
                        report,
                    })
                    .map_err(|_| eyre!("keyboard router stopped"))?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use evdev::AttributeSet;

    use super::*;

    #[test]
    fn discovers_only_usb_interfaces_with_forwardable_keys() {
        let keyboard = [Key::KEY_A, Key::KEY_LEFTMETA]
            .into_iter()
            .collect::<AttributeSet<_>>();
        let media = [Key::KEY_VOLUMEUP].into_iter().collect::<AttributeSet<_>>();
        let mouse = [Key::BTN_LEFT].into_iter().collect::<AttributeSet<_>>();

        assert!(has_forwardable_keys(BusType::BUS_USB, Some(&keyboard)));
        assert!(has_forwardable_keys(BusType::BUS_USB, Some(&media)));
        assert!(!has_forwardable_keys(
            BusType::BUS_BLUETOOTH,
            Some(&keyboard)
        ));
        assert!(!has_forwardable_keys(BusType::BUS_USB, Some(&mouse)));
        assert!(!has_forwardable_keys(BusType::BUS_USB, None));
    }

    #[test]
    fn generations_distinguish_reused_event_paths() {
        let path = PathBuf::from("/dev/input/event4");
        let first = UsbKeyboardId {
            path: path.clone(),
            generation: 1,
        };
        let second = UsbKeyboardId {
            path,
            generation: 2,
        };
        assert_ne!(first, second);
        assert_eq!(first.path(), Path::new("/dev/input/event4"));
    }
}
