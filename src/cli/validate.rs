use crate::compression;
use std::{ffi::OsStr, path::Path};
use walkdir::WalkDir;

use crate::{
    cli::{model::Artifact, RetryArgs},
    errors::InputError,
};
use anyhow::{Context, Result};
use tokio::fs::File;

pub(crate) fn retry_args(retry_args: RetryArgs) -> RetryArgs {
    if retry_args.no_retries {
        RetryArgs::new(Some(0), Some(0), Some(0))
    } else {
        retry_args
    }
}

pub(crate) fn result_file_args(result_file_args: &super::ResultFileArgs) -> Result<()> {
    if let Some(result_file) = &result_file_args.result_file {
        match result_file.extension().map(|f| f.to_str()) {
            //If no extension then treat as json
            Some(Some("json")) | Some(None) => Ok(()),
            Some(Some("yaml")) | Some(Some("yml")) => Ok(()),
            Some(Some(x)) => Err(InputError::InvalidFileExtension {
                extension: x.to_owned(),
                supported: "json,yaml,yml".to_owned(),
            }
            .into()),
            None => Err(InputError::NonUTF8Path {
                path: result_file.to_owned(),
            }
            .into()),
        }
    } else {
        Ok(())
    }
}

/// The artifact to upload for `path`: the file itself, or for a folder, its zip, made in a private
/// directory of the system's temporary one: never next to the folder, where every run started
/// from the same build would write, and upload, the same file.
pub(crate) async fn ensure_format(
    path: &Path,
    supported_extensions_file: &[&str],
    supported_extensions_dir: &[&str],
    compress_use_dir_root: bool,
) -> Result<Artifact> {
    if !path.exists() {
        return Err(InputError::InvalidFileName {
            path: path.to_path_buf(),
        }
        .into());
    }

    if path.is_file()
        && path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| supported_extensions_file.contains(&ext))
    {
        Ok(path.to_path_buf().into())
    } else if path.is_dir()
        && (supported_extensions_dir.is_empty()
            || path
                .extension()
                .and_then(OsStr::to_str)
                .is_some_and(|ext| supported_extensions_dir.contains(&ext)))
    {
        zip_folder(path, compress_use_dir_root, &std::env::temp_dir()).await
    } else {
        Err(InputError::UnsupportedArtifact {
            path: path.to_path_buf(),
            supported_files: supported_extensions_file.join(","),
            supported_folders: supported_extensions_dir.join(","),
        }
        .into())
    }
}

/// The zip of the folder `path`, in a new directory of `temp_root` only its owner can read: no
/// other run writes it, and no other user reads it.
async fn zip_folder(
    path: &Path,
    compress_use_dir_root: bool,
    temp_root: &Path,
) -> Result<Artifact> {
    // A staging directory inside the folder would be zipped into the folder's own archive, half
    // written, along with those of other runs.
    let folder = path.canonicalize()?;
    let root = temp_root
        .canonicalize()
        .with_context(|| staging_failure(path, temp_root))?;
    if root.starts_with(&folder) {
        return Err(InputError::StagingInsideInput {
            path: path.to_path_buf(),
            temp_root: temp_root.to_path_buf(),
        }
        .into());
    }

    // The archive keeps the folder's name, which the upload sends as the file's name.
    let name = path.with_extension("zip");
    let name = name.file_name().ok_or(InputError::InvalidFileName {
        path: path.to_path_buf(),
    })?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("marathon-cloud-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let staging = builder
        .tempdir_in(temp_root)
        .with_context(|| staging_failure(path, temp_root))?;
    let dst = staging.path().join(name);

    let prefix = if compress_use_dir_root {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    let prefix = prefix.to_str().ok_or(InputError::NonUTF8Path {
        path: path.to_path_buf(),
    })?;
    let dst_file = File::create(&dst)
        .await
        .with_context(|| staging_failure(path, &dst))?;
    let mut entries = WalkDir::new(path).into_iter().filter_map(|e| e.ok());
    compression::zip_dir(&mut entries, prefix, dst_file)
        .await
        .with_context(|| staging_failure(path, &dst))?;

    Ok(Artifact {
        path: dst,
        staging: Some(staging),
    })
}

/// Why zipping `path` into `place` failed, often a full temporary volume: where to move it.
fn staging_failure(path: &Path, place: &Path) -> String {
    format!(
        "Can't zip {} into {}, in the system's temporary directory. \
         If its volume is full or read-only, set TMPDIR to a directory with free space",
        path.display(),
        place.display()
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use async_zip::tokio::read::fs::ZipFileReader;
    use tempfile::{tempdir, TempDir};

    use super::*;
    use crate::hash;

    /// A build folder with a test runner in it, as Xcode leaves one.
    fn runner(build: &TempDir) -> PathBuf {
        let app = build.path().join("Platform_iosUITests-Runner.app");
        let xctest = app.join("PlugIns").join("Platform_iosUITests.xctest");
        std::fs::create_dir_all(&xctest).unwrap();
        std::fs::write(app.join("Info.plist"), "plist").unwrap();
        std::fs::write(xctest.join("Platform_iosUITests"), vec![7u8; 64 * 1024]).unwrap();
        app
    }

    async fn ensure_ios_test_app(path: &Path) -> Result<Artifact> {
        ensure_format(path, &["zip", "ipa"], &["app", "xctest"], true).await
    }

    async fn sorted_entries(path: &Path) -> Vec<String> {
        let reader = ZipFileReader::new(path).await.unwrap();
        let mut entries: Vec<String> = reader
            .file()
            .entries()
            .iter()
            .map(|entry| entry.filename().as_str().unwrap().to_owned())
            .collect();
        entries.sort();
        entries
    }

    #[tokio::test]
    async fn folder_is_zipped_into_a_private_directory_under_its_name() {
        let build = tempdir().unwrap();
        let app = runner(&build);

        let artifact = ensure_ios_test_app(&app).await.unwrap();

        assert_eq!(
            artifact.path.file_name().unwrap(),
            "Platform_iosUITests-Runner.zip"
        );
        assert!(!artifact.path.starts_with(build.path()));
        assert!(!build.path().join("Platform_iosUITests-Runner.zip").exists());
        assert_eq!(
            sorted_entries(&artifact.path).await,
            [
                "Platform_iosUITests-Runner.app/Info.plist",
                "Platform_iosUITests-Runner.app/PlugIns/Platform_iosUITests.xctest/Platform_iosUITests",
            ]
        );
    }

    #[tokio::test]
    async fn concurrent_runs_on_one_build_zip_to_separate_files() {
        let build = tempdir().unwrap();
        let app = runner(&build);

        let (first, second) =
            tokio::try_join!(ensure_ios_test_app(&app), ensure_ios_test_app(&app)).unwrap();

        assert_ne!(first.path, second.path);
        assert_eq!(
            std::fs::read(&first.path).unwrap(),
            std::fs::read(&second.path).unwrap()
        );
    }

    #[tokio::test]
    async fn zip_lives_until_the_last_reference_to_it_drops() {
        let build = tempdir().unwrap();
        let app = runner(&build);
        let artifact = ensure_ios_test_app(&app).await.unwrap();
        let staging = artifact.path.parent().unwrap().to_path_buf();

        let reference = hash::md5(artifact).await.unwrap();
        let upload = reference.clone();
        drop(reference);
        assert!(upload.path.is_file());

        drop(upload);
        assert!(!staging.exists());
    }

    #[tokio::test]
    async fn given_file_stays_where_it_is() {
        let build = tempdir().unwrap();
        let app = runner(&build);
        let zip = ensure_ios_test_app(&app).await.unwrap();
        let given = build.path().join("given.zip");
        std::fs::copy(&zip.path, &given).unwrap();

        let artifact = ensure_ios_test_app(&given).await.unwrap();

        assert_eq!(artifact.path, given);
        assert!(artifact.staging.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staging_directory_is_only_for_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let build = tempdir().unwrap();
        let app = runner(&build);

        let artifact = ensure_ios_test_app(&app).await.unwrap();

        let staging = artifact.path.parent().unwrap().metadata().unwrap();
        assert_eq!(staging.permissions().mode() & 0o777, 0o700);
    }

    #[tokio::test]
    async fn temporary_directory_in_the_folder_is_refused() {
        let build = tempdir().unwrap();
        let app = runner(&build);
        let inside = app.join("tmp");
        std::fs::create_dir(&inside).unwrap();

        for temp_root in [&app, &inside] {
            let error = zip_folder(&app, true, temp_root).await.unwrap_err();

            assert!(matches!(
                error.downcast_ref::<InputError>(),
                Some(InputError::StagingInsideInput { .. })
            ));
        }
        assert_eq!(std::fs::read_dir(&inside).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn staging_failure_says_to_move_tmpdir() {
        let build = tempdir().unwrap();
        let app = runner(&build);
        let missing = build.path().join("missing");

        let error = zip_folder(&app, true, &missing).await.unwrap_err();

        let message = error.to_string();
        assert!(message.contains(&missing.display().to_string()));
        assert!(message.contains("set TMPDIR"));
    }
}
