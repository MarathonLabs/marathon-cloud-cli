use std::{io::Write, path::PathBuf};

use console::Style;
use reqwest::{Error as ReqwestError, StatusCode};
use thiserror::Error;
use tokio::{io, task::JoinError};
use url::ParseError;

use crate::secrets::redact;

#[derive(Error, Debug)]
pub enum ApiError {
    #[error("Invalid parameters for url")]
    InvalidParameters { error: ParseError },
    #[error("Failed to parse API response\nerror = {error}")]
    DeserializationFailure { error: reqwest::Error },
    #[error("API request failed\nerror = {error}")]
    RequestFailed { error: ReqwestError },
    #[error("API request failed\nstatus_code = {status_code}, error = {error}, body = {body}")]
    RequestFailedWithCode {
        status_code: StatusCode,
        error: ReqwestError,
        body: String,
    },
    #[error("Invalid authentication token. Did you supply correct API token?\nerror = {error}")]
    GenericInvalidAuthenticationToken { error: ReqwestError },
    #[error("Invalid authentication token\ncode= {code}, message = {message}")]
    InvalidAuthenticationToken { code: String, message: String },
    #[error(
        "The API answered with a redirect{}; use the canonical HTTPS base URL \
         (e.g. https://cloud.marathonlabs.io/api)",
        .location.as_ref().map(|location| format!(" to {location}")).unwrap_or_default()
    )]
    Redirected { location: Option<String> },
    #[error("Failed to upload a file: the storage answered with a redirect ({status_code})")]
    UploadRedirected { status_code: StatusCode },
}

#[derive(Error, Debug, PartialEq)]
pub enum EnvArgError {
    #[error("Invalid environment or testing environment variable. Double check you've supplied correct value\nvalue = {env_arg}")]
    InvalidKeyValue { env_arg: String },

    #[error("Invalid environment or testing environment variable. Value can not be empty \nvalue = {env_arg}")]
    MissingValue { env_arg: String },
}

#[derive(Error, Debug, PartialEq)]
pub enum PullArgError {
    #[error(
        "Invalid format for --pull-files argument. Expected format: ROOT:PATH. Your format: {arg}"
    )]
    InvalidFormat { arg: String },

    #[error("Invalid root type for --pull-files argument. Expected types: [EXTERNAL_STORAGE, APP_DATA]. Your type: {used_type}")]
    InvalidRootType { used_type: String },
}

#[derive(Error, Debug)]
pub enum ArtifactError {
    #[error("Failed to retrieve artifact list.\nerror = {error:#}")]
    ListFailed { error: anyhow::Error },

    #[error("Failed to download artifacts.\nerror = {error}")]
    DownloadFailed { error: JoinError },
}

#[derive(Error, Debug)]
pub enum InputError {
    #[error("Invalid input file. Double check you've supplied correct path\npath = {path}")]
    InvalidFileName { path: PathBuf },

    #[error("Can't open file. Double check you've supplied correct path\npath = {path}")]
    OpenFileFailure { path: PathBuf, error: io::Error },

    #[error("Invalid application bundle. The bundle should contain only the APP path and the TEST APP path. \nExample: '--application-bundle apks/feature1-app-debug.apk,apks/feature1-app-debug-androidTest.apk' \nbundle = {bundle}")]
    InvalidApplicationBundle { bundle: String },

    #[error("Invalid application bundle. APP and TEST APP can't be the same. Did you forget to build a separate test application?")]
    DuplicatedApplicationBundle { app: PathBuf, test: PathBuf },

    #[error("Invalid xctestplan file: no test targets specified. Double check you've supplied correct path")]
    XctestplanMissingTargets,

    #[error("Invalid input file. All file paths should be valid UTF8\npath = {path}")]
    NonUTF8Path { path: PathBuf },

    #[error("The flow is a symlink its folder lists under another name: give the name exactly as listed.{hint}\npath = {path}")]
    SymlinkedFlowName { path: PathBuf, hint: String },

    #[error("The system's temporary directory is inside the folder to zip, so the zip would contain itself. Set TMPDIR to a directory outside it\npath = {path}\ntemporary directory = {temp_root}")]
    StagingInsideInput { path: PathBuf, temp_root: PathBuf },

    #[error("Unsupported artifact format. Should be either {supported_files} file or {supported_folders} folder\npath = {path}")]
    UnsupportedArtifact {
        path: PathBuf,
        supported_files: String,
        supported_folders: String,
    },

    #[error(
        "Invalid file extension. Supports [{supported}]. Double check you've supplied correct path\n"
    )]
    InvalidFileExtension {
        extension: String,
        supported: String,
    },

    #[error("{arg} arg should be a positive number")]
    NonPositiveValue { arg: String },

    #[error("The following permissions could not be granted: [{permissions:?}].
Available permissions: calendar, contacts-limited, contacts, location, location-always, photos-add, photos, media-library, microphone, motion, notifications, reminders, siri.")]
    IncorrectPermission { permissions: Vec<String> },
}

#[derive(Error, Debug)]
pub enum ConfigurationError {
    #[error("Unsupported run configuration: {message}")]
    UnsupportedRunConfiguration { message: String },
}

#[derive(Error, Debug)]
pub enum FilteringConfigurationError {
    #[error("Filter type {mtype} is not supported by Marathon Cloud")]
    UnsupportedFilterType { mtype: String },
    #[error("Filter type {mtype} is invalid")]
    InvalidFilterType { mtype: String },
    #[error("Invalid configuration for filter {mtype}: {message}")]
    InvalidFilterConfiguration { mtype: String, message: String },
    #[error("The following mandatory fields in --filter-file were missed: {fields}")]
    MissedMandatoryFields { fields: String },
}

//Dumps the error to output recursively by looking at the source()
//Every message is redacted: errors can quote responses, which can echo credentials.
pub fn default_error_handler(
    error: Box<dyn std::error::Error + Send + 'static>,
    output: &mut dyn Write,
) {
    let red = Style::new().red();
    let message = error.to_string();
    _ = writeln!(output, "error: {}", red.apply_to(redact(&message)));

    let mut error: &dyn std::error::Error = error.as_ref();
    while let Some(source) = error.source() {
        let message = source.to_string();
        _ = writeln!(output, "caused by: {}", red.apply_to(redact(&message)));
        error = source;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::{register, REDACTED};

    #[test]
    fn default_error_handler_redacts_the_error_and_its_causes() {
        register("handler-test-secret-42");
        let jwt = "eyJhbGciOiJub25lIn0.eyJ0ZXN0IjoiaGFuZGxlciJ9.";
        let error = anyhow::anyhow!("the server said handler-test-secret-42")
            .context(format!("request with {jwt} failed"));
        let mut output = Vec::new();

        default_error_handler(error.into(), &mut output);

        let output = String::from_utf8(output).unwrap();
        assert_eq!(
            console::strip_ansi_codes(&output),
            format!(
                "error: request with {REDACTED} failed\ncaused by: the server said {REDACTED}\n"
            )
        );
    }
}
