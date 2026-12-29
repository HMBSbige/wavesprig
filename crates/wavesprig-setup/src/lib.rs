#![forbid(unsafe_code)]

mod dll;
mod inspect;
mod text;

use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand, ValueEnum};
use wavesprig_core::EndpointId;
pub use wavesprig_deploy::helper::SETUP_ARG;
use wavesprig_deploy::helper::{Action, Exit, InstallInfo, Note, Output};
use wavesprig_deploy::ports::{AudioProtection, PortError};
use wavesprig_deploy::{DeployError, Deployer, Environment};
use wavesprig_win::{
    AudioServiceControl, LoadedModules, NamedMutex, RegistryStore, dll_signature, is_elevated,
    port_error, program_files, validate_reader_sid,
};

use text::Texts;

#[derive(Parser)]
#[command(
    name = "wavesprig",
    bin_name = "wavesprig --setup",
    no_binary_name = true,
    version,
    about = "WaveSprig deployment helper: runs one deployment operation and exits"
)]
enum Cli {
    /// Show the deployment status (read-only, no elevation needed)
    Status {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Assess whether a playback device can be enabled (read-only, no elevation needed)
    Plan {
        /// Playback endpoint ID: {GUID} or {0.0.0.00000000}.{GUID}
        #[arg(long)]
        endpoint: EndpointId,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    #[command(flatten)]
    Write(Mutation),
}

#[derive(Subcommand)]
enum Mutation {
    /// Enable on a playback device (requires elevation)
    Enable {
        #[arg(long)]
        endpoint: EndpointId,
        /// SID of the user allowed to read the shared memory, supplied by the requesting user
        #[arg(long)]
        reader_sid: String,
    },
    /// Disable on a playback device (requires elevation)
    Disable {
        #[arg(long)]
        endpoint: EndpointId,
    },
    /// Roll back an interrupted operation (requires elevation)
    Recover,
    /// Remove the deployment from all playback devices (putting hosted effects back), the
    /// component registrations and the installed DLLs (requires elevation). While a DLL is still
    /// loaded, or the Windows Audio service hasn't restarted since the references were removed,
    /// the registrations and DLLs are kept; restart the service and run again
    Uninstall,
    /// Install the embedded APO DLL and point every existing component registration at it,
    /// refreshing proxies from the hosted effects' current registrations, without touching effect
    /// chains (requires elevation)
    Update,
    /// Stop and restart the Windows Audio service (requires elevation)
    RestartAudio,
    /// Turn audio protection on or off for the whole PC (requires elevation). While it's on, the
    /// audio engine loads only Microsoft-signed effects, so WaveSprig can't be enabled. Turning it
    /// on requires that no playback device has WaveSprig enabled and that the Windows Audio service
    /// has restarted since WaveSprig was last removed. Takes effect after the service restarts
    Protection { state: Switch },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Switch {
    On,
    Off,
}

#[derive(Debug)]
struct Failure(Exit, PortError);

impl From<DeployError> for Failure {
    fn from(error: DeployError) -> Self {
        Self(Exit::Store, error.into())
    }
}

struct Setup<'a> {
    apo: &'a [u8],
    deployer: Deployer<'a>,
    registry: &'a RegistryStore,
}

/// 接收 `--setup` 之后的命令参数。
pub fn run(args: impl Iterator<Item = std::ffi::OsString>, apo: &[u8]) -> ExitCode {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            _ = error.print();
            return ExitCode::from(error.exit_code() as u8);
        }
    };
    let registry = RegistryStore::system();
    let setup = Setup {
        apo,
        deployer: Deployer::new(&registry, &registry, &registry, &AudioServiceControl),
        registry: &registry,
    };
    match cli {
        Cli::Status { json } => read_only(setup.status(), json, Texts::status),
        Cli::Plan { endpoint, json } => read_only(setup.plan(endpoint), json, Texts::plan),
        Cli::Write(command) => {
            let output = setup.write(command);
            print_json(&output, output.exit)
        }
    }
}

fn print_json(value: &impl serde::Serialize, exit: Exit) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(json) => {
            println!("{json}");
            ExitCode::from(exit.code())
        }
        Err(error) => {
            eprintln!("cannot serialize setup output: {error}");
            ExitCode::from(Exit::Failed.code())
        }
    }
}

fn read_only<T: serde::Serialize>(
    result: Result<T, Failure>,
    json: bool,
    render: fn(&Texts, &T) -> String,
) -> ExitCode {
    match result {
        Ok(view) if json => print_json(&view, Exit::Success),
        Ok(view) => {
            println!("{}", render(&Texts::system(), &view));
            ExitCode::SUCCESS
        }
        Err(Failure(exit, error)) => {
            eprintln!("{}", Texts::system().read_failed(&error));
            ExitCode::from(exit.code())
        }
    }
}

fn setup_lock() -> Result<NamedMutex, Failure> {
    if !is_elevated().map_err(|e| Failure(Exit::Failed, port_error("query elevation", &e)))? {
        return Err(Failure(
            Exit::NotElevated,
            PortError::other("this command must run in an elevated process"),
        ));
    }
    NamedMutex::acquire(r"Global\WaveSprig.Setup", Duration::from_secs(30))
        .map_err(|e| Failure(Exit::Failed, port_error("acquire the setup mutex", &e)))?
        .ok_or_else(|| {
            Failure(
                Exit::Busy,
                PortError::other("another deployment operation is in progress"),
            )
        })
}

fn cleanup_failed(error: PortError) -> Vec<Note> {
    vec![Note::CleanupFailed { error }]
}

impl Setup<'_> {
    fn write(&self, command: Mutation) -> Output {
        let action = match command {
            Mutation::Enable { .. } => Action::Enable,
            Mutation::Disable { .. } => Action::Disable,
            Mutation::Recover => Action::Recover,
            Mutation::Uninstall => Action::Uninstall,
            Mutation::RestartAudio => Action::RestartAudio,
            Mutation::Update => Action::Update,
            Mutation::Protection { .. } => Action::AudioProtection,
        };
        let mut output = Output {
            command: action,
            exit: Exit::Success,
            pid: std::process::id(),
            finished_at: 0,
            error: None,
            report: None,
            install: None,
            service: None,
            notes: Vec::new(),
        };
        let (lock, result) = match setup_lock() {
            Ok(lock) => (Some(lock), self.execute(command, &mut output)),
            Err(error) => (None, Err(error)),
        };
        if let Err(Failure(exit, error)) = result {
            output.exit = exit;
            output.error = Some(error);
        }
        output.finished_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if let Some(_lock) = lock
            && let Err(error) = output.save(self.registry)
        {
            output.notes.push(Note::NotSaved { error });
        }
        output
    }

    fn protected(&self) -> Result<bool, Failure> {
        self.registry
            .protected()
            .map_err(|e| Failure(Exit::Store, e))
    }

    fn install(
        &self,
        root: &Path,
        notes: &mut Vec<Note>,
    ) -> Result<(Environment, InstallInfo), Failure> {
        let audio_process_protected = self.protected()?;
        let installed = dll::install(self.apo, root)?;
        let env = Environment {
            audio_process_protected,
            signature: dll_signature(&installed.path).map_err(|e| {
                *notes = dll::cleanup(&self.deployer, root, false).unwrap_or_else(cleanup_failed);
                Failure(Exit::Failed, port_error("check the DLL signature", &e))
            })?,
        };
        let info = InstallInfo {
            path: installed.path.to_string_lossy().into_owned(),
            hash: installed.hash,
            reused: installed.reused,
            signature: env.signature,
            audio_process_protected: env.audio_process_protected,
        };
        Ok((env, info))
    }

    fn execute(&self, command: Mutation, output: &mut Output) -> Result<(), Failure> {
        let root = program_files()
            .map(|path| path.join(r"WaveSprig\apo"))
            .map_err(|e| port_error("locate Program Files", &e));
        let mut install = || {
            let root = root
                .as_deref()
                .map_err(|e| Failure(Exit::Failed, e.clone()))?;
            self.install(root, &mut output.notes)
        };
        output.report = match command {
            Mutation::Enable {
                endpoint,
                reader_sid,
            } => {
                validate_reader_sid(&reader_sid)
                    .map_err(|e| Failure(Exit::InvalidArgument, PortError::other(e.to_string())))?;
                let (env, info) = install()?;
                let path = &output.install.insert(info).path;
                Some(self.deployer.enable(endpoint, &reader_sid, &env, path))
            }
            Mutation::Update => {
                let (env, info) = install()?;
                let path = &output.install.insert(info).path;
                Some(self.deployer.update(&env, path))
            }
            Mutation::Disable { endpoint } => Some(self.deployer.disable(endpoint)),
            Mutation::Recover => Some(self.deployer.recover()),
            Mutation::Uninstall => Some(self.deployer.uninstall(&LoadedModules)),
            Mutation::Protection { state } => Some(
                self.deployer
                    .set_audio_protection(state == Switch::On, self.registry),
            ),
            Mutation::RestartAudio => {
                if let Err(error) = self.deployer.prepare_audio_restart() {
                    output.notes.push(Note::RestartBaselineUnknown {
                        error: error.into(),
                    });
                }
                let service = AudioServiceControl
                    .restart_audio(Duration::from_secs(60))
                    .map_err(|e| Failure(Exit::Failed, e))?;
                let failed = !service.failures.is_empty();
                output.service = Some(service);
                if failed {
                    output.exit = Exit::ServiceFailed;
                    return Ok(());
                }
                None
            }
        };
        if let Some(report) = &output.report {
            output.exit = Exit::of(report);
        }
        if output.command != Action::AudioProtection {
            let uninstall = output.command == Action::Uninstall;
            output.notes.extend(
                root.and_then(|root| dll::cleanup(&self.deployer, &root, uninstall))
                    .unwrap_or_else(cleanup_failed),
            );
            if uninstall && output.exit == Exit::Success && !output.notes.is_empty() {
                output.exit = Exit::Failed;
            }
        }
        Ok(())
    }
}
