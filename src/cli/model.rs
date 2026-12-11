use std::{fmt::Display, path::PathBuf, sync::Arc};

use tempfile::TempDir;

#[derive(Debug)]
pub enum Platform {
    Android,
    #[allow(non_camel_case_types)]
    iOS,
}

impl Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Platform::Android => f.write_str("Android"),
            Platform::iOS => f.write_str("iOS"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileReference {
    pub url: String,
    pub md5: String,
}

#[derive(Debug, Clone)]
pub struct LocalFileReference {
    pub path: PathBuf,
    pub md5: String,
    /// The private directory `path` is in when the CLI made the file, removed with the last
    /// reference to it: it has to outlive the upload.
    pub staging: Option<Arc<TempDir>>,
}

/// A file to upload: one given on the command line, or one the CLI made, such as the zip of an
/// `.app` folder, in a private directory removed when `staging` drops.
#[derive(Debug)]
pub struct Artifact {
    pub path: PathBuf,
    pub staging: Option<TempDir>,
}

impl From<PathBuf> for Artifact {
    fn from(path: PathBuf) -> Self {
        Artifact {
            path,
            staging: None,
        }
    }
}

/// Which test recordings a run keeps.
#[derive(Debug, clap::ValueEnum, Clone, Copy, PartialEq, Eq)]
pub enum ScreenRecording {
    /// The recordings of failed tests.
    #[clap(name = "on-failure")]
    OnFailure,
    /// Every test's recording.
    #[clap(name = "always")]
    Always,
    /// No recording: no recorder runs during the tests.
    #[clap(name = "never")]
    Never,
}

impl ScreenRecording {
    /// The value the API takes.
    pub fn api_value(self) -> &'static str {
        match self {
            ScreenRecording::OnFailure => "on_failure",
            ScreenRecording::Always => "always",
            ScreenRecording::Never => "never",
        }
    }
}

#[derive(Debug, clap::ValueEnum, Clone, PartialEq, Eq)]
pub enum BatchIsolation {
    #[clap(name = "default")]
    Default,
    #[clap(name = "uninstall_app")]
    UninstallApp,
}
