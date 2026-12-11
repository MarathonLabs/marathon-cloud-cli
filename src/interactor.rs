use crate::{
    bundle::{ApplicationBundleReference, LibraryBundleReference},
    cli::model::{BatchIsolation, LocalFileReference, Platform, ScreenRecording},
    pull::PullFileConfig,
};
use anyhow::Result;
use globset::Glob;
use indicatif::{HumanDuration, ProgressBar, ProgressStyle};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use url::{Position, Url};

use log::debug;
use tokio::{
    fs::File,
    io::AsyncWriteExt,
    time::{sleep, Instant},
};

use crate::{
    api::{Artifact, ManifestFile, ManifestLink, RapiClient, RapiReqwestClient},
    artifacts::{download_artifacts, fetch_artifact_list, patch_allure_paths},
    download_v2::{self, download_via_manifest},
    errors::InputError,
    filtering::model::SparseMarathonfile,
    formatter::{Formatter, StandardFormatter},
    progress::{TestRunFinished, TestRunStarted},
    secrets,
};

pub struct DownloadArtifactsInteractor {}

impl DownloadArtifactsInteractor {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute(
        &self,
        base_url: &str,
        api_key: &str,
        id: &str,
        wait: bool,
        output: &Path,
        glob: Option<String>,
        no_progress_bars: bool,
    ) -> Result<()> {
        let started = Instant::now();
        let mut formatter = StandardFormatter::new(4);
        formatter.stage("Checking test run state...");

        let client = RapiReqwestClient::new(base_url, api_key);
        let stat = client.get_run(id).await?;
        if stat.completed.is_none() && wait {
            loop {
                if stat.completed.is_some() {
                    break;
                }
                sleep(Duration::new(5, 0)).await;
            }
        } else {
            debug!("Test run {} finished", &id);
        }

        let download_config = client.get_download_config(id).await?;
        if let Some(config) = download_config {
            formatter.stage("Fetching file list...");
            let manifest = download_v2::fetch_manifest(&config).await?;
            debug!(
                "v2 direct download: {} files, {} links",
                manifest.file_count,
                manifest.link_count.unwrap_or(0)
            );
            let (files, links) = filter_manifest(manifest.files, manifest.links, &glob)?;

            formatter.stage("Downloading files...");
            download_via_manifest(&config, output, files, links, no_progress_bars).await?;
        } else {
            debug!("download-config not available, falling back to legacy path");

            formatter.stage("Fetching file list...");
            let artifacts = fetch_artifact_list(&client, id).await?;
            let test_run_id_prefix = format!("{}/", id);
            let artifacts = filter_artifact_list(artifacts, glob, &test_run_id_prefix)?;

            formatter.stage("Downloading files...");
            download_artifacts(&client, id, artifacts, output, no_progress_bars).await?;
        }

        formatter.stage("Patching local relative paths...");
        patch_allure_paths(output).await?;

        formatter.message(&format!("Done in {}", HumanDuration(started.elapsed())));
        Ok(())
    }
}

fn filter_artifact_list(
    artifacts: Vec<Artifact>,
    glob: Option<String>,
    prefix: &str,
) -> Result<Vec<crate::api::Artifact>> {
    match glob {
        Some(glob) => {
            let matcher = Glob::new(&glob)?.compile_matcher();
            Ok(artifacts
                .into_iter()
                .filter(|x| -> bool {
                    let predicate_result =
                        matcher.is_match(x.id.strip_prefix(prefix).unwrap_or(&x.id));
                    if !predicate_result {
                        debug!("Filtered out download of {}", &x.id);
                    }
                    predicate_result
                })
                .collect())
        }
        None => Ok(artifacts),
    }
}

fn filter_manifest(
    files: Vec<ManifestFile>,
    links: Vec<ManifestLink>,
    glob: &Option<String>,
) -> Result<(Vec<ManifestFile>, Vec<ManifestLink>)> {
    match glob {
        Some(glob) => {
            let matcher = Glob::new(glob)?.compile_matcher();

            let filtered_links: Vec<ManifestLink> = links
                .into_iter()
                .filter(|l| {
                    let matches = matcher.is_match(&l.key);
                    if !matches {
                        debug!("Filtered out link {}", &l.key);
                    }
                    matches
                })
                .collect();

            let mut needed_targets: std::collections::HashSet<String> =
                filtered_links.iter().map(|l| l.target.clone()).collect();

            let filtered_files: Vec<ManifestFile> = files
                .into_iter()
                .filter(|f| {
                    let key_matches = matcher.is_match(&f.key);
                    let is_link_target = needed_targets.remove(&f.key);
                    if !key_matches && !is_link_target {
                        debug!("Filtered out file {}", &f.key);
                    }
                    key_matches || is_link_target
                })
                .collect();

            Ok((filtered_files, filtered_links))
        }
        None => Ok((files, links)),
    }
}

pub struct TriggerTestRunInteractor {}

impl TriggerTestRunInteractor {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute(
        &self,
        base_url: &str,
        api_key: &str,
        name: Option<String>,
        link: Option<String>,
        branch: Option<String>,
        wait: bool,
        isolated: Option<bool>,
        ignore_test_failures: Option<bool>,
        code_coverage: Option<bool>,
        retry_quota_test_uncompleted: Option<u32>,
        retry_quota_test_preventive: Option<u32>,
        retry_quota_test_reactive: Option<u32>,
        analytics_read_only: Option<bool>,
        profiling: bool,
        mock_location: bool,
        filtering_configuration: Option<SparseMarathonfile>,
        output: &Option<PathBuf>,
        application: Option<LocalFileReference>,
        test_application: Option<LocalFileReference>,
        flows: Option<Vec<String>>,
        os_version: Option<String>,
        system_image: Option<String>,
        arch: Option<String>,
        device: Option<String>,
        flavor: Option<String>,
        platform: String,
        no_progress_bars: bool,
        result_file: Option<PathBuf>,
        env_args: Option<Vec<String>>,
        test_env_args: Option<Vec<String>>,
        pull_file_config: Option<PullFileConfig>,
        concurrency_limit: Option<u32>,
        test_timeout_default: Option<u32>,
        test_timeout_max: Option<u32>,
        project: Option<String>,
        application_bundle: Option<Vec<ApplicationBundleReference>>,
        library_bundle: Option<Vec<LibraryBundleReference>>,
        granted_permission: Option<Vec<String>>,
        batch_isolation: Option<BatchIsolation>,
        front_camera: Option<String>,
        back_camera: Option<String>,
        screen_recording: Option<ScreenRecording>,
        mut formatter: StandardFormatter,
    ) -> Result<bool> {
        let client = RapiReqwestClient::new(base_url, api_key);

        formatter.stage("Submitting new run...");
        let id = client
            .create_run(
                application,
                test_application,
                flows,
                name,
                link,
                branch,
                platform,
                os_version,
                system_image,
                arch,
                device,
                isolated,
                code_coverage,
                retry_quota_test_uncompleted,
                retry_quota_test_preventive,
                retry_quota_test_reactive,
                analytics_read_only,
                profiling,
                mock_location,
                filtering_configuration,
                no_progress_bars,
                flavor,
                env_args,
                test_env_args,
                pull_file_config,
                concurrency_limit,
                test_timeout_default,
                test_timeout_max,
                project,
                application_bundle,
                library_bundle,
                granted_permission,
                batch_isolation,
                front_camera,
                back_camera,
                screen_recording,
            )
            .await?;

        if wait {
            formatter.stage(&format!("Waiting for test run {} to finish...", &id));
            let spinner = if !no_progress_bars {
                let pb = ProgressBar::new_spinner();
                pb.enable_steady_tick(Duration::from_millis(80));
                pb.set_style(
                    ProgressStyle::with_template("{spinner:.blue} {msg}")
                        .unwrap()
                        .tick_strings(&["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"]),
                );
                pb.set_message("Test execution in progress...");
                Some(pb)
            } else {
                None
            };
            loop {
                let stat = client.get_run(&id).await?;
                if stat.completed.is_some() {
                    if let Some(s) = spinner {
                        s.finish_and_clear()
                    }

                    let base_report_url = Url::parse(base_url)?;
                    let base_report_url = &base_report_url[..Position::AfterPort];

                    let state = stat.state.clone();
                    let report = format!("{}/runs/{}/report", base_report_url, id);
                    let passed = stat.passed;
                    let failed = stat.failed;
                    let ignored = stat.ignored;
                    let billable_time = stat
                        .total_run_time_seconds
                        .map(Duration::from_secs_f64)
                        .unwrap_or(Duration::from_secs(0));

                    let event = TestRunFinished {
                        id: id.clone(),
                        state,
                        report,
                        passed,
                        failed,
                        ignored,
                        billable_time,
                    };
                    formatter.message(&format!("{}", event));
                    if let Some(result_file) = result_file {
                        let mut file = File::create(&result_file).await?;
                        let data = serialize_event(&result_file, &event)?;
                        file.write_all(data.as_bytes()).await?;
                        file.flush().await?;
                    }
                    if let Some(error_message) = stat.error_message {
                        formatter.message("Error message:");
                        // Server text that may quote requests, so credentials are redacted.
                        let formatted_error_message =
                            secrets::redact(&error_message).replace("\n", "\n\t");
                        formatter.message(&format!("\t{}", formatted_error_message));
                    }

                    if let Some(output) = output {
                        let download_config = client.get_download_config(&id).await?;
                        if let Some(config) = download_config {
                            formatter.stage("Fetching file list...");
                            let manifest = download_v2::fetch_manifest(&config).await?;
                            debug!(
                                "v2 direct download: {} files, {} links",
                                manifest.file_count,
                                manifest.link_count.unwrap_or(0)
                            );
                            let (files, links) =
                                filter_manifest(manifest.files, manifest.links, &None)?;
                            formatter.stage("Downloading files...");
                            download_via_manifest(&config, output, files, links, no_progress_bars)
                                .await?;
                        } else {
                            formatter.stage("Fetching file list...");
                            let artifacts = fetch_artifact_list(&client, &id).await?;
                            formatter.stage("Downloading files...");
                            download_artifacts(&client, &id, artifacts, output, no_progress_bars)
                                .await?;
                        }
                        formatter.stage("Patching local relative paths...");
                        patch_allure_paths(output).await?;
                    }
                    return match (stat.state.as_str(), ignore_test_failures) {
                        ("failure", Some(false) | None) => Ok(false),
                        (_, _) => Ok(true),
                    };
                }
                sleep(Duration::new(5, 0)).await;
            }
        } else {
            let event = TestRunStarted { id };
            formatter.message(&format!("{}", event));
            if let Some(result_file) = result_file {
                let mut file = File::create(&result_file).await?;
                let data = serialize_event(&result_file, &event)?;
                file.write_all(data.as_bytes()).await?;
                file.flush().await?;
            }

            Ok(true)
        }
    }
}

fn serialize_event<T: Serialize>(path: &Path, event: T) -> Result<String> {
    match path.extension().map(|f| f.to_str()) {
        //If no extension then treat as json
        Some(Some("json")) | Some(None) => Ok(serde_json::to_string(&event)?),
        Some(Some("yaml")) | Some(Some("yml")) => Ok(serde_yaml::to_string(&event)?),
        Some(Some(x)) => Err(InputError::InvalidFileExtension {
            extension: x.to_owned(),
            supported: "json,yaml,yml".to_owned(),
        }
        .into()),
        None => Err(InputError::NonUTF8Path {
            path: path.to_owned(),
        }
        .into()),
    }
}

pub struct GetDeviceCatalogInteractor {}

impl GetDeviceCatalogInteractor {
    pub(crate) async fn execute(
        &self,
        base_url: &str,
        api_key: &str,
        platform: &Platform,
        no_progress_bar: bool,
    ) -> Result<()> {
        let formatter = StandardFormatter::new(1);

        let mut progress_bar: Option<ProgressBar> = None;
        if !no_progress_bar {
            let pb = ProgressBar::new_spinner();
            pb.enable_steady_tick(Duration::from_millis(80));
            pb.set_style(
                ProgressStyle::with_template("{spinner:.blue} {msg}")?
                    .tick_strings(&["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"]),
            );
            pb.set_message("Fetching device catalog...");
            progress_bar = Some(pb);
        } else {
            formatter.message("Fetching device catalog...");
        }
        let client = RapiReqwestClient::new(base_url, api_key);

        let devices = match platform {
            Platform::Android => client.get_devices_android().await?,
            Platform::iOS => todo!(),
        };
        if let Some(progress_bar) = progress_bar {
            progress_bar.finish_and_clear();
        }
        println!("{}", serde_yaml::to_string(&devices)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::mock_api::{MockApi, Reply};

    const API_KEY: &str = "flow-test-key-0123456789";
    const FINISHED_RUN: &str = r#"{"id":"run-1","state":"passed","passed":1,"failed":0,"ignored":0,
        "completed":"2026-11-28T12:00:00Z","total_run_time":60.0,"error_message":null}"#;

    /// The storage of the run's artifact and of the uploads.
    async fn storage() -> MockApi {
        MockApi::start([
            ("GET /results/run-1/a.txt", Reply::json(200, "a")),
            ("PUT /upload", Reply::json(200, "")),
        ])
        .await
    }

    /// The API, for a run that finishes with one artifact, whose download it redirects to
    /// `storage`, without a download config.
    async fn api(storage: &MockApi) -> MockApi {
        let upload_url = format!(
            r#"{{"file_path":"uploads/app.apk","url":"{}/upload"}}"#,
            storage.base_url
        );
        let listing = r#"[{"id":"run-1/a.txt","name":"a.txt","is_file":true}]"#;
        let artifact = format!("{}/results/run-1/a.txt", storage.base_url);
        let routes = [
            (
                "POST /v2/upload/presigned-url",
                Reply::json(200, &upload_url),
            ),
            (
                "POST /v2/run",
                Reply::json(200, r#"{"run_id":"run-1","status":"queued"}"#),
            ),
            ("GET /v1/run/run-1", Reply::json(200, FINISHED_RUN)),
            ("GET /v1/devices/android", Reply::json(200, "[]")),
            ("GET /v1/artifact/run-1/", Reply::json(200, listing)),
            ("GET /v1/artifact", Reply::Redirect(302, artifact)),
        ];
        MockApi::start(routes).await
    }

    /// `marathon-cloud devices android`, `download --id run-1` and `run android --output`,
    /// uploading `app.apk`, each against its own `api`; the requests each made, with where they
    /// carried the API key, then those to the storage.
    async fn commands() -> [Vec<String>; 4] {
        let storage = storage().await;
        let output = tempdir().unwrap();
        let apk = output.path().join("app.apk");
        std::fs::write(&apk, "apk").unwrap();

        let devices = api(&storage).await;
        GetDeviceCatalogInteractor {}
            .execute(&devices.base_url, API_KEY, &Platform::Android, true)
            .await
            .unwrap();
        let download = api(&storage).await;
        DownloadArtifactsInteractor {}
            .execute(
                &download.base_url,
                API_KEY,
                "run-1",
                true,
                &output.path().join("download"),
                None,
                true,
            )
            .await
            .unwrap();
        let run = api(&storage).await;
        let application = LocalFileReference {
            path: apk,
            md5: "md5".to_owned(),
            staging: None,
        };
        let passed = TriggerTestRunInteractor {}
            .execute(
                &run.base_url,
                API_KEY,
                None,
                None,
                None,
                true,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                false,
                false,
                None,
                &Some(output.path().join("run")),
                Some(application),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                "Android".to_owned(),
                true,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                StandardFormatter::new(6),
            )
            .await
            .unwrap();
        assert!(passed);
        for downloaded in ["download/a.txt", "run/a.txt"] {
            let content = std::fs::read_to_string(output.path().join(downloaded)).unwrap();
            assert_eq!(content, "a");
        }

        // No session: no exchange for a JWT, no logout, no JWT. And no API key in a URL.
        for api in [&devices, &download, &run, &storage] {
            for request in api.requests() {
                assert!(!request.route.contains("/v1/user/"), "{}", request.route);
                assert_eq!(request.authorization, None, "{}", request.route);
                let target = &request.target;
                assert!(
                    !target.contains("api_key") && !target.contains(API_KEY),
                    "{target}"
                );
            }
        }
        [&devices, &download, &run, &storage].map(|api| api.keyed(API_KEY))
    }

    #[tokio::test]
    async fn every_request_to_the_api_carries_the_api_key_in_the_header() {
        let [devices, download, run, storage] = commands().await;

        assert_eq!(devices, ["GET /v1/devices/android header"]);
        assert_eq!(
            download,
            [
                "GET /v1/run/run-1 header",
                "GET /v2/artifact/run-1/download-config header",
                "GET /v1/artifact/run-1/ header",
                "GET /v1/artifact header",
            ]
        );
        assert_eq!(
            run,
            [
                "POST /v2/upload/presigned-url header",
                "POST /v2/run header",
                "GET /v1/run/run-1 header",
                "GET /v2/artifact/run-1/download-config header",
                "GET /v1/artifact/run-1/ header",
                "GET /v1/artifact header",
            ]
        );
        // The storage gets the presigned URLs and the API's redirects: never the API key.
        assert_eq!(
            storage,
            [
                "GET /results/run-1/a.txt none",
                "PUT /upload none",
                "GET /results/run-1/a.txt none",
            ]
        );
    }
}
