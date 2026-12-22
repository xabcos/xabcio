use pingora::proxy::Session;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    sync::{
        LazyLock,
        mpsc::{self, SyncSender},
    },
    time::Instant,
};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    rename_all = "lowercase",
    expecting = "off, errors, all, true or false"
)]
pub enum Mode {
    Off,
    Errors,
    All,
    #[serde(untagged)]
    Legacy(bool),
}

impl Default for Mode {
    fn default() -> Self {
        // Preserve the boolean in /api/state for pre-0.2.6 configurations.
        Self::Legacy(false)
    }
}

pub struct Entry {
    all: bool,
    start: Instant,
}

impl Mode {
    fn enabled(self) -> bool {
        !matches!(self, Self::Off | Self::Legacy(false))
    }

    // Start the writer before serving a new configuration, never on a request worker.
    pub fn prepare(self) {
        if self.enabled() {
            LazyLock::force(&WRITER);
        }
    }

    pub fn begin(self) -> Option<Entry> {
        self.enabled().then(|| Entry {
            all: self != Self::Errors,
            start: Instant::now(),
        })
    }
}

impl Entry {
    pub fn finish(&self, name: &str, session: &Session, code: u16, abnormal: bool) {
        if !self.all && !abnormal {
            return;
        }
        // Never write URLs, credentials or forwarded headers.
        let _ = WRITER.try_send(format!(
            "{name} {} {code} {}B {}ms",
            session.req_header().method,
            session.body_bytes_sent(),
            self.start.elapsed().as_millis()
        ));
    }
}

// One bounded writer for stdout, shared across configuration generations.
static WRITER: LazyLock<SyncSender<String>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::sync_channel::<String>(4096);
    std::thread::spawn(move || {
        let mut out = io::stdout().lock();
        for line in rx {
            if writeln!(out, "{line}").is_err() {
                break;
            }
        }
    });
    tx
});
