//! Nachrichten zwischen Hintergrunddienst und Popup-Prozess (JSON-Zeilen über stdin/stdout).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::DeletePolicy;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToUi {
    AskCard { drive: String, files: usize, bytes: u64, suggested_name: String, sample_file: String },
    AskEvent { card: String, files: usize, bytes: u64, suggestions: Vec<String>, timeout_secs: u32 },
    Progress { phase: String, index: usize, count: usize, bytes_done: u64, bytes_total: u64, current: String, dest: String },
    AskDelete { count: usize, bytes: u64, failed: usize, can_remember: bool },
    /// `drive` = Laufwerk der Karte; `auto_eject`: nach der Wartezeit von selbst auswerfen.
    /// Beide fehlen, wenn nach einem Programmtausch noch der alte Dienst läuft.
    Done {
        title: String,
        lines: Vec<String>,
        ok: bool,
        #[serde(default)]
        drive: String,
        #[serde(default)]
        auto_eject: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardChoice {
    /// Karte merken und immer synchronisieren.
    Always,
    /// Nur dieses Mal synchronisieren.
    Once,
    /// Diesmal ignorieren.
    Skip,
    /// Karte merken und immer ignorieren.
    Never,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromUi {
    Card { choice: CardChoice, name: String, delete_policy: DeletePolicy, auto_eject: bool },
    Event { event: Option<String> },
    /// Ereignis aus den Vorschlägen streichen (× im Popup); die Abfrage läuft weiter
    ForgetEvent { event: String },
    Delete { delete: bool, remember: bool },
    Cancel,
}

pub enum Recv {
    Msg(FromUi),
    Timeout,
    Closed,
}

/// Ein laufendes Popup-Fenster (eigener Prozess).
pub struct UiSession {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<FromUi>,
}

impl UiSession {
    pub fn spawn() -> std::io::Result<UiSession> {
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(std::env::current_exe()?);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd
            .args(["--ui", "sync"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stdin = child.stdin.take();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                match serde_json::from_str::<FromUi>(&line) {
                    Ok(msg) => {
                        if tx.send(msg).is_err() {
                            break;
                        }
                    }
                    Err(e) => log::warn!("Ungültige UI-Nachricht {line:?}: {e}"),
                }
            }
        });
        Ok(UiSession { child, stdin, rx })
    }

    /// Sendet eine Nachricht; Fehler (Fenster geschlossen) werden ignoriert.
    pub fn send(&mut self, msg: &ToUi) {
        if let Some(stdin) = &mut self.stdin {
            let line = serde_json::to_string(msg).unwrap();
            if writeln!(stdin, "{line}").and_then(|_| stdin.flush()).is_err() {
                self.stdin = None;
            }
        }
    }

    pub fn recv(&self, timeout: Option<Duration>) -> Recv {
        match timeout {
            Some(t) => match self.rx.recv_timeout(t) {
                Ok(m) => Recv::Msg(m),
                Err(RecvTimeoutError::Timeout) => Recv::Timeout,
                Err(RecvTimeoutError::Disconnected) => Recv::Closed,
            },
            None => match self.rx.recv() {
                Ok(m) => Recv::Msg(m),
                Err(_) => Recv::Closed,
            },
        }
    }

    pub fn try_recv(&self) -> Option<FromUi> {
        self.rx.try_recv().ok()
    }

    pub fn is_open(&mut self) -> bool {
        self.stdin.is_some() && matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for UiSession {
    fn drop(&mut self) {
        // stdin schließen -> Fenster beendet sich nach der Abschlussanzeige selbst
        self.stdin = None;
        let _ = self.child.try_wait();
    }
}
