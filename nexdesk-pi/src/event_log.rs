use std::{fs::OpenOptions, io::Write};

const EVENT_LOG_PATH: &str = "/var/log/nexdesk-events.log";

pub fn focus(label: &str) {
    append(&focus_line(label));
}

fn focus_line(label: &str) -> String {
    format!("focus: {label}\n")
}

fn append(line: &str) {
    let result = OpenOptions::new()
        .create(true)
        .append(true)
        .open(EVENT_LOG_PATH)
        .and_then(|mut file| file.write_all(line.as_bytes()));
    if let Err(error) = result {
        eprintln!("event-log path={EVENT_LOG_PATH} error={error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_event_format_is_concise() {
        assert_eq!(focus_line("left"), "focus: left\n");
    }
}
