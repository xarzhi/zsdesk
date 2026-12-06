//! What the loaded module asks ZSDesk, and what ZSDesk answers.
//!
//! The module lives inside the program that asked for a dialog, where a panic
//! ends that program: everything here parses, nothing unwraps.

use serde::{Deserialize, Serialize};

/// Which of the dialog's three shapes the app asked for.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// A file, or several.
    #[default]
    File,
    /// A folder (`FOS_PICKFOLDERS`).
    Folder,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Folder => "folder",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "folder" => Some(Self::Folder),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// One entry of the app's "file type" list: `"Text files"` and `"*.txt;*.md"`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Filter {
    pub name: String,
    pub spec: String,
}

/// The request the module writes for the window.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Request {
    pub mode: Mode,
    /// Several files may be picked (open only).
    pub multi: bool,
    /// The caption the app set, when it set one.
    pub title: String,
    /// The folder to start in: the app's choice, else its default.
    pub start: Option<String>,
    /// The app's file name box, as a hint to the window's selection.
    pub file_name: String,
    pub filters: Vec<Filter>,
    /// The app's window, so the picker can stay next to it.
    #[serde(default)]
    pub owner: i64,
    /// The calling program's name, for the window title.
    pub app: String,
}

impl Request {
    /// True when the window should keep more than one path.
    pub fn takes_several(&self) -> bool { self.multi }
}

/// What the window answered. `paths` empty means the user cancelled.
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Answer {
    #[serde(default)]
    pub paths: Vec<String>,
}

impl Answer {
    pub fn picked(&self) -> bool { !self.paths.is_empty() }
}
