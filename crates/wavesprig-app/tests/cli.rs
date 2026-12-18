#![cfg(test)]

use std::process::Command;

use object::LittleEndian as LE;
use object::pe;
use object::read::pe::{PeFile64, ResourceDirectoryEntryData};
use wavesprig_deploy::helper::{Exit, Output, PlanView, StatusView};

const EXE: &str = env!("CARGO_BIN_EXE_wavesprig");

fn run(args: &[&str]) -> (i32, String, String) {
    run_in("en-US", args)
}

fn run_in(language: &str, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(EXE)
        .arg("--setup")
        .args(args)
        .env("WAVESPRIG_LANGUAGE", language)
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn embedded_manifest(data: &[u8]) -> Option<&str> {
    let file = PeFile64::parse(data).unwrap();
    let sections = file.section_table();
    let resources = file
        .data_directories()
        .resource_directory(data, &sections)
        .unwrap()?;
    let root = resources.root().unwrap();
    let manifest = root
        .entries
        .iter()
        .find(|e| e.name_or_id().id() == Some(pe::RT_MANIFEST))?;
    let mut entry = manifest.data(resources).unwrap();
    loop {
        match entry {
            ResourceDirectoryEntryData::Table(table) => {
                entry = table.entries[0].data(resources).unwrap();
            }
            ResourceDirectoryEntryData::Data(data_entry) => {
                let (offset, size) = (data_entry.offset_to_data.get(LE), data_entry.size.get(LE));
                let bytes = sections.pe_data_at(data, offset)?.get(..size as usize)?;
                return str::from_utf8(bytes).ok();
            }
        }
    }
}

#[test]
fn manifest_requests_as_invoker() {
    let data = std::fs::read(EXE).unwrap();
    let manifest = embedded_manifest(&data).expect("缺少嵌入的清单");
    assert!(manifest.contains(r#"level="asInvoker""#), "{manifest}");
    assert_eq!(
        manifest.matches("<requestedExecutionLevel ").count(),
        1,
        "{manifest}"
    );
}

#[test]
fn imports_no_vc_runtime() {
    let data = std::fs::read(EXE).unwrap();
    let file = PeFile64::parse(&*data).unwrap();
    let imports = file.import_table().unwrap().unwrap();
    let mut descriptors = imports.descriptors().unwrap();
    while let Some(d) = descriptors.next().unwrap() {
        let name =
            String::from_utf8_lossy(imports.name(d.name.get(LE)).unwrap()).to_ascii_lowercase();
        assert!(
            !["vcruntime", "msvcp"].iter().any(|p| name.starts_with(p)),
            "依赖须另行安装的 VC++ 运行库 {name}"
        );
    }
}

#[test]
fn mutating_commands_refuse_without_elevation() {
    if wavesprig_win::is_elevated().unwrap() {
        eprintln!("当前进程已提权，跳过：测试不得改动系统");
        return;
    }
    for args in [
        &[
            "enable",
            "--endpoint",
            "{00000000-0000-4000-8000-000000000001}",
            "--reader-sid",
            "S-1-5-21-1-2-3-1001",
        ][..],
        &[
            "disable",
            "--endpoint",
            "{00000000-0000-4000-8000-000000000001}",
        ],
        &["recover"],
        &["uninstall"],
        &["restart-audio"],
        &["update"],
        &["protection", "on"],
        &["protection", "off"],
    ] {
        let (code, stdout, _) = run(args);
        assert_eq!(code, i32::from(Exit::NotElevated.code()), "{args:?}");
        let output = Output::from_json(&stdout).unwrap();
        assert_eq!(output.exit, Exit::NotElevated);
        assert!(output.report.is_none() && output.error.is_some());
    }
}

#[test]
fn read_only_commands_work_without_elevation() {
    let (code, stdout, stderr) = run(&["status", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    let status: StatusView = serde_json::from_str(&stdout).unwrap();
    assert_eq!(status.dll.problem, None);
    let Some(endpoint) = status.endpoints.first() else {
        eprintln!("no playback endpoints; plan skipped");
        return;
    };
    let (code, stdout, stderr) = run(&["plan", "--endpoint", &endpoint.id.to_string(), "--json"]);
    assert_eq!(code, 0, "{stderr}");
    let plan: PlanView = serde_json::from_str(&stdout).unwrap();
    assert_eq!(plan.endpoint, endpoint.id);
    assert_eq!(plan.assessment, endpoint.assessment);
}

#[test]
fn text_follows_the_language_and_json_does_not() {
    let (code, en_json, stderr) = run(&["status", "--json"]);
    assert_eq!(code, 0, "{stderr}");
    let (_, zh_json, _) = run_in("zh-CN", &["status", "--json"]);
    assert_eq!(en_json, zh_json);

    let (code, en, stderr) = run_in("en-US", &["status"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(en.contains("Playback devices:"), "{en}");
    let (code, zh, stderr) = run_in("zh-Hans-CN", &["status"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(zh.contains("端点："), "{zh}");
}

#[test]
fn help_names_the_setup_entry_point() {
    let (code, stdout, stderr) = run(&["--help"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("wavesprig --setup"), "{stdout}");
}

#[test]
fn invalid_arguments_are_usage_errors() {
    for args in [
        &["plan", "--endpoint", "not-a-guid"][..],
        &[
            "plan",
            "--endpoint",
            "{0.0.1.00000000}.{abcdef01-2345-4678-9abc-def012345678}",
        ],
        &[
            "enable",
            "--endpoint",
            "{00000000-0000-4000-8000-000000000001}",
        ],
        &["protection"],
        &["protection", "maybe"],
    ] {
        assert_eq!(run(args).0, i32::from(Exit::Usage.code()), "{args:?}");
    }
}
