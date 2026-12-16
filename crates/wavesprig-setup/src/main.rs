//! 只读命令无需提权；写操作要求调用方已提权，结果同时写入 stdout 和 LastOperation。

mod dll;
mod inspect;
mod text;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand, ValueEnum};
use wavesprig_core::EndpointId;
use wavesprig_deploy::helper::{Action, Exit, InstallInfo, Note, Output};
use wavesprig_deploy::ports::{AudioProtection, PortError, ServiceControl, ServiceReport};
use wavesprig_deploy::{Deployer, Environment, Report};
use wavesprig_win::{
    AudioServiceControl, LoadedModules, NamedMutex, RegistryAudioProtection,
    RegistryComponentRegistry, RegistryEffectStore, RegistryLayout, RegistryStateStore,
    dll_signature, io_error, is_elevated, port_error, program_files, validate_reader_sid,
};

// 帮助与参数错误固定用英文；结果说明与只读命令的文本跟随 Windows 显示语言。
#[derive(Parser)]
#[command(
    name = "wavesprig-setup",
    version,
    about = "WaveSprig deployment helper: runs one deployment operation and exits"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
    /// Install the bundled APO DLL and point every existing component registration at it,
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

struct Failure(Exit, PortError);

#[derive(Default)]
struct Outcome {
    report: Option<Report>,
    install: Option<InstallInfo>,
    service: Option<ServiceReport>,
    cleanup: Vec<Note>,
}

const MUTEX: &str = r"Global\WaveSprig.Setup";

fn main() -> ExitCode {
    let cli = Cli::parse();
    let layout = RegistryLayout::system();
    let action = match &cli.command {
        Command::Status { json } => return read_only(inspect::status(&layout, *json)),
        Command::Plan { endpoint, json } => {
            return read_only(inspect::plan(&layout, *endpoint, *json));
        }
        Command::Enable { .. } => Action::Enable,
        Command::Disable { .. } => Action::Disable,
        Command::Recover => Action::Recover,
        Command::Uninstall => Action::Uninstall,
        Command::RestartAudio => Action::RestartAudio,
        Command::Update => Action::Update,
        Command::Protection { .. } => Action::AudioProtection,
    };

    let mut elevated = false;
    let mut lock = None;
    let result = (|| {
        elevated =
            is_elevated().map_err(|e| Failure(Exit::Failed, port_error("query elevation", e)))?;
        if !elevated {
            return Err(Failure(
                Exit::NotElevated,
                PortError::other("this command must run in an elevated process"),
            ));
        }
        lock = Some(
            NamedMutex::acquire(MUTEX, Duration::from_secs(30))
                .map_err(|e| Failure(Exit::Failed, port_error("acquire the setup mutex", e)))?
                .ok_or_else(|| {
                    Failure(
                        Exit::Busy,
                        PortError::other("another deployment operation is in progress"),
                    )
                })?,
        );
        mutate(&layout, &cli.command)
    })();

    let (exit, error, outcome) = match result {
        Ok(outcome) => {
            let exit = match (&outcome.report, &outcome.service) {
                (Some(report), _) => match Exit::of(report) {
                    Exit::Success if action == Action::Uninstall && !outcome.cleanup.is_empty() => {
                        Exit::RestartRequired
                    }
                    exit => exit,
                },
                (None, Some(service)) if !service.failures.is_empty() => Exit::ServiceFailed,
                _ => Exit::Success,
            };
            (exit, None, outcome)
        }
        Err(Failure(exit, error)) => (exit, Some(error), Outcome::default()),
    };
    let mut output = Output {
        command: action,
        exit,
        pid: std::process::id(),
        finished_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        error,
        report: outcome.report,
        install: outcome.install,
        service: outcome.service,
        notes: outcome.cleanup,
    };
    // 在互斥区内保存；调用方仍须核对 PID，防止误读其他操作的结果。
    if elevated && let Err(error) = output.save(&RegistryStateStore::new(&layout)) {
        output.notes.push(Note::NotSaved { error });
    }
    drop(lock);
    println!(
        "{}",
        serde_json::to_string_pretty(&output).expect("output serializes")
    );
    ExitCode::from(exit.code())
}

fn read_only(result: Result<String, Failure>) -> ExitCode {
    match result {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(Failure(exit, error)) => {
            eprintln!("{}", text::Texts::system().read_failed(&error));
            ExitCode::from(exit.code())
        }
    }
}

// 只安装助手同目录的固定 DLL，不接受调用方指定的路径。
fn bundled_dll() -> Result<PathBuf, Failure> {
    let exe = std::env::current_exe()
        .map_err(|e| Failure(Exit::Failed, io_error("locate the executable", &e)))?;
    Ok(exe.with_file_name(wavesprig_core::apo::APO_DLL_NAME))
}

fn apo_root() -> Result<PathBuf, Failure> {
    Ok(program_files()
        .map_err(|e| Failure(Exit::Failed, port_error("locate Program Files", e)))?
        .join(r"WaveSprig\apo"))
}

fn install(layout: &RegistryLayout, root: &Path) -> Result<(Environment, InstallInfo), Failure> {
    let installed =
        dll::install(&bundled_dll()?, root).map_err(|e| Failure(Exit::InvalidDll, e.into()))?;
    let env = Environment {
        audio_process_protected: RegistryAudioProtection::new(layout)
            .protected()
            .map_err(|e| Failure(Exit::Store, e))?,
        signature: dll_signature(&installed.path)
            .map_err(|e| Failure(Exit::Failed, port_error("check the DLL signature", e)))?,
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

fn mutate(layout: &RegistryLayout, command: &Command) -> Result<Outcome, Failure> {
    let effects = RegistryEffectStore::new(layout);
    let state = RegistryStateStore::new(layout);
    let components = RegistryComponentRegistry::new(layout);
    let deployer = Deployer::new(&effects, &state, &components, &AudioServiceControl);
    let root = apo_root()?;
    let mut outcome = Outcome::default();

    outcome.report = Some(match command {
        Command::Enable {
            endpoint,
            reader_sid,
        } => {
            validate_reader_sid(reader_sid)
                .map_err(|e| Failure(Exit::InvalidArgument, PortError::other(e.to_string())))?;
            let (env, info) = install(layout, &root)?;
            let report = deployer.enable(*endpoint, reader_sid, &env, &info.path);
            outcome.install = Some(info);
            report
        }
        Command::Update => {
            let (env, info) = install(layout, &root)?;
            let report = deployer.update(&env, &info.path);
            outcome.install = Some(info);
            report
        }
        Command::Disable { endpoint } => deployer.disable(*endpoint),
        Command::Recover => deployer.recover(),
        Command::Uninstall => deployer.uninstall(&LoadedModules),
        // 只改音频保护，不涉及组件与版本目录。
        Command::Protection { state } => {
            let protection = RegistryAudioProtection::new(layout);
            outcome.report = Some(deployer.set_audio_protection(*state == Switch::On, &protection));
            return Ok(outcome);
        }
        Command::RestartAudio => {
            outcome.service = Some(
                AudioServiceControl
                    .restart_audio(Duration::from_secs(60))
                    .map_err(|e| Failure(Exit::Failed, e))?,
            );
            return Ok(outcome);
        }
        Command::Status { .. } | Command::Plan { .. } => {
            unreachable!("read-only commands don't mutate")
        }
    });

    // 未回滚的日志可能引用其他版本；无法确认所有引用时保留 DLL。
    let registrations = match deployer.state() {
        Ok(state) if state.journal.is_some() => Err(Note::CleanupDeferred),
        Ok(_) => deployer
            .registrations()
            .map_err(|e| Note::CleanupFailed { error: e.into() }),
        Err(e) => Err(Note::CleanupFailed { error: e.into() }),
    };
    match registrations {
        Ok(registrations) => {
            let keep: BTreeSet<&Path> = registrations
                .values()
                .filter_map(|r| Path::new(&r.server_path).parent())
                .collect();
            outcome.cleanup = dll::sweep(&root, &keep);
            if registrations.is_empty() && matches!(command, Command::Uninstall) {
                for dir in [root.as_path(), root.parent().unwrap_or(&root)] {
                    _ = std::fs::remove_dir(dir);
                }
            }
        }
        Err(note) => outcome.cleanup.push(note),
    }
    Ok(outcome)
}
