//! APO DLL 的静态检查、按内容安装与旧版本清理。

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use object::LittleEndian as LE;
use object::pe;
use object::read::pe::{ImageNtHeaders, PeFile64, ResourceNameOrId};
use sha2::{Digest, Sha256};
use wavesprig_core::apo::APO_DLL_NAME;
use wavesprig_deploy::helper::Note;
use wavesprig_deploy::ports::PortError;

#[derive(Debug, thiserror::Error)]
pub(super) enum DllError {
    #[error("access {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("not a valid 64-bit PE file: {0}")]
    NotPe(#[from] object::Error),
    #[error("machine type 0x{found:04x} doesn't match this computer (0x{expected:04x})")]
    Machine { found: u16, expected: u16 },
    #[error("not a DLL")]
    NotDll,
    #[error("DllGetClassObject is not exported by name")]
    MissingExport,
    #[error("depends on the VC++ runtime {0}, which isn't part of Windows")]
    VcRuntime(String),
    #[error("embeds a manifest resource; the protected audio process refuses to load it")]
    EmbeddedManifest,
}

impl From<DllError> for PortError {
    fn from(error: DllError) -> Self {
        match &error {
            DllError::Io { source, .. } => wavesprig_win::io_error(&error, source),
            _ => Self::other(error.to_string()),
        }
    }
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> DllError + '_ {
    move |source| DllError::Io {
        path: path.to_owned(),
        source,
    }
}

const HOST_MACHINE: u16 = if cfg!(target_arch = "aarch64") {
    pe::IMAGE_FILE_MACHINE_ARM64.0
} else {
    pe::IMAGE_FILE_MACHINE_AMD64.0
};

pub(super) fn check(data: &[u8]) -> Result<(), DllError> {
    let file = PeFile64::parse(data)?;
    let header = file.nt_headers().file_header();
    let machine = header.machine.get(LE).0;
    if machine != HOST_MACHINE {
        return Err(DllError::Machine {
            found: machine,
            expected: HOST_MACHINE,
        });
    }
    if header.characteristics.get(LE).0 & pe::IMAGE_FILE_DLL.0 == 0 {
        return Err(DllError::NotDll);
    }

    let exports = file.export_table()?.ok_or(DllError::MissingExport)?;
    if !exports
        .exports()?
        .iter()
        .any(|e| e.name == Some(b"DllGetClassObject"))
    {
        return Err(DllError::MissingExport);
    }
    if let Some(imports) = file.import_table()? {
        let mut descriptors = imports.descriptors()?;
        while let Some(descriptor) = descriptors.next()? {
            let name = imports.name(descriptor.name.get(LE))?;
            let name = String::from_utf8_lossy(name).to_ascii_lowercase();
            if ["vcruntime", "msvcp"].iter().any(|p| name.starts_with(p)) {
                return Err(DllError::VcRuntime(name));
            }
        }
    }

    if let Some(resources) = file
        .data_directories()
        .resource_directory(data, &file.section_table())?
    {
        let root = resources.root()?;
        if root
            .entries
            .iter()
            .any(|e| matches!(e.name_or_id(), ResourceNameOrId::Id(pe::RT_MANIFEST)))
        {
            return Err(DllError::EmbeddedManifest);
        }
    }
    Ok(())
}

fn content_hash(data: &[u8]) -> String {
    let mut hash = String::with_capacity(32);
    for byte in &Sha256::digest(data)[..16] {
        write!(hash, "{byte:02x}").unwrap();
    }
    hash
}

fn is_hash_dir(name: &str) -> bool {
    name.len() == 32
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) struct Installed {
    pub(super) path: PathBuf,
    pub(super) hash: String,
    pub(super) reused: bool,
}

/// 按内容分目录，避免覆盖音频引擎仍在使用的 DLL。
pub(super) fn install(source: &Path, root: &Path) -> Result<Installed, DllError> {
    let data = fs::read(source).map_err(io_error(source))?;
    check(&data)?;
    let hash = content_hash(&data);
    let dir = root.join(&hash);
    let path = dir.join(APO_DLL_NAME);
    let reused = fs::read(&path).is_ok_and(|existing| existing == data);
    if !reused {
        fs::create_dir_all(&dir).map_err(io_error(&dir))?;
        let temp = path.with_added_extension(format!("{}.tmp", std::process::id()));
        fs::write(&temp, &data).map_err(io_error(&temp))?;
        fs::rename(&temp, &path).map_err(|e| {
            _ = fs::remove_file(&temp);
            io_error(&path)(e)
        })?;
    }
    Ok(Installed { path, hash, reused })
}

pub(super) fn sweep(root: &Path, keep: &BTreeSet<&Path>) -> Vec<Note> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let ours = entry.file_name().to_str().is_some_and(is_hash_dir);
        if !ours || !dir.is_dir() || keep.contains(dir.as_path()) {
            continue;
        }
        if let Err(e) = fs::remove_dir_all(&dir) {
            notes.push(Note::StaleVersionKept {
                error: wavesprig_win::io_error(format_args!("remove {}", dir.display()), &e),
                path: dir.to_string_lossy().into_owned(),
            });
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_dll_images() {
        let exe = fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(matches!(check(&exe), Err(DllError::NotDll)));
        assert!(matches!(check(b"MZ not really"), Err(DllError::NotPe(_))));
    }

    #[test]
    fn system_dlls_are_classified() {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let kernel32 = fs::read(system.join("kernel32.dll")).unwrap();
        assert!(matches!(check(&kernel32), Err(DllError::MissingExport)));
        let apo = fs::read(system.join("WMALFXGFXDSP.dll")).unwrap();
        check(&apo).unwrap();
    }

    #[test]
    fn hash_names_only_match_our_directories() {
        let hash = content_hash(b"abc");
        assert_eq!(hash, "ba7816bf8f01cfea414140de5dae2223");
        assert!(is_hash_dir(&hash));
        assert!(!is_hash_dir("BA7816BF8F01CFEA414140DE5DAE2223"));
        assert!(!is_hash_dir("logs"));
    }

    #[test]
    fn sweep_keeps_registered_and_foreign_entries() {
        let root =
            std::env::temp_dir().join(format!("wavesprig-sweep-test-{}", std::process::id()));
        let keep = root.join(content_hash(b"keep"));
        let older = root.join(content_hash(b"older"));
        let stale = root.join(content_hash(b"stale"));
        let foreign = root.join("notes");
        for dir in [&keep, &older, &stale, &foreign] {
            fs::create_dir_all(dir).unwrap();
        }
        let notes = sweep(&root, &BTreeSet::from([keep.as_path(), older.as_path()]));
        let survived = (
            keep.is_dir(),
            older.is_dir(),
            foreign.is_dir(),
            stale.exists(),
        );
        fs::remove_dir_all(&root).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(survived, (true, true, true, false));
    }
}
