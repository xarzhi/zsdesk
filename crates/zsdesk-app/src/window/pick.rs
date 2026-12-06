//! Picker mode: another program's file dialog has been taken off the screen,
//! this window answers it. The paths chosen here are written to a result file
//! the waiting process reads, and that process types them into the hidden
//! dialog and presses its accept button.
use std::path::{Path, PathBuf};

use zsdesk_dialog::proto::Mode;

/// What the picker window answered.
pub enum Answer {
    Picked(Vec<PathBuf>),
    /// Closed without choosing: the dialog should be left as it was.
    Cancelled,
}

pub struct Pick {
    /// Where the answer is written. The waiting process reads and deletes it.
    pub result: PathBuf,
    /// A file (or several), or the folder being browsed: what the program
    /// that asked for a dialog asked for.
    pub mode: Mode,
    /// Several paths may be answered. A single-file dialog takes one, so a
    /// second selection is not silently dropped on the program.
    pub multi: bool,
}

impl Pick {
    /// Whether the answer is a folder.
    pub fn folder(&self) -> bool { matches!(self.mode, Mode::Folder) }

    /// What the accept button says.
    pub fn accept_label(&self) -> &'static str { if self.folder() { "选择" } else { "打开" } }

    pub fn save(&self, paths: &[PathBuf]) -> anyhow::Result<()> {
        self.write(serde_json::json!({"paths": paths.iter().map(|path| path.to_string_lossy().into_owned()).collect::<Vec<_>>()}))
    }

    /// Tells the waiting process to stop waiting; nothing was chosen.
    pub fn cancel(&self) {
        let _ = self.write(serde_json::json!({"paths": []}));
    }

    /// The marker that says this window is on screen.
    ///
    /// Silence means two different things to the program waiting: a window
    /// nobody has answered yet, and a window that never opened. The marker is
    /// what tells them apart, so a picker that failed to start hands the
    /// caller its own dialog back instead of holding it for nothing.
    pub fn ready_path(&self) -> PathBuf { self.result.with_extension("ready") }

    pub fn mark_ready(&self) { let _ = std::fs::write(self.ready_path(), b"1"); }

    fn write(&self, payload: serde_json::Value) -> anyhow::Result<()> {
        std::fs::write(&self.result, serde_json::to_vec(&payload)?)?;
        Ok(())
    }
}

/// Reads and removes an answer written by a picker window.
pub fn take_result(path: &Path) -> Option<Answer> {
    let bytes = std::fs::read(path).ok()?;
    let _ = std::fs::remove_file(path);
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let paths: Vec<PathBuf> = value.get("paths")?.as_array()?
        .iter().filter_map(|path| path.as_str()).map(PathBuf::from).collect();
    Some(if paths.is_empty() { Answer::Cancelled } else { Answer::Picked(paths) })
}
