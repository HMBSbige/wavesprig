#![forbid(unsafe_code)]

use std::collections::BTreeMap;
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
        cmd.args([
            "--release",
            "--config",
            r#"target.'cfg(windows)'.rustflags=["-Clink-arg=/Brepro"]"#,
        ]);
    }
    Ok(cmd)
}

fn build_artifacts(release: bool, check: bool) -> io::Result<BTreeMap<&'static str, PathBuf>> {
    let mut build = cargo(
        &["build", "-p", "wavesprig-apo", "-p", "wavesprig-obs"],
        release,
    )?;
    let mut expected = vec![
        ("wavesprig_apo.dll", "WAVESPRIG_APO_DLL"),
        ("wavesprig_obs.dll", "WAVESPRIG_OBS_DLL"),
    ];
    if check && env::var_os("WAVESPRIG_OBS_DIR").is_some() {
        build.args(["-p", "wavesprig-simhost"]);
        expected.push(("wavesprig-simhost.exe", "WAVESPRIG_SIMHOST"));
    }
    let output = build
        .arg("--message-format=json-render-diagnostics")
        .stderr(Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("artifact build failed"));
    }
    let mut artifacts = BTreeMap::new();
    for message in serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Message>() {
        for path in message?.filenames {
            if let Some(&(name, var)) = expected.iter().find(|(name, _)| path.ends_with(name))
                && artifacts.insert(var, path).is_some()
            {
                return Err(io::Error::other(format!("ambiguous artifact: {name}")));
            }
        }
    }
    if artifacts.len() != expected.len() {
        return Err(io::Error::other("missing build artifacts"));
    }
    Ok(artifacts)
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

    let artifacts = build_artifacts(release, check)?;
    let run = |args: &[&str]| {
        let status = cargo(args, release)?
            .args(["--features", "wavesprig-app/bundled"])
            .envs(&artifacts)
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
