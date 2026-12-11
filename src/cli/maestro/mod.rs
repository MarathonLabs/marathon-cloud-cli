use log::debug;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

use anyhow::Result;

use crate::errors::InputError;

/// The path of `flow` inside the folder `test_application`, as the zip of that folder names it:
/// folders separated by '/' on every OS.
pub(crate) fn validate_flow(test_application: &Path, flow: &str) -> Result<String> {
    let flow = Path::new(flow);
    let absolute_flow = if flow.is_absolute() {
        flow.to_path_buf()
    } else {
        std::path::absolute(flow)?
    };
    // Flows are either regular files or a directory
    if !absolute_flow.exists() || (!absolute_flow.is_dir() && !absolute_flow.is_file()) {
        return Err(InputError::InvalidFileName {
            path: absolute_flow.to_path_buf(),
        }
        .into());
    }

    // Both paths resolved alike, and spelled as on disk, as the zip names them: a canonical path
    // has Windows' `\\?\` prefix and long names, no symlinks such as macOS' /tmp, and on a
    // case-insensitive disk the case of the names on it.
    let canonical_flow = match (absolute_flow.parent(), absolute_flow.file_name()) {
        // The zip holds a symlinked flow under the link's name: keep the link, as its folder
        // spells it.
        (Some(parent), Some(name)) if absolute_flow.symlink_metadata()?.is_symlink() => {
            let parent = parent.canonicalize()?;
            let name = spelled_on_disk(&parent, name)?.ok_or(InputError::InvalidFileName {
                path: absolute_flow.clone(),
            })?;
            parent.join(name)
        }
        _ => absolute_flow.canonicalize()?,
    };
    let canonical_test_application = test_application.canonicalize()?;
    debug!(
        "Removing {} from {}",
        canonical_test_application.to_string_lossy(),
        flow.to_string_lossy()
    );
    let relative_flow = canonical_flow.strip_prefix(canonical_test_application)?;
    let relative_flow = relative_flow
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    debug!("Relative flow path is {}", relative_flow);

    Ok(relative_flow)
}

/// The entry of `folder` that `name` opens, spelled as the folder lists it: `name` itself, or on
/// a case-insensitive disk the one entry equal to it ignoring case. None when no entry, or
/// several, match.
fn spelled_on_disk(folder: &Path, name: &OsStr) -> io::Result<Option<OsString>> {
    let entries = std::fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    if entries.iter().any(|entry| entry == name) {
        return Ok(Some(name.to_owned()));
    }
    let Some(lowercase) = name.to_str().map(str::to_lowercase) else {
        return Ok(None);
    };
    let mut matches = entries
        .into_iter()
        .filter(|entry| entry.to_str().map(str::to_lowercase).as_ref() == Some(&lowercase));
    Ok(match (matches.next(), matches.next()) {
        (Some(entry), None) => Some(entry),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use async_zip::tokio::read::fs::ZipFileReader;
    use tempfile::{tempdir, TempDir};

    use super::*;
    use crate::cli::validate;

    /// A Maestro flows folder with a flow at its root and one in a subfolder.
    fn flows(dir: &TempDir) -> PathBuf {
        let flows = dir.path().join("flows");
        std::fs::create_dir_all(flows.join("auth")).unwrap();
        std::fs::write(flows.join("smoke.yaml"), "appId: x").unwrap();
        std::fs::write(flows.join("auth").join("login.yaml"), "appId: x").unwrap();
        flows
    }

    fn arg(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    /// The entries of the zip the Maestro commands upload for `flows`.
    async fn zip_entries(flows: &Path) -> Vec<String> {
        let zip = validate::ensure_format(flows, &[], &[], false)
            .await
            .unwrap();
        let reader = ZipFileReader::new(&zip.path).await.unwrap();
        reader
            .file()
            .entries()
            .iter()
            .map(|entry| entry.filename().as_str().unwrap().to_owned())
            .collect()
    }

    /// Whether the disk holding `dir` finds names ignoring case, as macOS and Windows do.
    fn case_insensitive(dir: &Path) -> bool {
        dir.join("FLOWS").exists()
    }

    #[test]
    fn flow_is_named_as_in_the_zip() {
        let dir = tempdir().unwrap();
        let flows = flows(&dir);

        assert_eq!(
            validate_flow(&flows, arg(&flows.join("smoke.yaml"))).unwrap(),
            "smoke.yaml"
        );
        assert_eq!(
            validate_flow(&flows, arg(&flows.join("auth").join("login.yaml"))).unwrap(),
            "auth/login.yaml"
        );
        assert_eq!(
            validate_flow(&flows, arg(&flows.join("auth"))).unwrap(),
            "auth"
        );
    }

    #[test]
    fn flow_outside_the_folder_is_refused() {
        let dir = tempdir().unwrap();
        let flows = flows(&dir);
        let outside = dir.path().join("other.yaml");
        std::fs::write(&outside, "appId: x").unwrap();

        assert!(validate_flow(&flows, arg(&outside)).is_err());
    }

    #[test]
    fn missing_flow_is_refused() {
        let dir = tempdir().unwrap();
        let flows = flows(&dir);

        assert!(validate_flow(&flows, arg(&flows.join("missing.yaml"))).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn folder_given_through_a_symlink_matches_its_flows() {
        let dir = tempdir().unwrap();
        let flows = flows(&dir);
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&flows, &link).unwrap();

        assert_eq!(
            validate_flow(&link, arg(&link.join("auth").join("login.yaml"))).unwrap(),
            "auth/login.yaml"
        );
        assert_eq!(
            validate_flow(&flows, arg(&link.join("auth").join("login.yaml"))).unwrap(),
            "auth/login.yaml"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_flow_keeps_its_own_name() {
        let dir = tempdir().unwrap();
        let flows = flows(&dir);
        let shared = dir.path().join("shared.yaml");
        std::fs::write(&shared, "appId: x").unwrap();
        std::os::unix::fs::symlink(&shared, flows.join("shared.yaml")).unwrap();

        assert_eq!(
            validate_flow(&flows, arg(&flows.join("shared.yaml"))).unwrap(),
            "shared.yaml"
        );
    }

    #[tokio::test]
    async fn selected_flows_are_entries_of_the_zip() {
        let dir = tempdir().unwrap();
        let flows = flows(&dir);
        let entries = zip_entries(&flows).await;

        for flow in [
            flows.join("smoke.yaml"),
            flows.join("auth").join("login.yaml"),
        ] {
            let name = validate_flow(&flows, arg(&flow)).unwrap();
            assert!(entries.contains(&name), "{name} is not in {entries:?}");
        }
    }

    #[tokio::test]
    async fn flow_typed_in_another_case_is_named_as_on_disk() {
        let dir = tempdir().unwrap();
        let flows = flows(&dir);
        if !case_insensitive(dir.path()) {
            return;
        }

        let name = validate_flow(&flows, arg(&flows.join("AUTH").join("LOGIN.YAML"))).unwrap();

        assert_eq!(name, "auth/login.yaml");
        assert!(zip_entries(&flows).await.contains(&name));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_flow_typed_in_another_case_keeps_its_link_name() {
        let dir = tempdir().unwrap();
        let flows = flows(&dir);
        if !case_insensitive(dir.path()) {
            return;
        }
        let shared = dir.path().join("shared.yaml");
        std::fs::write(&shared, "appId: x").unwrap();
        std::os::unix::fs::symlink(&shared, flows.join("Shared.yaml")).unwrap();

        let name = validate_flow(&flows, arg(&flows.join("shared.yaml"))).unwrap();

        assert_eq!(name, "Shared.yaml");
        assert!(zip_entries(&flows).await.contains(&name));
    }
}
