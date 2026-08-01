use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

use crate::diagnostics;

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_session_id() -> u64 {
    NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelExit {
    cause: &'static str,
    error: Option<String>,
    abnormal: bool,
}

impl ChannelExit {
    pub fn normal(cause: &'static str) -> Self {
        Self {
            cause,
            error: None,
            abnormal: false,
        }
    }

    pub fn error(cause: &'static str, error: impl std::fmt::Display) -> Self {
        Self {
            cause,
            error: Some(error.to_string()),
            abnormal: true,
        }
    }

    pub fn cause(&self) -> &'static str {
        self.cause
    }

    fn error_field(&self) -> String {
        self.error
            .as_ref()
            .map(|error| format!(" error={error:?}"))
            .unwrap_or_default()
    }
}

pub struct ChannelLifecycle {
    component: &'static str,
    peer: String,
    session_id: u64,
    channel: &'static str,
    direction: &'static str,
    started: Instant,
    received_packets: u64,
    received_bytes: u64,
    sent_packets: u64,
    sent_bytes: u64,
    finished: bool,
}

impl ChannelLifecycle {
    pub fn new(
        component: &'static str,
        peer: impl Into<String>,
        session_id: u64,
        channel: &'static str,
        direction: &'static str,
    ) -> Self {
        Self {
            component,
            peer: peer.into(),
            session_id,
            channel,
            direction,
            started: Instant::now(),
            received_packets: 0,
            received_bytes: 0,
            sent_packets: 0,
            sent_bytes: 0,
            finished: false,
        }
    }

    pub fn received(&mut self, bytes: usize) {
        self.received_packets += 1;
        self.received_bytes = self.received_bytes.saturating_add(bytes as u64);
    }

    pub fn sent(&mut self, bytes: usize) {
        self.sent_packets += 1;
        self.sent_bytes = self.sent_bytes.saturating_add(bytes as u64);
    }

    pub fn finish(mut self, exit: ChannelExit) -> ChannelExit {
        self.log(&exit);
        self.finished = true;
        exit
    }

    fn log(&self, exit: &ChannelExit) {
        let message = format!(
            "{} peer={} session={} channel={} direction={} state=disconnected cause={} duration_ms={} received_packets={} received_bytes={} sent_packets={} sent_bytes={}{}",
            self.component,
            self.peer,
            self.session_id,
            self.channel,
            self.direction,
            exit.cause,
            self.started.elapsed().as_millis(),
            self.received_packets,
            self.received_bytes,
            self.sent_packets,
            self.sent_bytes,
            exit.error_field()
        );
        if exit.abnormal {
            diagnostics::error(message);
        } else {
            diagnostics::event(message);
        }
    }
}

impl Drop for ChannelLifecycle {
    fn drop(&mut self) {
        if !self.finished {
            self.log(&ChannelExit::normal("task-cancelled"));
        }
    }
}

pub fn log_paired_disconnect(
    component: &'static str,
    peer: &str,
    session_id: u64,
    direction: &'static str,
    started: Instant,
    trigger_channel: &'static str,
    exit: &ChannelExit,
) {
    let message = format!(
        "{component} peer={peer} session={session_id} channels=control,interrupt direction={direction} state=disconnected cause=paired-channel-ended trigger_channel={trigger_channel} trigger_cause={} duration_ms={}{}",
        exit.cause(),
        started.elapsed().as_millis(),
        exit.error_field()
    );
    if exit.abnormal {
        diagnostics::error(message);
    } else {
        diagnostics::event(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_exit_preserves_machine_readable_cause_and_error() {
        let exit = ChannelExit::error("receive-error", "Connection reset by peer");
        assert_eq!(exit.cause(), "receive-error");
        assert_eq!(exit.error_field(), " error=\"Connection reset by peer\"");
    }

    #[test]
    fn session_ids_are_monotonic() {
        let first = next_session_id();
        let second = next_session_id();
        assert!(second > first);
    }
}
