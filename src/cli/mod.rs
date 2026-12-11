mod android;
mod ios;
pub mod maestro;
pub mod model;
mod validate;

use anyhow::Result;
use clap::CommandFactory;
use clap::{Args, Parser, Subcommand};
use std::{io::Write, path::PathBuf};

use crate::cli::model::{BatchIsolation, ScreenRecording};
use crate::errors::default_error_handler;
use crate::interactor::{DownloadArtifactsInteractor, GetDeviceCatalogInteractor};
use crate::secrets::{self, RedactingLogger};

#[derive(Parser)]
#[command(
    name = "marathon-cloud",
    about = "Marathon Cloud command-line interface",
    long_about = None,
    author,
    version,
    about,
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
    #[command(flatten)]
    verbose: clap_verbosity_flag::Verbosity,
}

impl Cli {
    pub async fn run() -> Result<()> {
        secrets::redact_panics();
        let cli = Cli::parse();
        // `with_level` replaces the level that `env` read from `RUST_LOG`, which so has never had
        // an effect. Kept as is for now; to be fixed separately.
        let logger = simple_logger::SimpleLogger::new()
            .env()
            .with_level(cli.verbose.log_level_filter());
        // What `SimpleLogger::init` does, with the logger wrapped to redact what it writes.
        #[cfg(windows)]
        simple_logger::set_up_windows_color_terminal();
        log::set_max_level(logger.max_level());
        log::set_logger(Box::leak(Box::new(RedactingLogger(logger)))).unwrap();

        let result = cli.dispatch(&mut std::io::stderr()).await;
        ::std::process::exit(exit_code(result, &mut std::io::stderr().lock()))
    }

    /// Runs the command. `download` reports its own error, on `stderr`.
    async fn dispatch(self, stderr: &mut dyn Write) -> Result<bool> {
        match self.command {
            Some(Commands::Run(args)) => {
                let run_cmd = args.command;
                match run_cmd {
                    RunCommands::Android {
                        application,
                        test_application,
                        os_version,
                        system_image,
                        arch,
                        device,
                        common,
                        api_args,
                        flavor,
                        instrumentation_arg,
                        retry_args,
                        analytics_args,
                        pull_files,
                        application_bundle,
                        library_bundle,
                        profiling_args,
                        mock_location,
                        front_camera,
                        back_camera,
                    } => {
                        android::run(
                            application,
                            test_application,
                            os_version,
                            system_image,
                            arch,
                            device,
                            common,
                            api_args,
                            flavor,
                            instrumentation_arg,
                            retry_args,
                            analytics_args,
                            profiling_args,
                            pull_files,
                            application_bundle,
                            library_bundle,
                            mock_location,
                            front_camera,
                            back_camera,
                        )
                        .await
                    }
                    RunCommands::iOS {
                        application,
                        test_application,
                        os_version,
                        device,
                        xcode_version,
                        common,
                        api_args,
                        xctestrun_env,
                        xctestrun_test_env,
                        xctestplan_filter_file,
                        xctestplan_target_name,
                        retry_args,
                        analytics_args,
                        test_timeout_default,
                        test_timeout_max,
                        granted_permission,
                        batch_isolation,
                    } => {
                        ios::run(
                            application,
                            test_application,
                            os_version,
                            device,
                            xcode_version,
                            common,
                            api_args,
                            xctestrun_env,
                            xctestrun_test_env,
                            xctestplan_filter_file,
                            xctestplan_target_name,
                            retry_args,
                            analytics_args,
                            test_timeout_default,
                            test_timeout_max,
                            granted_permission,
                            batch_isolation,
                        )
                        .await
                    }
                    RunCommands::Maestro { command } => match command {
                        MaestroRunCommands::iOS {
                            application,
                            test_application,
                            os_version,
                            device,
                            xcode_version,
                            common,
                            api_args,
                            retry_args,
                            analytics_args,
                            maestro_env,
                            flow,
                        } => {
                            ios::maestro::run(
                                application,
                                test_application,
                                flow,
                                os_version,
                                device,
                                xcode_version,
                                common,
                                api_args,
                                maestro_env,
                                retry_args,
                                analytics_args,
                            )
                            .await
                        }
                        MaestroRunCommands::Android {
                            application,
                            test_application,
                            os_version,
                            arch,
                            device,
                            common,
                            api_args,
                            retry_args,
                            analytics_args,
                            maestro_env,
                            flow,
                        } => {
                            android::maestro::run(
                                application,
                                test_application,
                                flow,
                                os_version,
                                arch,
                                device,
                                common,
                                api_args,
                                maestro_env,
                                retry_args,
                                analytics_args,
                            )
                            .await
                        }
                    },
                }
            }
            Some(Commands::Download(args)) => download(args, stderr).await,
            Some(Commands::Devices(args)) => {
                let run_cmd = args.command;
                let interactor = GetDeviceCatalogInteractor {};
                match run_cmd {
                    DevicesCommands::Android {
                        api_args,
                        progress_args,
                    } => {
                        let listed = interactor
                            .execute(
                                &api_args.base_url,
                                &api_args.api_key,
                                &model::Platform::Android,
                                progress_args.no_progress_bars,
                            )
                            .await;
                        // Reported like `download`'s, with the exit code as before: 0.
                        if let Err(error) = listed {
                            default_error_handler(error.into(), stderr);
                        }
                    }
                }
                Ok(true)
            }
            Some(Commands::Completions { shell }) => {
                let mut app = Self::command();
                let bin_name = app.get_name().to_string();
                clap_complete::generate(shell, &mut app, bin_name, &mut std::io::stdout());
                Ok(true)
            }
            None => Ok(true),
        }
    }
}

/// Prints the error of a failed command, and returns the command's exit code.
fn exit_code(result: Result<bool>, stderr: &mut dyn Write) -> i32 {
    match result {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error) => {
            default_error_handler(error.into(), stderr);
            1
        }
    }
}

/// Runs `download`. Its error is reported on `stderr` like any command's, but `download` still
/// succeeds: its exit code stays 0.
async fn download(args: DownloadArgs, stderr: &mut dyn Write) -> Result<bool> {
    let downloaded = DownloadArtifactsInteractor {}
        .execute(
            &args.api_args.base_url,
            &args.api_args.api_key,
            &args.id,
            args.wait,
            &args.output,
            args.glob,
            args.progress_args.no_progress_bars,
        )
        .await;
    if let Err(error) = downloaded {
        default_error_handler(error.into(), stderr);
    }
    Ok(true)
}

#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Commands {
    #[clap(about = "Submit a test run")]
    Run(RunArgs),
    #[clap(about = "Get supported devices")]
    Devices(DevicesArgs),
    #[clap(about = "Download artifacts from a previous test run")]
    Download(DownloadArgs),
    #[clap(about = "Output shell completion code for the specified shell (bash, zsh, fish)")]
    Completions { shell: clap_complete::Shell },
}

#[derive(Debug, clap::Parser)]
#[command(args_conflicts_with_subcommands = true)]
struct RunArgs {
    #[command(subcommand)]
    command: RunCommands,
}

/// Options valid for any subcommand.
#[derive(Debug, Clone, clap::Args)]
struct CommonRunArgs {
    #[arg(short, long, help = "Output folder for test run results")]
    output: Option<PathBuf>,

    #[arg(long, help = "Run each test in isolation, i.e. isolated batching.")]
    isolated: Option<bool>,

    #[arg(
        long,
        help = "Test filters supplied as a YAML file following the schema at https://docs.marathonlabs.io/runner/configuration/filtering/#filtering-logic. 
For iOS see also https://docs.marathonlabs.io/runner/next/ios#test-plans.
Please be aware that if you use the 'annotation' filter type on Android, you should add the 'com.malinskiy.adam:android-junit4-test-annotation-producer:<version>' test dependency to parse custom test annotations."
    )]
    filter_file: Option<PathBuf>,

    #[arg(
        long,
        help = "Wait for test run to finish if true, exits after triggering a run if false"
    )]
    wait: Option<bool>,

    #[arg(
        long,
        help = "Name for run, for example it could be description of commit"
    )]
    name: Option<String>,

    #[arg(
        long,
        help = "Optional link, for example it could be a link to source control commit or CI run"
    )]
    link: Option<String>,

    #[arg(
        long,
        help = "Branch for run, for example it could be git branch like develop or feature/about-screen"
    )]
    branch: Option<String>,

    #[arg(
        long,
        help = "When tests fail and this option is true then cli will exit with code 0. By default, cli will exit with code 1 in case of test failures and 0 for passing tests"
    )]
    ignore_test_failures: Option<bool>,

    #[arg(
        long,
        help = "Collect code coverage if true. Requires setup external to Marathon Cloud, e.g. build flags, jacoco jar added to classpath, etc"
    )]
    code_coverage: Option<bool>,

    #[command(flatten)]
    progress_args: ProgressArgs,

    #[command(flatten)]
    result_file_args: ResultFileArgs,

    #[arg(
        long,
        help = "Limit maximum number of concurrent devices. 
Warning: Using this argument may BREAK the 15-minute run promise!"
    )]
    concurrency_limit: Option<u32>,

    #[arg(long, help = "The unique identifier (slug) for the project")]
    project: Option<String>,

    #[arg(
        long,
        value_enum,
        help = "Which test recordings to keep [default: on-failure]. always pulls and uploads \
every test's recording, which makes runs longer and uses more storage"
    )]
    screen_recording: Option<ScreenRecording>,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct DownloadArgs {
    #[arg(short, long, help = "Output folder for test run results")]
    output: PathBuf,

    #[arg(long, help = "Test run id")]
    id: String,

    #[arg(
        long,
        default_value_t = true,
        help = "Wait for test run to finish if true, exits immediately if false"
    )]
    wait: bool,

    #[arg(
        long,
        help = "Only files matching this glob will be downloaded, i.e. 'tests/**' will download only the JUnit xml files"
    )]
    glob: Option<String>,

    #[command(flatten)]
    api_args: ApiArgs,

    #[command(flatten)]
    progress_args: ProgressArgs,

    #[command(flatten)]
    result_file_args: ResultFileArgs,
}

#[derive(Debug, clap::Parser)]
#[command(args_conflicts_with_subcommands = true)]
struct DevicesArgs {
    #[command(subcommand)]
    command: DevicesCommands,
}

#[derive(Debug, Subcommand)]
enum DevicesCommands {
    #[clap(about = "Print supported Android devices")]
    Android {
        #[command(flatten)]
        api_args: ApiArgs,
        #[command(flatten)]
        progress_args: ProgressArgs,
    },
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct ApiArgs {
    #[arg(long, env("MARATHON_CLOUD_API_KEY"), help = "Marathon Cloud API key")]
    api_key: String,

    #[arg(
        long,
        default_value = "https://cloud.marathonlabs.io/api",
        help = "Base url for Marathon Cloud API"
    )]
    base_url: String,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct RetryArgs {
    #[arg(
        long,
        conflicts_with = "no_retries",
        help = "Number of allowed uncompleted executions per test"
    )]
    retry_quota_test_uncompleted: Option<u32>,
    #[arg(
        long,
        conflicts_with = "no_retries",
        help = "Number of allowed preventive retries per test"
    )]
    retry_quota_test_preventive: Option<u32>,
    #[arg(
        long,
        conflicts_with = "no_retries",
        help = "Number of allowed reactive retries per test"
    )]
    retry_quota_test_reactive: Option<u32>,

    #[arg(long, default_value_t = false, help = "Disable all retries")]
    no_retries: bool,
}

impl RetryArgs {
    fn new(
        retry_quota_test_uncompleted: Option<u32>,
        retry_quota_test_preventive: Option<u32>,
        retry_quota_test_reactive: Option<u32>,
    ) -> Self {
        Self {
            retry_quota_test_uncompleted,
            retry_quota_test_preventive,
            retry_quota_test_reactive,
            no_retries: false,
        }
    }
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct AnalyticsArgs {
    #[arg(
        long,
        help = "If true then test run will not affect any statistical measurements"
    )]
    analytics_read_only: Option<bool>,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
struct ProfilingArgs {
    #[arg(long, default_value_t = false, help = "Profile tests")]
    profiling: bool,
}

#[derive(Debug, Args, Clone)]
#[command(args_conflicts_with_subcommands = true)]
struct ProgressArgs {
    #[arg(long, default_value_t = false, help = "Disable animated progress bars")]
    no_progress_bars: bool,
}

#[derive(Debug, Args, Clone)]
#[command(args_conflicts_with_subcommands = true)]
struct ResultFileArgs {
    #[arg(
        long,
        help = "Result file path in a machine-readable format. You can specify the format via extension [yaml,json]"
    )]
    result_file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum RunCommands {
    #[clap(about = "Run tests for Android")]
    Android {
        #[arg(
            short,
            long,
            help = "application filepath, example: /home/user/workspace/sample.apk"
        )]
        application: Option<PathBuf>,

        #[arg(
            short,
            long,
            help = "test application filepath, example: /home/user/workspace/testSample.apk"
        )]
        test_application: Option<PathBuf>,

        #[arg(value_enum, long, help = "OS version")]
        os_version: Option<android::OsVersion>,

        #[arg(value_enum, long, help = "Runtime system image")]
        system_image: Option<android::SystemImage>,

        #[arg(value_enum, long, help = "Target architecture: amd64 or arm64")]
        arch: Option<android::Arch>,

        #[arg(
            value_enum,
            long,
            help = "Device type id. Use `marathon-cloud devices android` to get a list of supported devices"
        )]
        device: Option<String>,

        #[arg(value_enum, long, help = "Test flavor")]
        flavor: Option<android::Flavor>,

        #[command(flatten)]
        common: CommonRunArgs,

        #[command(flatten)]
        api_args: ApiArgs,

        #[command(flatten)]
        retry_args: RetryArgs,

        #[command(flatten)]
        analytics_args: AnalyticsArgs,

        #[command(flatten)]
        profiling_args: ProfilingArgs,

        #[arg(long, help = "Instrumentation arguments, example: FOO=BAR")]
        instrumentation_arg: Option<Vec<String>>,

        #[arg(
            long,
            help = "Pull files from devices after the test run. 
The format is 'ROOT:PATH' where ROOT is one of [EXTERNAL_STORAGE, APP_DATA] and PATH is a relative path to the target file or directory. 
Example: 'EXTERNAL_STORAGE:Documents/some-results', 'APP_DATA:files/my_folder/some_file.txt'. 
Note: Files with the same name and path from different devices may overwrite each other."
        )]
        pull_files: Option<Vec<String>>,

        #[arg(
            long,
            conflicts_with_all = &["application", "test_application"],
            help = "Application bundle containing the application apk and test application apk.
The format is '<app_apk_path>,<test_apk_path>'. The delimeter is a comma.
Example: '--application-bundle apks/feature1-app-debug.apk,apks/feature1-app-debug-androidTest.apk --application-bundle apks/feature2-app-debug.apk,apks/feature2-app-debug-androidTest.apk'"
        )]
        application_bundle: Option<Vec<String>>,

        #[arg(
            long,
            conflicts_with_all = &["application", "test_application"],
            help = "Library bundle containing the library test apk. Library testing requires only Test APK.
The format is '<test_apk_path>'.
Example: '--library-bundle apks/library1-debug-androidTest.apk --library-bundle apks/library2-debug-androidTest.apk'"
        )]
        library_bundle: Option<Vec<PathBuf>>,

        #[arg(
            long,
            default_value_t = false,
            help = "Allow mock location access for application"
        )]
        mock_location: bool,

        #[arg(
            value_enum,
            long,
            help = "Front camera mode. Only supported with google_apis or google_apis_playstore system images"
        )]
        front_camera: Option<android::FrontCamera>,

        #[arg(
            value_enum,
            long,
            help = "Back camera mode. Only supported with google_apis or google_apis_playstore system images"
        )]
        back_camera: Option<android::BackCamera>,
    },
    #[allow(non_camel_case_types)]
    #[command(name = "ios")]
    #[clap(about = "Run tests for iOS")]
    iOS {
        #[arg(
            short,
            long,
            help = "application filepath, example: /home/user/workspace/sample.zip"
        )]
        application: PathBuf,

        #[arg(
            short,
            long,
            help = "test application filepath, example: /home/user/workspace/sampleUITests-Runner.zip"
        )]
        test_application: PathBuf,

        #[arg(value_enum, long, help = "iOS runtime version")]
        os_version: Option<ios::OsVersion>,

        #[arg(value_enum, long, help = "Device type")]
        device: Option<ios::IosDevice>,

        #[arg(value_enum, long, hide = true, help = "Xcode version")]
        xcode_version: Option<ios::XcodeVersion>,

        #[command(flatten)]
        common: CommonRunArgs,

        #[command(flatten)]
        api_args: ApiArgs,

        #[command(flatten)]
        retry_args: RetryArgs,

        #[command(flatten)]
        analytics_args: AnalyticsArgs,

        #[arg(
            value_enum,
            long,
            help = "Batch isolation mode. Use app uninstall if you want to uninstall app between test batches"
        )]
        batch_isolation: Option<BatchIsolation>,

        #[arg(
            long,
            help = "xctestrun environment variable (EnvironmentVariables item), example FOO=BAR"
        )]
        xctestrun_env: Option<Vec<String>>,

        #[arg(
            long,
            help = "xctestrun testing environment variable (TestingEnvironmentVariables item), example FOO=BAR"
        )]
        xctestrun_test_env: Option<Vec<String>>,

        #[arg(long, help = "Test filters supplied as .xctestplan file")]
        xctestplan_filter_file: Option<PathBuf>,

        #[arg(long, help = "Target name to use for test filtering in .xctestplan")]
        xctestplan_target_name: Option<String>,

        #[arg(
            long,
            default_value = "300",
            help = "Default timeout for each test in seconds"
        )]
        test_timeout_default: Option<u32>,

        #[arg(
            long,
            help = "Maximum test timeout in seconds, overriding all other test timeout settings"
        )]
        test_timeout_max: Option<u32>,

        #[arg(
            long,
            help = "Grant permission to application.
Important: Granting is conducted before each test batch (not each test). If you need to grant before each test, please use --isolated mode.
Available permissions: calendar, contacts-limited, contacts, location, location-always, photos-add, photos, media-library, microphone, motion, reminders, siri."
        )]
        granted_permission: Option<Vec<String>>,
    },

    #[clap(about = "Run maestro tests")]
    Maestro {
        #[command(subcommand)]
        command: MaestroRunCommands,
    },
}

#[derive(Debug, Subcommand)]
enum MaestroRunCommands {
    #[allow(non_camel_case_types)]
    #[command(name = "ios")]
    #[clap(about = "Run maestro tests using iOS")]
    iOS {
        #[arg(
            short,
            long,
            help = "application filepath, example: /home/user/workspace/sample.zip"
        )]
        application: PathBuf,

        #[arg(
            short,
            long,
            help = "test application filepath (a folder with maestro flows), for example: /home/user/workspace/flows"
        )]
        test_application: PathBuf,

        #[arg(value_enum, long, help = "iOS runtime version")]
        os_version: Option<ios::OsVersion>,

        #[arg(value_enum, long, help = "Device type")]
        device: Option<ios::IosDevice>,

        #[arg(value_enum, long, hide = true, help = "Xcode version")]
        xcode_version: Option<ios::XcodeVersion>,

        #[command(flatten)]
        common: CommonRunArgs,

        #[command(flatten)]
        api_args: ApiArgs,

        #[command(flatten)]
        retry_args: RetryArgs,

        #[command(flatten)]
        analytics_args: AnalyticsArgs,

        #[arg(
            long,
            help = "maestro environment variable, example MAESTRO_APP_ID=com.example"
        )]
        maestro_env: Option<Vec<String>>,

        flow: Vec<String>,
    },
    #[allow(non_camel_case_types)]
    #[command(name = "android")]
    #[clap(about = "Run maestro tests using Android")]
    Android {
        #[arg(
            short,
            long,
            help = "application filepath, example: /home/user/workspace/sample.apk"
        )]
        application: PathBuf,

        #[arg(
            short,
            long,
            help = "test application filepath (a folder with maestro flows), for example: /home/user/workspace/flows"
        )]
        test_application: PathBuf,

        #[arg(value_enum, long, help = "OS version")]
        os_version: Option<android::OsVersion>,

        #[arg(value_enum, long, help = "Target architecture: amd64 or arm64")]
        arch: Option<android::Arch>,

        #[arg(
            value_enum,
            long,
            help = "Device type id. Use `marathon-cloud devices android` to get a list of supported devices"
        )]
        device: Option<String>,

        #[command(flatten)]
        common: CommonRunArgs,

        #[command(flatten)]
        api_args: ApiArgs,

        #[command(flatten)]
        retry_args: RetryArgs,

        #[command(flatten)]
        analytics_args: AnalyticsArgs,

        #[arg(
            long,
            help = "maestro environment variable, example MAESTRO_APP_ID=com.example"
        )]
        maestro_env: Option<Vec<String>>,

        flow: Vec<String>,
    },
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::{
        mock_api::{MockApi, Reply},
        secrets::REDACTED,
    };

    const FINISHED_RUN: &str =
        r#"{"id":"run-1","state":"passed","completed":"2026-11-28T12:00:00Z"}"#;
    /// An API key with characters that a URL's query encodes.
    const API_KEY: &str = "mc-test-key/0123+4567=89abcdef";
    /// The same, URL-encoded, as an echo of a URL can quote it.
    const API_KEY_ENCODED: &str = "mc-test-key%2F0123%2B4567%3D89abcdef";
    /// Shaped like a JWT, but never obtained.
    const SOME_JWT: &str = "eyJhbGciOiJub25lIn0.eyJzdWIiOiJlY2hvIn0.";

    /// Runs `marathon-cloud` with `args` as `main` does, without exiting; returns the exit code
    /// and what it printed on stderr.
    async fn marathon_cloud(args: &[&str]) -> (i32, String) {
        let cli = Cli::try_parse_from(["marathon-cloud"].iter().chain(args)).unwrap();
        let mut stderr = Vec::new();
        let result = cli.dispatch(&mut stderr).await;
        let code = exit_code(result, &mut stderr);
        let stderr = String::from_utf8(stderr).unwrap();
        (code, console::strip_ansi_codes(&stderr).into_owned())
    }

    /// `marathon-cloud download --id run-1` against `api`, with `api_key`.
    async fn download_from(api: &MockApi, api_key: &str) -> (i32, String) {
        let output = tempdir().unwrap();
        marathon_cloud(&[
            "download",
            "--id",
            "run-1",
            "--output",
            output.path().to_str().unwrap(),
            "--api-key",
            api_key,
            "--base-url",
            &api.base_url,
            "--no-progress-bars",
        ])
        .await
    }

    /// A server whose `run-1` has finished and whose artifact listing answers `listing`.
    async fn api_listing_artifacts(listing: Reply) -> MockApi {
        MockApi::start([
            ("GET /v1/run/run-1", Reply::json(200, FINISHED_RUN)),
            ("GET /v1/artifact/run-1/", listing),
        ])
        .await
    }

    #[tokio::test]
    async fn download_reports_its_error_on_stderr_and_still_succeeds() {
        let api = api_listing_artifacts(Reply::json(500, "")).await;

        let (code, stderr) = download_from(&api, "api-key").await;

        assert_eq!(code, 0);
        assert_eq!(
            stderr,
            "error: Failed to retrieve artifact list.\n\
             error = API request failed\n\
             status_code = 500 Internal Server Error, \
             error = HTTP status server error (500 Internal Server Error), body = \n"
        );
    }

    #[tokio::test]
    async fn download_errors_leave_the_api_key_out() {
        let finished = ("GET /v1/run/run-1", Reply::json(200, FINISHED_RUN));
        let config = "GET /v2/artifact/run-1/download-config";
        // Failing after the request was sent (an empty 204 is how the API answers a run it
        // doesn't know) or while sending it.
        let failures = [
            vec![("GET /v1/run/run-1", Reply::no_content())],
            vec![("GET /v1/run/run-1", Reply::Disconnect)],
            vec![finished.clone(), (config, Reply::json(200, "{}"))],
            vec![finished.clone(), (config, Reply::Disconnect)],
        ];
        for routes in failures {
            let api = MockApi::start(routes).await;

            let (code, stderr) = download_from(&api, "api-key").await;

            assert_eq!(code, 0);
            assert!(stderr.starts_with("error: "), "{stderr}");
            assert!(!stderr.contains("api-key"), "{stderr}");
            // Left out of the message, rather than redacted from it.
            assert!(!stderr.contains(REDACTED), "{stderr}");
        }
    }

    #[tokio::test]
    async fn download_prints_nothing_on_stderr_when_it_succeeds() {
        let api = api_listing_artifacts(Reply::json(200, "[]")).await;

        let (code, stderr) = download_from(&api, "api-key").await;

        assert_eq!(code, 0);
        assert_eq!(stderr, "");
    }

    /// A 500 whose body echoes `secrets`.
    fn echoing(secrets: &[&str]) -> Reply {
        let body = format!(r#"{{"error":"failed","echo":"{}"}}"#, secrets.join(" "));
        Reply::json(500, &body)
    }

    fn assert_redacted(case: &str, stderr: &str, secrets: &[&str]) {
        assert!(stderr.starts_with("error: "), "{case}: {stderr}");
        assert!(stderr.contains(REDACTED), "{case}: {stderr}");
        for secret in secrets {
            assert!(!stderr.contains(secret), "{case}: {secret} in {stderr}");
        }
    }

    #[tokio::test]
    async fn download_redacts_credentials_that_responses_echo() {
        let echoed = [API_KEY, API_KEY_ENCODED, SOME_JWT];
        let run = ("GET /v1/run/run-1", Reply::json(200, FINISHED_RUN));
        let unauthorized = Reply::json(
            401,
            &format!(r#"{{"code":"UNAUTHORIZED","message":"unknown {API_KEY} ({SOME_JWT})"}}"#),
        );
        type Routes = Vec<(&'static str, Reply)>;
        let cases: [(&str, Routes, &[&str]); 4] = [
            (
                "get_run",
                vec![("GET /v1/run/run-1", echoing(&echoed))],
                &echoed,
            ),
            (
                "get_run, authentication error",
                vec![("GET /v1/run/run-1", unauthorized)],
                &[API_KEY, SOME_JWT],
            ),
            (
                "download-config",
                vec![
                    run.clone(),
                    ("GET /v2/artifact/run-1/download-config", echoing(&echoed)),
                ],
                &echoed,
            ),
            (
                "artifact listing",
                vec![run.clone(), ("GET /v1/artifact/run-1/", echoing(&echoed))],
                &echoed,
            ),
        ];
        for (case, routes, echoed) in cases {
            let api = MockApi::start(routes).await;

            let (code, stderr) = download_from(&api, API_KEY).await;

            assert_eq!(code, 0, "{case}");
            assert_redacted(case, &stderr, echoed);
        }
    }

    #[tokio::test]
    async fn download_logs_credentials_redacted() {
        let logs = crate::mock_api::logs();
        // In the paths this test makes the server send, so in each line it logs about them, and in
        // no other test's lines.
        let marker = "run-1/logged-3f9b";
        // Nothing for a URL's path to encode, so that the storage's URL holds it as is.
        let api_key = "loggedTestKey0123456789abcdefghijk";
        let run = ("GET /v1/run/run-1", Reply::json(200, FINISHED_RUN));

        // Legacy: the artifacts' IDs, logged with every failed download, hold credentials.
        let listing = format!(
            r#"[{{"id":"{marker}/{api_key}.json","name":"a","is_file":true}},
                {{"id":"{marker}/{SOME_JWT}.json","name":"b","is_file":true}}]"#
        );
        let api = MockApi::start([
            run.clone(),
            ("GET /v1/artifact/run-1/", Reply::json(200, &listing)),
        ])
        .await;
        let (code, stderr) = download_from(&api, api_key).await;
        assert_eq!((code, stderr.as_str()), (0, ""));

        // V2: the storage prefix holds the key, and the storage closes the connection, so
        // rust-s3 logs a warning with the URL of the manifest each time it tries to fetch it.
        let manifest = format!("GET /artifacts/{marker}/{api_key}/manifest.json");
        let storage = MockApi::start([(&*manifest.leak(), Reply::Disconnect)]).await;
        let download_config = format!(
            r#"{{"credentials":{{"access_key_id":"AKIATEST","secret_access_key":"test-secret",
                "session_token":"test-session","expiration":"2026-12-01T00:00:00Z"}},
                "bucket":"artifacts","endpoint":"{}","region":"auto",
                "prefix":"{marker}/{api_key}/"}}"#,
            storage.base_url
        );
        let api = MockApi::start([
            run,
            (
                "GET /v2/artifact/run-1/download-config",
                Reply::json(200, &download_config),
            ),
        ])
        .await;
        let (code, stderr) = download_from(&api, api_key).await;
        assert_eq!(code, 0);
        assert_redacted("manifest", &stderr, &[api_key]);

        let logged: Vec<String> = logs
            .lines()
            .into_iter()
            .filter(|line| line.contains(marker))
            .collect();
        let legacy = format!("DEBUG marathon_cloud::artifacts: {marker}/{REDACTED}.json");
        let retried = format!("Error fetching {marker}/{REDACTED}.json, retrying");
        let manifest_url = format!("/artifacts/{marker}/{REDACTED}/manifest.json");
        assert!(logged.contains(&legacy), "{logged:#?}");
        assert!(
            logged.iter().any(|line| line.ends_with(&retried)),
            "{logged:#?}"
        );
        assert!(
            logged.iter().any(|line| line.starts_with("WARN s3::")
                && line.contains("Retrying")
                && line.contains(&manifest_url)),
            "{logged:#?}"
        );
        for line in &logged {
            assert!(line.contains(REDACTED), "{line}");
            for secret in [api_key, SOME_JWT] {
                assert!(!line.contains(secret), "{secret} in {line}");
            }
        }
    }

    #[tokio::test]
    async fn download_redacts_the_storage_credentials_that_the_storage_echoes() {
        let (access_key_id, secret_access_key, session_token) = (
            "R2KEYID7c41d9e2b8a3f5",
            "r2-secret-0f6b3e9a5d1c",
            "r2-session-8d2a7f4c1e9b",
        );
        // An error answer to the request for the manifest that quotes them. rust-s3 hands any
        // answer back, and the error about parsing it quotes a string where a number should be.
        let echo =
            format!(r#"{{"version":"{access_key_id} {secret_access_key} {session_token}"}}"#);
        let manifest = (
            "GET /artifacts/run-1/manifest.json",
            Reply::json(403, &echo),
        );
        let storage = MockApi::start([manifest]).await;
        let download_config = format!(
            r#"{{"credentials":{{"access_key_id":"{access_key_id}",
                "secret_access_key":"{secret_access_key}","session_token":"{session_token}",
                "expiration":"2026-12-01T00:00:00Z"}},
                "bucket":"artifacts","endpoint":"{}","region":"auto","prefix":"run-1/"}}"#,
            storage.base_url
        );
        let api = MockApi::start([
            ("GET /v1/run/run-1", Reply::json(200, FINISHED_RUN)),
            (
                "GET /v2/artifact/run-1/download-config",
                Reply::json(200, &download_config),
            ),
        ])
        .await;

        let (code, stderr) = download_from(&api, API_KEY).await;

        assert_eq!(code, 0);
        let quoted = r#"invalid type: string "<redacted> <redacted> <redacted>""#;
        assert!(stderr.contains(quoted), "{stderr}");
        let credentials = [access_key_id, secret_access_key, session_token];
        assert_redacted("storage error", &stderr, &credentials);
    }

    #[tokio::test]
    async fn download_cuts_a_long_error_and_redacts_a_run_of_credentials_once() {
        // About a mebibyte: the API key over and over, then other text.
        let echo = format!("{}{}", API_KEY.repeat(1 << 14), "x".repeat(1 << 19));
        let body = format!(r#"{{"echo":"{echo}"}}"#);
        let api = MockApi::start([("GET /v1/run/run-1", Reply::json(500, &body))]).await;

        let (code, stderr) = download_from(&api, API_KEY).await;

        assert_eq!(code, 0);
        assert!(stderr.len() < 10 * 1024, "{} bytes", stderr.len());
        assert_eq!(stderr.matches(REDACTED).count(), 1, "{stderr}");
        assert!(
            stderr.contains(r#"body = {"echo":"<redacted>xxx"#),
            "{stderr}"
        );
        assert!(stderr.ends_with("x… (truncated)\n"), "{stderr}");
    }

    #[tokio::test]
    async fn download_redacts_an_api_key_however_short() {
        // With a character that random names, such as those of temporary directories, lack: the
        // key is redacted in every test from now on.
        let api_key = "q~7";
        let api = MockApi::start([("GET /v1/run/run-1", echoing(&[api_key]))]).await;

        let (code, stderr) = download_from(&api, api_key).await;

        assert_eq!(code, 0);
        assert_redacted("short API key", &stderr, &[api_key]);
    }

    #[tokio::test]
    async fn download_with_an_empty_api_key_reports_its_error_unaltered() {
        let api = MockApi::start([(
            "GET /v1/run/run-1",
            Reply::json(401, r#"{"error":"Can't authorize"}"#),
        )])
        .await;

        let (code, stderr) = download_from(&api, "").await;

        assert_eq!(code, 0);
        assert_eq!(
            stderr,
            "error: Invalid authentication token. Did you supply correct API token?\n\
             error = HTTP status client error (401 Unauthorized)\n"
        );
    }

    /// `marathon-cloud run android --wait false` against `api`, uploading two small APKs.
    async fn run_android(api: &MockApi) -> (i32, String) {
        run_android_with(api, &[]).await
    }

    /// `run_android` with `extra` arguments.
    async fn run_android_with(api: &MockApi, extra: &[&str]) -> (i32, String) {
        let apks = tempdir().unwrap();
        let (app, test) = (apks.path().join("app.apk"), apks.path().join("test.apk"));
        std::fs::write(&app, "app").unwrap();
        std::fs::write(&test, "test").unwrap();
        marathon_cloud(
            &[
                "run",
                "android",
                "--application",
                app.to_str().unwrap(),
                "--test-application",
                test.to_str().unwrap(),
                "--api-key",
                API_KEY,
                "--base-url",
                &api.base_url,
                "--no-progress-bars",
                "--wait",
                "false",
            ]
            .into_iter()
            .chain(extra.iter().copied())
            .collect::<Vec<_>>(),
        )
        .await
    }

    /// The API's answer to a request for an upload URL: `url`, on `storage`.
    fn upload_url(storage: &MockApi, url: &str) -> Reply {
        let body = format!(
            r#"{{"file_path":"uploads/app.apk","url":"{}{url}"}}"#,
            storage.base_url
        );
        Reply::json(200, &body)
    }

    #[tokio::test]
    async fn run_reports_a_refused_api_key_after_one_request() {
        let storage = MockApi::start([("PUT /upload", Reply::json(200, ""))]).await;
        let refused = Reply::json(401, r#"{"error":"Can't authorize"}"#);
        let api = MockApi::start([("POST /v2/upload/presigned-url", refused)]).await;

        let (code, stderr) = run_android(&api).await;

        assert_eq!(code, 1);
        assert_eq!(
            stderr,
            "error: Invalid authentication token. Did you supply correct API token?\n\
             error = HTTP status client error (401 Unauthorized)\n"
        );
        assert_eq!(api.keyed(API_KEY), ["POST /v2/upload/presigned-url header"]);
        assert_eq!(storage.routes(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn run_reports_a_redirected_upload_as_a_failed_upload() {
        let redirect = Reply::Redirect(307, "https://elsewhere.example/upload".to_owned());
        let storage = MockApi::start([("PUT /upload", redirect)]).await;
        let api = MockApi::start([(
            "POST /v2/upload/presigned-url",
            upload_url(&storage, "/upload"),
        )])
        .await;

        let (code, stderr) = run_android(&api).await;

        assert_eq!(code, 1);
        assert_eq!(
            stderr,
            "error: Failed to upload a file: the storage answered with a redirect \
             (307 Temporary Redirect)\n"
        );
        // No other upload, and no run.
        assert_eq!(api.keyed(API_KEY), ["POST /v2/upload/presigned-url header"]);
    }

    #[tokio::test]
    async fn devices_reports_its_error_on_stderr_and_still_succeeds() {
        // As an `http://` base URL redirected to `https://` would be.
        let target = "https://cloud.example/api/v1/devices/android?api_key=k";
        let redirect = Reply::Redirect(301, target.to_owned());
        let api = MockApi::start([("GET /v1/devices/android", redirect)]).await;

        let (code, stderr) = marathon_cloud(&[
            "devices",
            "android",
            "--api-key",
            API_KEY,
            "--base-url",
            &api.base_url,
            "--no-progress-bars",
        ])
        .await;

        assert_eq!(code, 0);
        assert_eq!(
            stderr,
            "error: The API answered with a redirect to https://cloud.example/api/v1/devices/android\
             ; use the canonical HTTPS base URL (e.g. https://cloud.marathonlabs.io/api)\n"
        );
    }

    #[tokio::test]
    async fn run_redacts_credentials_that_create_run_echoes() {
        let echoed = [API_KEY, API_KEY_ENCODED, SOME_JWT];
        let storage = MockApi::start([("PUT /upload", Reply::json(200, ""))]).await;
        let api = MockApi::start([
            (
                "POST /v2/upload/presigned-url",
                upload_url(&storage, "/upload"),
            ),
            ("POST /v2/run", echoing(&echoed)),
        ])
        .await;

        let (code, stderr) = run_android(&api).await;

        assert_eq!(code, 1);
        assert_redacted("create_run", &stderr, &echoed);
    }

    #[tokio::test]
    async fn run_redacts_the_signature_of_a_presigned_upload_url() {
        let credential = "AKIATEST%2F20261130%2Fauto%2Fs3%2Faws4_request";
        let signature = "8f1c0e9d2b7a6c5d4e3f";
        let presigned = format!(
            "/upload?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={credential}\
             &X-Amz-SignedHeaders=host&X-Amz-Signature={signature}"
        );
        // The upload fails while sending, so the error quotes the presigned URL.
        let storage = MockApi::start([("PUT /upload", Reply::Disconnect)]).await;
        let api = MockApi::start([(
            "POST /v2/upload/presigned-url",
            upload_url(&storage, &presigned),
        )])
        .await;

        let (code, stderr) = run_android(&api).await;

        assert_eq!(code, 1);
        assert_redacted("presigned upload", &stderr, &[credential, signature]);
        assert!(stderr.contains("X-Amz-Signature=<redacted>"), "{stderr}");
    }

    /// The body of the run `api` was asked to create, as JSON.
    fn created_run(api: &MockApi) -> serde_json::Value {
        let request = api
            .requests()
            .into_iter()
            .find(|request| request.route == "POST /v2/run")
            .expect("no POST /v2/run");
        serde_json::from_str(&request.body).unwrap()
    }

    /// An API that takes uploads on `storage` and creates run-1.
    async fn api_creating_runs(storage: &MockApi) -> MockApi {
        MockApi::start([
            (
                "POST /v2/upload/presigned-url",
                upload_url(storage, "/upload"),
            ),
            (
                "POST /v2/run",
                Reply::json(200, r#"{"run_id":"run-1","status":"queued"}"#),
            ),
        ])
        .await
    }

    #[tokio::test]
    async fn run_sends_the_screen_recording_the_api_takes() {
        let storage = MockApi::start([("PUT /upload", Reply::json(200, ""))]).await;
        for (flag, sent) in [
            ("on-failure", "on_failure"),
            ("always", "always"),
            ("never", "never"),
        ] {
            let api = api_creating_runs(&storage).await;

            let (code, stderr) = run_android_with(&api, &["--screen-recording", flag]).await;

            assert_eq!(code, 0, "{stderr}");
            assert_eq!(created_run(&api)["screen_recording"], sent, "{flag}");
        }
    }

    #[tokio::test]
    async fn run_leaves_screen_recording_to_the_api_without_the_flag() {
        let storage = MockApi::start([("PUT /upload", Reply::json(200, ""))]).await;
        let api = api_creating_runs(&storage).await;

        let (code, stderr) = run_android(&api).await;

        assert_eq!(code, 0, "{stderr}");
        let run = created_run(&api);
        assert!(run.get("screen_recording").is_none(), "{run}");
    }

    #[test]
    fn every_run_command_takes_screen_recording() {
        let commands: [&[&str]; 4] = [
            &[
                "run",
                "android",
                "--application",
                "a.apk",
                "--test-application",
                "t.apk",
            ],
            &[
                "run",
                "ios",
                "--application",
                "a.zip",
                "--test-application",
                "t.zip",
            ],
            &[
                "run",
                "maestro",
                "android",
                "--application",
                "a.apk",
                "--test-application",
                "flows",
            ],
            &[
                "run",
                "maestro",
                "ios",
                "--application",
                "a.zip",
                "--test-application",
                "flows",
            ],
        ];
        for command in commands {
            for value in ["on-failure", "always", "never"] {
                let mut args = vec!["marathon-cloud"];
                args.extend_from_slice(command);
                args.extend_from_slice(&["--api-key", "k", "--screen-recording", value]);
                assert!(Cli::try_parse_from(args).is_ok(), "{command:?} {value}");
            }
            for value in ["on_failure", "sometimes", ""] {
                let mut args = vec!["marathon-cloud"];
                args.extend_from_slice(command);
                args.extend_from_slice(&["--api-key", "k", "--screen-recording", value]);
                let error = Cli::try_parse_from(args).err().expect(value);
                assert_eq!(
                    error.kind(),
                    clap::error::ErrorKind::InvalidValue,
                    "{command:?} {value}"
                );
            }
        }
    }
}
