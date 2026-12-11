use std::{
    borrow::Cow,
    cmp::min,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, Result};
use async_trait::async_trait;
use flate2::read::GzDecoder;
use futures::StreamExt;
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use reqwest::{
    header::{HeaderValue, LOCATION},
    redirect, Body, Client, Response, StatusCode, Url,
};
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use std::collections::HashMap;
use time::OffsetDateTime;
use tokio::fs::{create_dir_all, File};
use tokio::io;

use crate::{
    bundle::{ApplicationBundleReference, LibraryBundleReference},
    cli::model::{BatchIsolation, LocalFileReference, ScreenRecording},
    errors::{ApiError, EnvArgError, InputError},
    filtering::model::SparseMarathonfile,
    pull::PullFileConfig,
    secrets,
};

use tokio_util::io::ReaderStream;

/// The header that carries the API key.
const API_KEY_HEADER: &str = "X-API-Key";

/// `api_key` as the value of the `X-API-Key` header, marked sensitive as `bearer_auth` marks a
/// token: hidden from `Debug`, never indexed by HTTP/2 header compression. A key with a character
/// that a header can't hold, a line end for instance, can't be one the API issued: it goes empty,
/// which the API refuses as no key.
fn api_key_header(api_key: &str) -> HeaderValue {
    let mut value = HeaderValue::from_str(api_key).unwrap_or(HeaderValue::from_static(""));
    value.set_sensitive(true);
    value
}

#[async_trait]
pub trait RapiClient {
    #[allow(clippy::too_many_arguments)]
    async fn create_run(
        &self,
        app: Option<LocalFileReference>,
        test_app: Option<LocalFileReference>,
        flows: Option<Vec<String>>,
        name: Option<String>,
        link: Option<String>,
        branch: Option<String>,
        platform: String,
        os_version: Option<String>,
        system_image: Option<String>,
        arch: Option<String>,
        device: Option<String>,
        isolated: Option<bool>,
        collect_code_coverage: Option<bool>,
        retry_quota_test_uncompleted: Option<u32>,
        retry_quota_test_preventive: Option<u32>,
        retry_quota_test_reactive: Option<u32>,
        analytics_read_only: Option<bool>,
        profiling: bool,
        mock_location: bool,
        filtering_configuration: Option<SparseMarathonfile>,
        no_progress_bar: bool,
        flavor: Option<String>,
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
    ) -> Result<String>;
    async fn get_run(&self, id: &str) -> Result<TestRun>;

    async fn list_artifact(&self, id: &str) -> Result<Vec<Artifact>>;
    async fn download_artifact(
        &self,
        artifact: Artifact,
        base_path: PathBuf,
        run_id: &str,
    ) -> Result<()>;

    async fn get_devices_android(&self) -> Result<Vec<AndroidDevice>>;
    async fn get_download_config(&self, run_id: &str) -> Result<Option<DownloadConfig>>;
}

#[derive(Clone)]
pub struct RapiReqwestClient {
    base_url: String,
    api_key: String,
    client: Client,
}

impl RapiReqwestClient {
    pub fn new(base_url: &str, api_key: &str) -> RapiReqwestClient {
        secrets::register_api_key(api_key);
        let non_sanitized = base_url.to_string();
        RapiReqwestClient {
            base_url: non_sanitized
                .strip_suffix('/')
                .unwrap_or(&non_sanitized)
                .to_string(),
            api_key: api_key.to_string(),
            ..Default::default()
        }
    }
}

impl Default for RapiReqwestClient {
    fn default() -> Self {
        Self {
            base_url: String::from("https:://cloud.marathonlabs.io/api"),
            api_key: "".into(),
            client: Client::builder()
                .pool_idle_timeout(Some(Duration::from_secs(20)))
                .pool_max_idle_per_host(16)
                // A redirect would take the API key in its header to another host: the artifacts'
                // downloads follow theirs without it, see `followed_to_storage`.
                .redirect(redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }
}

#[async_trait]
impl RapiClient for RapiReqwestClient {
    async fn create_run(
        &self,
        app: Option<LocalFileReference>,
        test_app: Option<LocalFileReference>,
        flows: Option<Vec<String>>,
        name: Option<String>,
        link: Option<String>,
        branch: Option<String>,
        platform: String,
        os_version: Option<String>,
        system_image: Option<String>,
        arch: Option<String>,
        device: Option<String>,
        isolated: Option<bool>,
        code_coverage: Option<bool>,
        retry_quota_test_uncompleted: Option<u32>,
        retry_quota_test_preventive: Option<u32>,
        retry_quota_test_reactive: Option<u32>,
        analytics_read_only: Option<bool>,
        profiling: bool,
        mock_location: bool,
        filtering_configuration: Option<SparseMarathonfile>,
        no_progress_bar: bool,
        flavor: Option<String>,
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
    ) -> Result<String> {
        let url = format!("{}/v2/run", self.base_url);

        let mut s3_test_app_path = None;
        if let Some(test_app) = &test_app {
            s3_test_app_path = Some(
                upload_to_s3(
                    &self.client,
                    self.base_url.clone(),
                    self.api_key.clone(),
                    test_app.path.clone(),
                    no_progress_bar,
                )
                .await?,
            );
        }

        let mut s3_app_path = None;
        if let Some(app) = &app {
            s3_app_path = Some(
                upload_to_s3(
                    &self.client,
                    self.base_url.clone(),
                    self.api_key.clone(),
                    app.path.clone(),
                    no_progress_bar,
                )
                .await?,
            );
        }

        let mut create_run_bundles: Vec<CreateRunBundle> = Vec::new();

        if let Some(app_bundles) = application_bundle {
            for app_bundle in app_bundles {
                let s3_app_path = upload_to_s3(
                    &self.client,
                    self.base_url.clone(),
                    self.api_key.clone(),
                    app_bundle.application.path.clone(),
                    no_progress_bar,
                )
                .await?;

                let s3_test_app_path = upload_to_s3(
                    &self.client,
                    self.base_url.clone(),
                    self.api_key.clone(),
                    app_bundle.test_application.path.clone(),
                    no_progress_bar,
                )
                .await?;

                let create_run_bundle = CreateRunBundle {
                    s3_app_path: Some(s3_app_path),
                    app_md5: Some(app_bundle.application.md5),
                    s3_test_app_path: s3_test_app_path.clone(),
                    test_app_md5: app_bundle.test_application.md5,
                };
                create_run_bundles.push(create_run_bundle);
            }
        }

        if let Some(bundles) = library_bundle {
            for bundle in bundles {
                let s3_test_app_path = upload_to_s3(
                    &self.client,
                    self.base_url.clone(),
                    self.api_key.clone(),
                    bundle.test_application.path.clone(),
                    no_progress_bar,
                )
                .await?;

                let create_run_bundle = CreateRunBundle {
                    s3_app_path: None,
                    app_md5: None,
                    s3_test_app_path: s3_test_app_path.clone(),
                    test_app_md5: bundle.test_application.md5,
                };
                create_run_bundles.push(create_run_bundle);
            }
        }

        let bundles = if create_run_bundles.is_empty() {
            None
        } else {
            Some(create_run_bundles)
        };

        let env_args_map = vec_to_hashmap(env_args)?;
        let test_env_args_map = vec_to_hashmap(test_env_args)?;

        let app_uninstall = batch_isolation.map(|x| x == BatchIsolation::UninstallApp);

        let create_request = CreateRunRequest {
            s3_test_app_path: s3_test_app_path.clone(),
            test_app_md5: test_app.clone().map(|s| s.md5),
            flows,
            platform: platform.clone(),
            s3_app_path: s3_app_path.clone(),
            app_md5: app.clone().map(|s| s.md5),
            analytics_read_only,
            profiling,
            mock_location,
            code_coverage,
            concurrency_limit,
            country: None,
            device: device.clone(),
            filtering_configuration: filtering_configuration
                .and_then(|config| serde_json::to_string(&config).ok()),
            flavor: flavor.clone(),
            isolated,
            language: None,
            link: link.clone(),
            name: name.clone(),
            branch: branch.clone(),
            os_version: os_version.clone(),
            project: project.clone(),
            pull_file_config: pull_file_config
                .and_then(|config| serde_json::to_string(&config).ok()),
            retry_quota_test_preventive,
            retry_quota_test_reactive,
            retry_quota_test_uncompleted,
            system_image,
            arch,
            test_timeout_default,
            test_timeout_max,
            env_args: env_args_map,
            test_env_args: test_env_args_map,
            bundles,
            granted_permission: granted_permission.clone(),
            app_uninstall,
            front_camera,
            back_camera,
            screen_recording: screen_recording.map(|value| value.api_value().to_owned()),
        };

        let response = self
            .client
            .post(url)
            .header(API_KEY_HEADER, api_key_header(&self.api_key))
            .json(&create_request)
            .send()
            .await?;
        let response = api_error_adapter(response)
            .await?
            .json::<CreateRunResponse>()
            .await
            .map_err(|error| ApiError::DeserializationFailure { error })?;

        Ok(response.run_id)
    }

    async fn get_run(&self, id: &str) -> Result<TestRun> {
        let url = format!("{}/v1/run/{}", self.base_url, id);

        let response = self
            .client
            .get(url)
            .header(API_KEY_HEADER, api_key_header(&self.api_key))
            .send()
            .await?;
        let response = api_error_adapter(response)
            .await?
            .json::<TestRun>()
            .await
            .map_err(|error| ApiError::DeserializationFailure { error })?;
        Ok(response)
    }

    async fn list_artifact(&self, id: &str) -> Result<Vec<Artifact>> {
        // With a slash after the run's ID, as a directory's ID ends: the API redirects a listing
        // without, and the client doesn't follow redirects.
        let slash = if id.ends_with('/') { "" } else { "/" };
        let url = format!("{}/v1/artifact/{}{}", self.base_url, id, slash);

        let response = self
            .client
            .get(url)
            .header(API_KEY_HEADER, api_key_header(&self.api_key))
            .send()
            .await?;
        let response = api_error_adapter(response)
            .await?
            .json::<Vec<Artifact>>()
            .await
            .map_err(|error| ApiError::DeserializationFailure { error })?;

        Ok(response)
    }

    async fn download_artifact(
        &self,
        artifact: Artifact,
        base_path: PathBuf,
        run_id: &str,
    ) -> Result<()> {
        let url = format!("{}/v1/artifact", self.base_url);
        let params = [("key", artifact.id.to_owned())];
        let url = reqwest::Url::parse_with_params(&url, &params)
            .map_err(|error| ApiError::InvalidParameters { error })?;

        let id = artifact.id.strip_prefix('/').unwrap_or(&artifact.id);
        let prefix_with_id = format!("{}/", run_id);
        let relative_path = artifact.id.strip_prefix(&prefix_with_id).unwrap_or(id);

        let relative_path = Path::new(&relative_path);
        let mut absolute_path = base_path.clone();
        absolute_path.push(relative_path);

        let src = self
            .client
            .get(url)
            .header(API_KEY_HEADER, api_key_header(&self.api_key))
            .send()
            .await?;
        let src = followed_to_storage(&self.client, src, &self.api_key).await?;

        let response = api_error_adapter(src).await?;
        let is_gzip = response
            .headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(|v| v == "gzip")
            .unwrap_or(false);
        let mut src = response.bytes_stream();

        let dst_dir = absolute_path.parent();
        if let Some(dst_dir) = dst_dir {
            if !dst_dir.is_dir() {
                create_dir_all(dst_dir).await?;
            }
        }
        let mut dst = File::create(&absolute_path).await?;

        while let Some(chunk) = src.next().await {
            io::copy(&mut chunk?.as_ref(), &mut dst).await?;
        }
        drop(dst);

        if is_gzip {
            let path = absolute_path.clone();
            tokio::task::spawn_blocking(move || decompress_gz_in_place(&path)).await??;
        }

        Ok(())
    }

    async fn get_devices_android(&self) -> Result<Vec<AndroidDevice>> {
        let url = format!("{}/v1/devices/android", self.base_url);

        let response = self
            .client
            .get(url)
            .header(API_KEY_HEADER, api_key_header(&self.api_key))
            .send()
            .await?;
        let response = api_error_adapter(response)
            .await?
            .json::<Vec<AndroidDevice>>()
            .await
            .map_err(|error| ApiError::DeserializationFailure { error })?;

        Ok(response)
    }

    async fn get_download_config(&self, run_id: &str) -> Result<Option<DownloadConfig>> {
        let url = format!("{}/v2/artifact/{}/download-config", self.base_url, run_id);
        let response = self
            .client
            .get(&url)
            .header(API_KEY_HEADER, api_key_header(&self.api_key))
            .send()
            .await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = api_error_adapter(response).await?;
        let config = response
            .json::<DownloadConfig>()
            .await
            .map_err(|error| ApiError::DeserializationFailure { error })?;
        // The storage's temporary credentials, so that whatever quotes them later is redacted.
        // The access key ID too: not secret alone, but issued to this client only, and redacted
        // already as the `X-Amz-Credential` of presigned URLs.
        let credentials = &config.credentials;
        secrets::register(&credentials.access_key_id);
        secrets::register(&credentials.secret_access_key);
        secrets::register(&credentials.session_token);
        Ok(Some(config))
    }
}

fn vec_to_hashmap(
    vec: Option<Vec<String>>,
) -> Result<Option<HashMap<String, String>>, EnvArgError> {
    match vec {
        Some(args) => {
            let mut map = HashMap::new();
            for arg in args {
                let key_value: Vec<&str> = arg.splitn(2, '=').collect();
                if key_value.len() == 2 {
                    let key = key_value[0];
                    let value = key_value
                        .get(1)
                        .map(|val| val.to_string())
                        .unwrap_or("".to_string());
                    if value.is_empty() {
                        return Err(EnvArgError::MissingValue {
                            env_arg: arg.clone(),
                        });
                    }
                    map.insert(key.to_string(), value.to_string());
                } else {
                    return Err(EnvArgError::InvalidKeyValue {
                        env_arg: arg.clone(),
                    });
                }
            }
            Ok(Some(map))
        }
        None => Ok(None),
    }
}

async fn api_error_adapter(response: reqwest::Response) -> Result<reqwest::Response> {
    match response.error_for_status_ref() {
        Ok(_) if response.status().is_success() => Ok(response),
        // Neither a success nor an error to reqwest: a redirect, which this client doesn't follow.
        Ok(_) => Err(redirected(&response).into()),
        Err(error) => {
            //Strip sensitive information
            let error = error.without_url();
            let body = response.text().await.map_err(reqwest::Error::without_url)?;
            if let Some(status_code) = error.status() {
                match status_code {
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                        if let Ok(rapi_error) = serde_json::from_str::<RapiError>(&body) {
                            Err(ApiError::InvalidAuthenticationToken {
                                code: rapi_error.code,
                                message: rapi_error.message,
                            }
                            .into())
                        } else {
                            Err(ApiError::GenericInvalidAuthenticationToken { error }.into())
                        }
                    }
                    _ => Err(ApiError::RequestFailedWithCode {
                        status_code,
                        error,
                        body,
                    }
                    .into()),
                }
            } else {
                Err(ApiError::RequestFailed { error }.into())
            }
        }
    }
}

/// The error for a redirect from the API: not followed, as the API key in its header would go
/// along. Its target is shown without its query, fragment and userinfo, which can hold credentials.
fn redirected(response: &Response) -> ApiError {
    let location = response.headers().get(LOCATION);
    let location = location.and_then(|location| location.to_str().ok());
    let target = location.and_then(|location| response.url().join(location).ok());
    let location = target.map(|mut target| {
        target.set_query(None);
        target.set_fragment(None);
        let _ = target.set_username("");
        let _ = target.set_password(None);
        target.to_string()
    });
    ApiError::Redirected { location }
}

/// `response`, or when it's the API's 302 for the download of an artifact, the response of its
/// target in the storage, another host, requested without the API key: the only redirect
/// followed. A target with the API key in it, or a storage answering with another redirect, is
/// an error.
async fn followed_to_storage(
    client: &Client,
    response: Response,
    api_key: &str,
) -> Result<Response> {
    if response.status() != StatusCode::FOUND {
        return Ok(response);
    }
    let location = response.headers().get(LOCATION);
    let location = location.and_then(|location| location.to_str().ok());
    let Some(target) = location.and_then(|location| response.url().join(location).ok()) else {
        bail!("The API redirected the download of an artifact without saying where to");
    };
    if carries_api_key(&target, api_key) {
        bail!("The API redirected the download of an artifact to a URL with the API key");
    }
    let response = client.get(target).send().await?;
    if response.status().is_redirection() {
        bail!("The storage answered the download of an artifact with a redirect");
    }
    Ok(response)
}

/// Whether `url` has `api_key` anywhere in it: in its path, the names and values of its query,
/// its fragment or its userinfo; as is, percent-encoded or form-encoded.
fn carries_api_key(url: &Url, api_key: &str) -> bool {
    if api_key.is_empty() {
        return false;
    }
    // The whole URL as is and percent-decoded, and the query's names and values form-decoded,
    // which also reads a `+` as a space.
    let whole = [
        Cow::Borrowed(url.as_str()),
        Cow::Owned(percent_decoded(url.as_str())),
    ];
    let query = url.query_pairs().flat_map(|(name, value)| [name, value]);
    whole
        .into_iter()
        .chain(query)
        .any(|part| part.contains(api_key))
}

/// `text` with its `%XX` escapes decoded, read as UTF-8.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        let escaped = bytes
            .get(i + 1..i + 3)
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit));
        match escaped.filter(|_| byte == b'%') {
            Some(hex) => {
                let digit = |digit: u8| (digit as char).to_digit(16).unwrap_or_default() as u8;
                decoded.push(digit(hex[0]) << 4 | digit(hex[1]));
                i += 3;
            }
            None => {
                decoded.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn retryable_io_error(error: &std::io::Error) -> bool {
    match error.kind() {
        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted => true,
        _ => false,
    }
}

fn get_source_error_type<T: std::error::Error + 'static>(
    err: &dyn std::error::Error,
) -> Option<&T> {
    let mut source = err.source();

    while let Some(err) = source {
        if let Some(err) = err.downcast_ref::<T>() {
            return Some(err);
        }

        source = err.source();
    }
    None
}

async fn upload_to_s3(
    client: &Client,
    base_url_with_params: String,
    api_key: String,
    file_path: PathBuf,
    no_progress_bar: bool,
) -> Result<String> {
    // Extract filename from PathBuf
    let file_name = file_path
        .file_name()
        .map(|val| val.to_string_lossy().to_string())
        .ok_or(InputError::InvalidFileName {
            path: file_path.clone(),
        })?;

    // Request upload URL
    let url = format!("{}/v2/upload/presigned-url", base_url_with_params);

    let request_body = UploadRequest {
        filename: file_name.to_string(),
    };
    let upload_url_response = client
        .post(url)
        .header(API_KEY_HEADER, api_key_header(&api_key))
        .json(&request_body)
        .send()
        .await?;
    let upload_url_response = api_error_adapter(upload_url_response)
        .await?
        .json::<UploadUrlResponse>()
        .await
        .map_err(|error| ApiError::DeserializationFailure { error })?;

    // Progress stuff
    let mut multi_progress: Option<MultiProgress> = if !no_progress_bar {
        Some(MultiProgress::new())
    } else {
        None
    };

    let mut retries = 3;
    while retries > 0 {
        let file = File::open(&file_path)
            .await
            .map_err(|error| InputError::OpenFileFailure {
                path: file_path.clone(),
                error,
            })?;
        let file_total_size = file.metadata().await?.len();
        let mut file_reader = ReaderStream::new(file);
        let file_progress_bar;
        let file_body;
        if !no_progress_bar {
            let sty = ProgressStyle::with_template(
            "{spinner:.blue} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {bytes}/{total_bytes} ({bytes_per_sec}, {eta})"
            )
                .unwrap()
                .progress_chars("#>-");

            let pb = ProgressBar::new(file_total_size);
            pb.enable_steady_tick(Duration::from_millis(80));
            file_progress_bar = multi_progress.as_mut().unwrap().add(pb);
            file_progress_bar.set_style(sty.clone());
            let mut file_progress = 0u64;
            let file_stream = async_stream::stream! {
                while let Some(chunk) = file_reader.next().await {
                    let file_progress_bar = file_progress_bar.clone();
                    if let Ok(chunk) = &chunk {
                        let new = min(file_progress + (chunk.len() as u64), file_total_size);
                        file_progress = new;
                        file_progress_bar.set_position(new);
                        if file_progress >= file_total_size {
                            file_progress_bar.finish_and_clear();
                        }
                    }
                    yield chunk;
                }
            };
            file_body = Body::wrap_stream(file_stream);
        } else {
            file_body = Body::wrap_stream(file_reader);
        }
        let s3_response = client
            .put(upload_url_response.url.clone())
            .header("Content-Length", file_total_size)
            .body(file_body)
            .send()
            .await;

        //Check if it's a retriable IO error
        if let Err(err) = &s3_response {
            if let Some(io_error) = get_source_error_type::<std::io::Error>(err) {
                if retryable_io_error(io_error) {
                    retries -= 1;
                    continue;
                }
            }
        }

        let s3_response = s3_response?;
        if s3_response.status().is_redirection() {
            let status_code = s3_response.status();
            return Err(ApiError::UploadRedirected { status_code }.into());
        }
        api_error_adapter(s3_response).await?;
        break;
    }

    Ok(upload_url_response.file_path.clone())
}

#[derive(Serialize, Deserialize, Debug)]
struct UploadRequest {
    filename: String,
}

#[derive(Serialize, Deserialize, Debug)]
struct UploadUrlResponse {
    file_path: String,
    url: String,
}

#[derive(Serialize, Deserialize, Debug)]
#[skip_serializing_none]
struct CreateRunRequest {
    #[serde(rename = "platform")]
    platform: String,

    #[serde(rename = "s3_test_app_path", default)]
    s3_test_app_path: Option<String>,
    #[serde(rename = "test_app_md5", default)]
    test_app_md5: Option<String>,
    #[serde(rename = "s3_app_path", default)]
    s3_app_path: Option<String>,
    #[serde(rename = "app_md5", default)]
    app_md5: Option<String>,
    #[serde(rename = "flows", default)]
    flows: Option<Vec<String>>,
    #[serde(rename = "analytics_read_only", default)]
    analytics_read_only: Option<bool>,
    #[serde(rename = "profiling", default)]
    profiling: bool,
    #[serde(rename = "mock_location", default)]
    mock_location: bool,
    #[serde(rename = "code_coverage", default)]
    code_coverage: Option<bool>,
    #[serde(rename = "concurrency_limit", default)]
    concurrency_limit: Option<u32>,
    #[serde(rename = "country", default)]
    country: Option<String>,
    #[serde(rename = "device", default)]
    device: Option<String>,
    #[serde(rename = "filtering_configuration", default)]
    filtering_configuration: Option<String>,
    #[serde(rename = "flavor", default)]
    flavor: Option<String>,
    #[serde(rename = "isolated", default)]
    isolated: Option<bool>,
    #[serde(rename = "language", default)]
    language: Option<String>,
    #[serde(rename = "link", default)]
    link: Option<String>,
    #[serde(rename = "name", default)]
    name: Option<String>,
    #[serde(rename = "branch", default)]
    branch: Option<String>,
    #[serde(rename = "os_version", default)]
    os_version: Option<String>,
    #[serde(rename = "project", default)]
    project: Option<String>,
    #[serde(rename = "pull_file_config", default)]
    pull_file_config: Option<String>,
    #[serde(rename = "retry_quota_test_preventive", default)]
    retry_quota_test_preventive: Option<u32>,
    #[serde(rename = "retry_quota_test_reactive", default)]
    retry_quota_test_reactive: Option<u32>,
    #[serde(rename = "retry_quota_test_uncompleted", default)]
    retry_quota_test_uncompleted: Option<u32>,
    #[serde(rename = "system_image", default)]
    system_image: Option<String>,
    #[serde(rename = "arch", default)]
    arch: Option<String>,
    #[serde(rename = "test_timeout_default", default)]
    test_timeout_default: Option<u32>,
    #[serde(rename = "test_timeout_max", default)]
    test_timeout_max: Option<u32>,
    #[serde(rename = "env_args", default)]
    env_args: Option<HashMap<String, String>>,
    #[serde(rename = "test_env_args", default)]
    test_env_args: Option<HashMap<String, String>>,
    #[serde(rename = "bundles", default)]
    bundles: Option<Vec<CreateRunBundle>>,
    #[serde(rename = "granted_permission", default)]
    granted_permission: Option<Vec<String>>,
    #[serde(rename = "app_uninstall", default)]
    app_uninstall: Option<bool>,
    #[serde(rename = "front_camera", default)]
    front_camera: Option<String>,
    #[serde(rename = "back_camera", default)]
    back_camera: Option<String>,
    // Left out when not given, so the API's default applies.
    #[serde(
        rename = "screen_recording",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    screen_recording: Option<String>,
}

#[derive(Serialize, Deserialize, Debug)]
struct CreateRunBundle {
    #[serde(rename = "s3_test_app_path")]
    s3_test_app_path: String,
    #[serde(rename = "test_app_md5")]
    test_app_md5: String,

    #[serde(rename = "s3_app_path", skip_serializing_if = "Option::is_none")]
    s3_app_path: Option<String>,
    #[serde(rename = "app_md5", skip_serializing_if = "Option::is_none")]
    app_md5: Option<String>,
}

#[derive(Deserialize)]
pub struct CreateRunResponse {
    #[serde(rename = "run_id")]
    pub run_id: String,
    #[allow(dead_code)]
    #[serde(rename = "status")]
    pub status: String,
}

#[derive(Deserialize)]
pub struct TestRun {
    #[allow(dead_code)]
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "state")]
    pub state: String,
    #[serde(rename = "passed")]
    pub passed: Option<u32>,
    #[serde(rename = "failed")]
    pub failed: Option<u32>,
    #[serde(rename = "ignored")]
    pub ignored: Option<u32>,
    #[serde(rename = "completed", with = "time::serde::iso8601::option")]
    pub completed: Option<OffsetDateTime>,
    #[serde(rename = "total_run_time")]
    pub total_run_time_seconds: Option<f64>,
    #[serde(rename = "error_message")]
    pub error_message: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Artifact {
    #[serde(rename = "id")]
    pub id: String,
    #[allow(dead_code)]
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "is_file")]
    pub is_file: bool,
}

#[derive(Deserialize, Debug, Clone)]
pub struct DownloadConfig {
    pub credentials: TempCredentials,
    pub bucket: String,
    pub endpoint: String,
    pub region: String,
    pub prefix: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Manifest {
    #[allow(dead_code)]
    pub version: u32,
    pub files: Vec<ManifestFile>,
    #[serde(default)]
    pub links: Vec<ManifestLink>,
    pub file_count: u64,
    pub link_count: Option<u64>,
    #[allow(dead_code)]
    pub total_size: u64,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ManifestFile {
    pub key: String,
    #[allow(dead_code)]
    pub size: u64,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ManifestLink {
    pub key: String,
    pub target: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct TempCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: String,
    #[allow(dead_code)]
    pub expiration: String,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct AndroidDevice {
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "manufacturer")]
    pub manufacturer: String,
    #[serde(rename = "width")]
    pub width: u32,
    #[serde(rename = "height")]
    pub height: u32,
    #[serde(rename = "dpi")]
    pub dpi: u32,
}

#[derive(Deserialize, Clone, Debug)]
pub struct RapiError {
    #[serde(rename = "code")]
    pub code: String,
    #[serde(rename = "message")]
    pub message: String,
}

pub(crate) fn decompress_gz_in_place(path: &Path) -> Result<()> {
    let gz_file = std::fs::File::open(path)?;
    let mut decoder = GzDecoder::new(std::io::BufReader::new(gz_file));

    let has_gz_ext = path.extension().and_then(|e| e.to_str()) == Some("gz");
    if has_gz_ext {
        let decompressed_path = path.with_extension("");
        let mut out_file = std::fs::File::create(&decompressed_path)?;
        std::io::copy(&mut decoder, &mut out_file)?;
        std::fs::remove_file(path)?;
    } else {
        let tmp_path = path.with_extension("tmp");
        let mut out_file = std::fs::File::create(&tmp_path)?;
        std::io::copy(&mut decoder, &mut out_file)?;
        drop(out_file);
        std::fs::rename(&tmp_path, path)?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use tempfile::tempdir;

    use crate::mock_api::{MockApi, Reply};

    const API_KEY: &str = "api-test-key-0123456789";
    const GET_RUN: &str = "GET /v1/run/run-1";
    const FINISHED_RUN: &str =
        r#"{"id":"run-1","state":"passed","completed":"2026-11-28T12:00:00Z"}"#;
    const DEVICES: &str = "GET /v1/devices/android";

    /// Asserts that no request to `api` had the API key, or an `api_key` parameter, in its URL.
    fn assert_no_key_in_urls(api: &MockApi) {
        for request in api.requests() {
            let target = &request.target;
            assert!(
                !target.contains("api_key") && !target.contains(API_KEY),
                "{target}"
            );
        }
    }

    #[tokio::test]
    async fn requests_carry_the_api_key_in_the_header_only() {
        let api = MockApi::start([
            (GET_RUN, Reply::json(200, FINISHED_RUN)),
            ("GET /v1/artifact/run-1/", Reply::json(200, "[]")),
            (DEVICES, Reply::json(200, "[]")),
        ])
        .await;
        let client = RapiReqwestClient::new(&api.base_url, API_KEY);

        client.get_run("run-1").await.unwrap();
        client.list_artifact("run-1").await.unwrap();
        client.get_devices_android().await.unwrap();
        // Unknown to this API, as to an older one: none.
        assert!(client.get_download_config("run-1").await.unwrap().is_none());

        assert_eq!(
            api.keyed(API_KEY),
            [
                "GET /v1/run/run-1 header",
                "GET /v1/artifact/run-1/ header",
                "GET /v1/devices/android header",
                "GET /v2/artifact/run-1/download-config header",
            ]
        );
        assert_no_key_in_urls(&api);
    }

    #[tokio::test]
    async fn a_failed_request_is_sent_once_and_a_401_is_the_invalid_token_error() {
        let api = MockApi::start([(GET_RUN, Reply::json(401, r#"{"error":"Can't authorize"}"#))]);
        let api = api.await;
        let client = RapiReqwestClient::new(&api.base_url, API_KEY);

        let error = client.get_run("run-1").await.err().unwrap();

        assert_eq!(
            format!("{error:#}"),
            "Invalid authentication token. Did you supply correct API token?\n\
             error = HTTP status client error (401 Unauthorized)"
        );
        assert_eq!(api.keyed(API_KEY), ["GET /v1/run/run-1 header"]);
        assert_no_key_in_urls(&api);

        let failures = [
            Reply::json(500, ""),
            Reply::json(403, r#"{"error":"Forbidden"}"#),
            Reply::json(404, ""),
            Reply::Disconnect,
        ];
        for failure in failures {
            let api = MockApi::start([(GET_RUN, failure)]).await;
            let client = RapiReqwestClient::new(&api.base_url, API_KEY);

            assert!(client.get_run("run-1").await.is_err());

            assert_eq!(api.keyed(API_KEY), ["GET /v1/run/run-1 header"]);
        }
    }

    /// What follows the target in the error for a redirect from the API.
    const BASE_URL_HINT: &str =
        "; use the canonical HTTPS base URL (e.g. https://cloud.marathonlabs.io/api)";

    #[tokio::test]
    async fn no_redirect_is_followed() {
        let elsewhere = MockApi::start([("GET /elsewhere", Reply::json(200, "[]"))]).await;
        let redirect = Reply::Redirect(302, format!("{}/elsewhere", elsewhere.base_url));
        let api = MockApi::start([(DEVICES, redirect)]).await;
        let client = RapiReqwestClient::new(&api.base_url, API_KEY);

        let error = client.get_devices_android().await.err().unwrap();

        let target = format!("{}/elsewhere", elsewhere.base_url);
        let expected = format!("The API answered with a redirect to {target}{BASE_URL_HINT}");
        assert_eq!(error.to_string(), expected);
        // The API key in the header would have gone along.
        assert_eq!(elsewhere.routes(), Vec::<String>::new());
    }

    /// The error of `get_run` against an API that answers it with `reply`.
    async fn error_of_get_run(reply: Reply) -> String {
        let api = MockApi::start([(GET_RUN, reply)]).await;
        let client = RapiReqwestClient::new(&api.base_url, API_KEY);
        format!("{:#}", client.get_run("run-1").await.err().unwrap())
    }

    #[tokio::test]
    async fn a_redirect_is_reported_with_its_target_without_query_fragment_or_userinfo() {
        let target = "https://user:password@cloud.example/api/v1/run/run-1?api_key=k&x=1#top";
        assert_eq!(
            error_of_get_run(Reply::Redirect(301, target.to_owned())).await,
            format!(
                "The API answered with a redirect to https://cloud.example/api/v1/run/run-1\
                 {BASE_URL_HINT}"
            )
        );

        // A relative target, from the request's URL, and none at all.
        let relative = error_of_get_run(Reply::Redirect(307, "/api/run-1?x=1".to_owned())).await;
        let expected_end = format!("/api/run-1{BASE_URL_HINT}");
        assert!(
            relative.starts_with("The API answered with a redirect to http://127.0.0.1:")
                && relative.ends_with(&expected_end),
            "{relative}"
        );
        assert_eq!(
            error_of_get_run(Reply::json(302, "")).await,
            format!("The API answered with a redirect{BASE_URL_HINT}")
        );
    }

    /// The `run-1/a.txt` artifact.
    fn artifact() -> Artifact {
        Artifact {
            id: "run-1/a.txt".to_owned(),
            name: "a.txt".to_owned(),
            is_file: true,
        }
    }

    #[tokio::test]
    async fn the_download_follows_the_api_s_302_and_no_other_redirect() {
        let storage = MockApi::start([("GET /results/run-1/a.txt", Reply::json(200, "a"))]).await;
        let target = format!("{}/results/run-1/a.txt", storage.base_url);
        let output = tempdir().unwrap();
        for status in [301, 303, 307, 308] {
            let redirect = Reply::Redirect(status, target.clone());
            let api = MockApi::start([("GET /v1/artifact", redirect)]).await;
            let client = RapiReqwestClient::new(&api.base_url, API_KEY);

            let downloaded =
                client.download_artifact(artifact(), output.path().to_owned(), "run-1");
            let error = downloaded.await.err().unwrap().to_string();

            let expected = format!("The API answered with a redirect to {target}{BASE_URL_HINT}");
            assert_eq!(error, expected);
        }
        assert_eq!(storage.routes(), Vec::<String>::new());

        // A storage redirecting in turn.
        let elsewhere = MockApi::start([("GET /elsewhere", Reply::json(200, "a"))]).await;
        let onwards = Reply::Redirect(302, format!("{}/elsewhere", elsewhere.base_url));
        let storage = MockApi::start([("GET /results/run-1/a.txt", onwards)]).await;
        let target = format!("{}/results/run-1/a.txt", storage.base_url);
        let api = MockApi::start([("GET /v1/artifact", Reply::Redirect(302, target))]).await;
        let client = RapiReqwestClient::new(&api.base_url, API_KEY);

        let downloaded = client.download_artifact(artifact(), output.path().to_owned(), "run-1");
        let error = downloaded.await.err().unwrap().to_string();

        assert_eq!(
            error,
            "The storage answered the download of an artifact with a redirect"
        );
        assert_eq!(elsewhere.routes(), Vec::<String>::new());
    }

    #[test]
    fn the_api_key_is_found_anywhere_in_a_url_in_any_form() {
        let key = "dlKey0123456789abcdefghij";
        // `dl` percent-encoded.
        let encoded = "%64%6CKey0123456789abcdefghij";
        let urls = [
            format!("https://storage.example/results/{key}/a.txt"),
            format!("https://storage.example/results/{encoded}/a.txt"),
            format!("https://storage.example/a.txt?{key}=1"),
            format!("https://storage.example/a.txt?x=prefix{key}suffix"),
            format!("https://storage.example/a.txt?x={encoded}"),
            format!("https://storage.example/a.txt#{key}"),
            format!("https://storage.example/a.txt#{encoded}"),
            format!("https://{key}@storage.example/a.txt"),
            format!("https://user:{encoded}@storage.example/a.txt"),
        ];
        for url in urls {
            assert!(carries_api_key(&Url::parse(&url).unwrap(), key), "{url}");
        }

        // Form-encoded, a `+` standing for a space, which only a form's decoding reads so.
        let form_encoded = Url::parse("https://storage.example/a.txt?x=dl+key%2F0123").unwrap();
        assert!(carries_api_key(&form_encoded, "dl key/0123"));

        let presigned = "https://storage.example/results/run-1/a.txt?X-Amz-Signature=0f1e";
        assert!(!carries_api_key(&Url::parse(presigned).unwrap(), key));
        assert!(!carries_api_key(&Url::parse(presigned).unwrap(), ""));
    }

    #[tokio::test]
    async fn the_download_isn_t_redirected_to_a_url_with_the_api_key() {
        let storage = MockApi::start([]).await;
        // The API key with its first character percent-encoded, in the path.
        let encoded = format!("%{:02X}{}", API_KEY.as_bytes()[0], &API_KEY[1..]);
        let target = format!("{}/results/{encoded}/a.txt", storage.base_url);
        let api = MockApi::start([("GET /v1/artifact", Reply::Redirect(302, target))]).await;
        let client = RapiReqwestClient::new(&api.base_url, API_KEY);
        let output = tempdir().unwrap();

        let downloaded = client.download_artifact(artifact(), output.path().to_owned(), "run-1");
        let error = downloaded.await.err().unwrap().to_string();

        assert_eq!(
            error,
            "The API redirected the download of an artifact to a URL with the API key"
        );
        assert_eq!(storage.routes(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn an_artifact_is_downloaded_from_where_the_api_redirects_without_the_api_key() {
        let storage = MockApi::start([("GET /results/run-1/a.txt", Reply::json(200, "a"))]).await;
        let target = format!(
            "{}/results/run-1/a.txt?X-Amz-Signature=0f1e",
            storage.base_url
        );
        let api = MockApi::start([("GET /v1/artifact", Reply::Redirect(302, target))]).await;
        let client = RapiReqwestClient::new(&api.base_url, API_KEY);
        let artifact = Artifact {
            id: "run-1/a.txt".to_owned(),
            name: "a.txt".to_owned(),
            is_file: true,
        };
        let output = tempdir().unwrap();

        let downloaded = client.download_artifact(artifact, output.path().to_owned(), "run-1");
        downloaded.await.unwrap();

        let content = std::fs::read_to_string(output.path().join("a.txt")).unwrap();
        assert_eq!(content, "a");
        assert_eq!(api.keyed(API_KEY), ["GET /v1/artifact header"]);
        assert_eq!(storage.keyed(API_KEY), ["GET /results/run-1/a.txt none"]);
        assert_no_key_in_urls(&api);
        assert_no_key_in_urls(&storage);
    }

    #[tokio::test]
    async fn the_artifacts_of_a_run_are_listed_with_a_slash_after_its_id() {
        let directory = r#"[{"id":"run-1/logs/","name":"logs","is_file":false}]"#;
        let api = MockApi::start([
            ("GET /v1/artifact/run-1/", Reply::json(200, directory)),
            ("GET /v1/artifact/run-1/logs/", Reply::json(200, "[]")),
        ])
        .await;
        let client = RapiReqwestClient::new(&api.base_url, API_KEY);

        let listed = client.list_artifact("run-1").await.unwrap();
        client.list_artifact(&listed[0].id).await.unwrap();

        assert_eq!(
            api.routes(),
            ["GET /v1/artifact/run-1/", "GET /v1/artifact/run-1/logs/"]
        );
    }

    #[test]
    fn the_api_key_header_is_sensitive_and_empty_for_a_key_it_cant_hold() {
        let header = api_key_header(API_KEY);
        assert_eq!(header, API_KEY);
        assert!(header.is_sensitive());

        let header = api_key_header("api-test-key\r\n");
        assert_eq!(header, "");
        assert!(header.is_sensitive());
    }

    #[test]
    fn test_vec_to_hashmap_valid_input() {
        let input = Some(vec![
            "KEY1=VALUE1".to_string(),
            "KEY2=VALUE2".to_string(),
            "KEY3=VALUE3".to_string(),
        ]);
        let mut expected = HashMap::new();
        expected.insert("KEY1".to_string(), "VALUE1".to_string());
        expected.insert("KEY2".to_string(), "VALUE2".to_string());
        expected.insert("KEY3".to_string(), "VALUE3".to_string());

        let result = vec_to_hashmap(input);

        assert_eq!(result, Ok(Some(expected)));
    }

    #[test]
    fn test_vec_to_hashmap_missing_value() {
        let input = Some(vec!["KEY1=VALUE1".to_string(), "KEY2=".to_string()]);

        let result = vec_to_hashmap(input);

        assert_eq!(
            result,
            Err(EnvArgError::MissingValue {
                env_arg: "KEY2=".to_string()
            })
        );
    }

    #[test]
    fn test_vec_to_hashmap_invalid_key_value() {
        let input = Some(vec!["KEY1=VALUE1".to_string(), "KEY2".to_string()]);

        let result = vec_to_hashmap(input);

        assert_eq!(
            result,
            Err(EnvArgError::InvalidKeyValue {
                env_arg: "KEY2".to_string()
            })
        );
    }

    #[test]
    fn test_vec_to_hashmap_none_input() {
        let input = None;

        let result = vec_to_hashmap(input);

        assert_eq!(result, Ok(None));
    }

    #[test]
    fn test_vec_to_hashmap_empty_vector() {
        let input = Some(vec![]);

        let result = vec_to_hashmap(input);

        assert_eq!(result, Ok(Some(HashMap::new())));
    }
}
