#![forbid(unsafe_code)]

use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    filenames: Vec<PathBuf>,
}

fn cargo(args: &[&str], release: bool) -> io::Result<Command> {
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("missing workspace root"))?;
    cmd.current_dir(root).args(args).arg("--locked");
    if release {
        let home = env::var("CARGO_HOME").map_err(io::Error::other)?;
        let mut flags = vec![
            "-Clink-arg=/Brepro".to_owned(),
            "--remap-path-scope=object".to_owned(),
            format!("--remap-path-prefix={home}=cargo"),
        ];
        if let Ok(rustup) = env::var("RUSTUP_HOME") {
            flags.push(format!("--remap-path-prefix={rustup}=rustup"));
        }
        flags.push(format!("--remap-path-prefix={}=.", root.display()));
        let flags = serde_json::json!(flags);
        cmd.args([
            "--release",
            "--config",
            &format!("target.'cfg(windows)'.rustflags={flags}"),
        ]);
    }
    Ok(cmd)
}

fn build_plugins(release: bool) -> io::Result<(PathBuf, PathBuf)> {
    let output = cargo(
        &["build", "-p", "wavesprig-apo", "-p", "wavesprig-obs"],
        release,
    )?
    .arg("--message-format=json-render-diagnostics")
    .stderr(Stdio::inherit())
    .output()?;
    if !output.status.success() {
        return Err(io::Error::other("DLL build failed"));
    }

    let mut apo = None;
    let mut obs = None;
    for message in serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Message>() {
        for path in message?.filenames {
            let slot = match path.file_name().and_then(|s| s.to_str()) {
                Some("wavesprig_apo.dll") => &mut apo,
                Some("wavesprig_obs.dll") => &mut obs,
                _ => continue,
            };
            if slot.replace(path).is_some() {
                return Err(io::Error::other("ambiguous DLL artifacts"));
            }
        }
    }
    match (apo, obs) {
        (Some(apo), Some(obs)) => Ok((apo, obs)),
        _ => Err(io::Error::other("missing DLL artifacts")),
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let release = args == ["build", "--release"];
    let check = args == ["check"];
    if !release && !check && args != ["build"] {
        return Err(io::Error::other(
            "usage: cargo xtask build [--release] | cargo xtask check",
        ));
    }

    let (apo, obs) = build_plugins(release)?;
    let run = |args: &[&str]| {
        let status = cargo(args, release)?
            .args(["--features", "wavesprig-app/bundled"])
            .env("WAVESPRIG_APO_DLL", &apo)
            .env("WAVESPRIG_OBS_DLL", &obs)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "cargo {}: {status}",
                args.join(" ")
            )))
        }
    };
    if check {
        run(&["clippy", "--workspace", "--all-targets"])?;
        run(&["test", "--workspace"])
    } else {
        run(&["build", "-p", "wavesprig-app"])
    }
}
