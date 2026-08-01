use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const DEFAULT_LOG_DIRECTORY: &str = "/var/lib/nexdesk-hid";
const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
const ARCHIVE_COUNT: usize = 3;

static EVENT_LOG: OnceLock<Mutex<EventLog>> = OnceLock::new();

pub fn init(component: &str) {
    let directory = env::var_os("NEXDESK_EVENT_LOG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_LOG_DIRECTORY));
    let path = directory.join(format!("{component}-events.log"));
    match EventLog::open(&path, MAX_LOG_BYTES, ARCHIVE_COUNT) {
        Ok(log) => {
            if EVENT_LOG.set(Mutex::new(log)).is_err() {
                eprintln!(
                    "diagnostics component={component} persistent_log={} state=already-initialized",
                    path.display()
                );
                return;
            }
            event(format!(
                "diagnostics component={component} persistent_log={} state=active",
                path.display()
            ));
        }
        Err(error) => eprintln!(
            "diagnostics component={component} persistent_log={} state=unavailable error={error:?}",
            path.display()
        ),
    }
}

pub fn event(message: impl AsRef<str>) {
    record(message.as_ref(), false);
}

pub fn error(message: impl AsRef<str>) {
    record(message.as_ref(), true);
}

fn record(message: &str, stderr: bool) {
    if stderr {
        eprintln!("{message}");
    } else {
        println!("{message}");
    }

    let Some(log) = EVENT_LOG.get() else {
        return;
    };
    let mut log = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Err(error) = log.write(message) {
        eprintln!(
            "diagnostics persistent_log={} state=write-failed error={error:?}",
            log.path.display()
        );
    }
}

struct EventLog {
    path: PathBuf,
    file: File,
    max_bytes: u64,
    archives: usize,
    written_bytes: u64,
}

impl EventLog {
    fn open(path: &Path, max_bytes: u64, archives: usize) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::metadata(path).is_ok_and(|metadata| metadata.len() >= max_bytes) {
            rotate(path, archives)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let written_bytes = file.metadata()?.len();
        Ok(Self {
            path: path.to_owned(),
            file,
            max_bytes,
            archives,
            written_bytes,
        })
    }

    fn write(&mut self, message: &str) -> io::Result<()> {
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let record = format!("timestamp_unix_ms={timestamp_ms} {message}\n");
        let record_bytes = record.len() as u64;
        if self.written_bytes > 0 && self.written_bytes + record_bytes > self.max_bytes {
            self.file.flush()?;
            rotate(&self.path, self.archives)?;
            self.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.written_bytes = 0;
        }
        self.file.write_all(record.as_bytes())?;
        self.file.flush()?;
        self.written_bytes += record_bytes;
        Ok(())
    }
}

fn rotate(path: &Path, archives: usize) -> io::Result<()> {
    if archives == 0 {
        return fs::remove_file(path).or_else(ignore_not_found);
    }
    let oldest = archive_path(path, archives);
    fs::remove_file(oldest).or_else(ignore_not_found)?;
    for index in (1..archives).rev() {
        let source = archive_path(path, index);
        let destination = archive_path(path, index + 1);
        fs::rename(source, destination).or_else(ignore_not_found)?;
    }
    fs::rename(path, archive_path(path, 1)).or_else(ignore_not_found)
}

fn archive_path(path: &Path, index: usize) -> PathBuf {
    PathBuf::from(format!("{}.{index}", path.display()))
}

fn ignore_not_found(error: io::Error) -> io::Result<()> {
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_directory(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nexdesk-diagnostics-{name}-{}", std::process::id()))
    }

    #[test]
    fn event_log_writes_timestamped_records() {
        let directory = test_directory("write");
        let path = directory.join("events.log");
        let _ = fs::remove_dir_all(&directory);
        let mut log = EventLog::open(&path, 1024, 2).unwrap();

        log.write("bluetooth-link state=disconnected reason=timeout")
            .unwrap();

        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.starts_with("timestamp_unix_ms="));
        assert!(contents.contains("bluetooth-link state=disconnected reason=timeout"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn event_log_rotates_full_files_at_startup() {
        let directory = test_directory("rotation");
        let path = directory.join("events.log");
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        fs::write(&path, "old-active").unwrap();
        fs::write(archive_path(&path, 1), "old-one").unwrap();
        fs::write(archive_path(&path, 2), "old-two").unwrap();

        let mut log = EventLog::open(&path, 1, 2).unwrap();
        log.write("new-active").unwrap();

        assert!(fs::read_to_string(&path).unwrap().contains("new-active"));
        assert_eq!(
            fs::read_to_string(archive_path(&path, 1)).unwrap(),
            "old-active"
        );
        assert_eq!(
            fs::read_to_string(archive_path(&path, 2)).unwrap(),
            "old-one"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn event_log_rotates_while_the_process_is_running() {
        let directory = test_directory("runtime-rotation");
        let path = directory.join("events.log");
        let _ = fs::remove_dir_all(&directory);
        let mut log = EventLog::open(&path, 100, 2).unwrap();

        log.write(&"first".repeat(20)).unwrap();
        log.write("second-active").unwrap();

        assert!(fs::read_to_string(&path).unwrap().contains("second-active"));
        assert!(fs::read_to_string(archive_path(&path, 1))
            .unwrap()
            .contains("firstfirst"));
        fs::remove_dir_all(directory).unwrap();
    }
}
