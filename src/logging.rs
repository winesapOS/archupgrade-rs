use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

use crate::cli::ProgressFormat;
use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressEventKind {
    PhaseStart,
    StepProgress,
    PhaseDone,
    Warning,
    Error,
    Complete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProgressEvent {
    pub event: ProgressEventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    pub message: String,
}

impl ProgressEvent {
    #[must_use]
    pub fn new(event: ProgressEventKind, message: impl Into<String>) -> Self {
        Self {
            event,
            phase: None,
            current: None,
            total: None,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn with_phase(mut self, phase: impl Into<String>) -> Self {
        self.phase = Some(phase.into());
        self
    }

    #[must_use]
    pub const fn with_counts(mut self, current: usize, total: usize) -> Self {
        self.current = Some(current);
        self.total = Some(total);
        self
    }
}

pub struct ProgressReporter<W: Write> {
    format: ProgressFormat,
    writer: W,
}

impl<W: Write> ProgressReporter<W> {
    #[must_use]
    pub const fn new(format: ProgressFormat, writer: W) -> Self {
        Self { format, writer }
    }

    pub fn emit(&mut self, event: &ProgressEvent) -> io::Result<()> {
        match self.format {
            ProgressFormat::Quiet => Ok(()),
            ProgressFormat::Json => {
                serde_json::to_writer(&mut self.writer, event).map_err(|err| io::Error::other(err.to_string()))?;
                writeln!(self.writer)
            }
            ProgressFormat::Human => match (&event.phase, event.current, event.total) {
                (Some(phase), Some(cur), Some(tot)) => {
                    writeln!(self.writer, "[{cur}/{tot}] ({phase}) {}", event.message)
                }
                (None, Some(cur), Some(tot)) => {
                    writeln!(self.writer, "[{cur}/{tot}] {}", event.message)
                }
                (Some(phase), _, _) => {
                    writeln!(self.writer, "({phase}) {}", event.message)
                }
                _ => writeln!(self.writer, "{}", event.message),
            },
        }
    }
}

#[derive(Clone)]
struct TeeMakeWriter {
    file: Option<Arc<Mutex<File>>>,
}

struct TeeWriter {
    file: Option<Arc<Mutex<File>>>,
}

impl<'a> MakeWriter<'a> for TeeMakeWriter {
    type Writer = TeeWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeWriter {
            file: self.file.clone(),
        }
    }
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut stderr = io::stderr();
        if let Some(file) = &self.file {
            if let Ok(mut guard) = file.lock() {
                write_tee(buf, &mut stderr, Some(&mut *guard))?;
                return Ok(buf.len());
            }
        }
        write_tee::<_, io::Sink>(buf, &mut stderr, None)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut stderr = io::stderr();
        if let Some(file) = &self.file {
            if let Ok(mut guard) = file.lock() {
                return flush_tee(&mut stderr, Some(&mut *guard));
            }
        }
        flush_tee::<_, io::Sink>(&mut stderr, None)
    }
}

fn write_tee<E: Write, F: Write>(buf: &[u8], stderr: &mut E, file: Option<&mut F>) -> io::Result<()> {
    if let Some(f) = file {
        f.write_all(buf)?;
    }
    match stderr.write_all(buf) {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

fn flush_tee<E: Write, F: Write>(stderr: &mut E, file: Option<&mut F>) -> io::Result<()> {
    if let Some(f) = file {
        f.flush()?;
    }
    match stderr.flush() {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

pub fn init_logging(log_file: Option<&Path>) -> Result<(), AppError> {
    let file_handle = match log_file {
        Some(path) => {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).map_err(|err| AppError::io(parent, err))?;
                }
            }
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|err| AppError::io(path, err))?;
            Some(Arc::new(Mutex::new(file)))
        }
        None => None,
    };

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let writer = TeeMakeWriter { file: file_handle };

    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(writer)
        .with_ansi(false)
        .try_init()
        .map_err(|err| AppError::Logging(err.to_string()))
}

#[must_use]
pub fn utc_timestamp_compact() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format_utc_compact(secs)
}

#[must_use]
pub fn format_utc_compact(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_unix_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}{minute:02}{second:02}Z")
}

// Howard Hinnant's civil_from_days algorithm for proleptic Gregorian calendar.
const fn civil_from_unix_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_json_progress_event() {
        let mut out = Vec::new();
        let mut reporter = ProgressReporter::new(ProgressFormat::Json, &mut out);
        let event = ProgressEvent::new(ProgressEventKind::PhaseStart, "Upgrading keyrings")
            .with_phase("keyrings")
            .with_counts(1, 4);

        reporter.emit(&event).expect("json emit should succeed");
        let text = String::from_utf8(out).expect("utf8 output");
        let parsed: serde_json::Value = serde_json::from_str(text.trim()).expect("valid json");

        assert_eq!(parsed["event"], "phase_start");
        assert_eq!(parsed["phase"], "keyrings");
        assert_eq!(parsed["current"], 1);
        assert_eq!(parsed["total"], 4);
        assert_eq!(parsed["message"], "Upgrading keyrings");
    }

    #[test]
    fn emits_human_and_quiet_progress_formats() {
        let event = ProgressEvent::new(ProgressEventKind::StepProgress, "Installing packages")
            .with_phase("core")
            .with_counts(2, 5);

        let mut human_out = Vec::new();
        ProgressReporter::new(ProgressFormat::Human, &mut human_out)
            .emit(&event)
            .expect("human emit should succeed");
        assert_eq!(
            String::from_utf8(human_out).expect("utf8"),
            "[2/5] (core) Installing packages\n"
        );

        let mut quiet_out = Vec::new();
        ProgressReporter::new(ProgressFormat::Quiet, &mut quiet_out)
            .emit(&event)
            .expect("quiet emit should succeed");
        assert!(quiet_out.is_empty());
    }

    #[test]
    fn formats_utc_timestamps_accurately() {
        assert_eq!(format_utc_compact(0), "1970-01-01T000000Z");
        assert_eq!(format_utc_compact(1_704_067_200), "2024-01-01T000000Z");
        assert_eq!(format_utc_compact(1_709_164_800), "2024-02-29T000000Z");
    }

    #[test]
    fn tee_writer_persists_log_file_when_stderr_breaks() {
        struct BrokenPipeWriter;

        impl Write for BrokenPipeWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
            }
        }

        let mut stderr = BrokenPipeWriter;
        let mut log_buf = Vec::new();
        write_tee(b"phase failed\n", &mut stderr, Some(&mut log_buf)).expect("broken pipe ignored");
        flush_tee(&mut stderr, Some(&mut log_buf)).expect("broken pipe flush ignored");
        assert_eq!(log_buf, b"phase failed\n");
    }
}
