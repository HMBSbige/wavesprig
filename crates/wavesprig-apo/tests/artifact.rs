#![cfg(test)]

//! 构建出的 DLL 必须能被受保护的音频进程加载：不嵌入清单，只按名称导出两个 COM 入口，
//! 只导入系统 DLL（含 UCRT），不依赖须另行安装的 VC++ 运行库。

use std::{env, fs, path::PathBuf};

use object::{
    LittleEndian as LE, pe,
    read::pe::{ImageNtHeaders, PeFile64, ResourceNameOrId},
};
use wavesprig_simhost::library::find_built_dll;

fn dll() -> (PathBuf, Vec<u8>) {
    let path =
        find_built_dll(&env::current_exe().unwrap()).expect("找不到构建出的 wavesprig_apo.dll");
    let data = fs::read(&path).unwrap();
    (path, data)
}

#[test]
fn exports_only_com_entry_points() {
    let (path, data) = dll();
    let file = PeFile64::parse(&*data).unwrap();
    let characteristics = file.nt_headers().file_header().characteristics.get(LE);
    assert_ne!(
        characteristics.0 & pe::IMAGE_FILE_DLL.0,
        0,
        "{}",
        path.display()
    );
    let mut names: Vec<_> = file
        .export_table()
        .unwrap()
        .expect("没有导出表")
        .exports()
        .unwrap()
        .iter()
        .map(|e| String::from_utf8_lossy(e.name.expect("只应按名称导出")).into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["DllCanUnloadNow", "DllGetClassObject"]);
}

#[test]
fn has_no_manifest_resource() {
    let (_, data) = dll();
    let file = PeFile64::parse(&*data).unwrap();
    let resources = file
        .data_directories()
        .resource_directory(&*data, &file.section_table())
        .unwrap();
    if let Some(resources) = resources {
        let root = resources.root().unwrap();
        assert!(
            !root
                .entries
                .iter()
                .any(|e| matches!(e.name_or_id(), ResourceNameOrId::Id(pe::RT_MANIFEST))),
            "嵌入了 RT_MANIFEST"
        );
    }
}

#[test]
fn imports_only_system_dlls_without_vc_runtime() {
    let (_, data) = dll();
    let file = PeFile64::parse(&*data).unwrap();
    let mut libraries = Vec::new();
    if let Some(imports) = file.import_table().unwrap() {
        let mut descriptors = imports.descriptors().unwrap();
        while let Some(d) = descriptors.next().unwrap() {
            libraries.push(imports.name(d.name.get(LE)).unwrap().to_vec());
        }
    }
    if let Some(delayed) = file.delay_load_import_table().unwrap() {
        let mut descriptors = delayed.descriptors().unwrap();
        while let Some(d) = descriptors.next().unwrap() {
            libraries.push(delayed.name(d.dll_name_rva.get(LE)).unwrap().to_vec());
        }
    }
    assert!(!libraries.is_empty());
    let system = PathBuf::from(env::var_os("SystemRoot").unwrap()).join("System32");
    for library in libraries {
        let name = String::from_utf8(library).unwrap().to_ascii_lowercase();
        // System32 里可能装有 VC++ 运行库，只能按名称拒绝。
        let vc_runtime = ["vcruntime", "msvcp"].iter().any(|p| name.starts_with(p));
        assert!(!vc_runtime, "依赖须另行安装的 VC++ 运行库 {name}");
        let api_set = name.starts_with("api-ms-win-") || name.starts_with("ext-ms-win-");
        assert!(
            api_set || system.join(&name).is_file(),
            "导入了非系统 DLL {name}"
        );
    }
}
