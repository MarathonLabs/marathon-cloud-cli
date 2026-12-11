use log::debug;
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

    // Both paths resolved alike: a canonical path has Windows' `\\?\` prefix and long names, and
    // no symlinks such as macOS' /tmp. The flow's own name stays, so a symlinked flow keeps it.
    let canonical_flow = match (absolute_flow.parent(), absolute_flow.file_name()) {
        (Some(parent), Some(name)) => parent.canonicalize()?.join(name),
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::{tempdir, TempDir};

    use super::*;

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
}
