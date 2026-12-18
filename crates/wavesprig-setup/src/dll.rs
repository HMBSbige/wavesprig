use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::{fs, io};

use crate::Failure;
use sha2::digest::consts::U16;
use sha2::{Digest, Sha256};
use wavesprig_core::apo::APO_DLL_NAME;
use wavesprig_deploy::helper::{Exit, Note};
use wavesprig_deploy::{DeployError, Deployer};
use wavesprig_win::{check_apo, io_error, replace_dll};

fn content_hash(data: &[u8]) -> String {
    let (prefix, _) = Sha256::digest(data).split::<U16>();
    format!("{:032x}", u128::from_be_bytes(prefix.into()))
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
pub(super) fn install(data: &[u8], root: &Path) -> Result<Installed, Failure> {
    check_apo(data).map_err(|e| Failure(Exit::InvalidDll, e))?;
    let hash = content_hash(data);
    let path = root.join(&hash).join(APO_DLL_NAME);
    let reused = fs::read(&path).is_ok_and(|existing| existing == data);
    if !reused {
        replace_dll(&path, data).map_err(|e| Failure(Exit::Failed, e))?;
    }
    Ok(Installed { path, hash, reused })
}

pub(super) fn cleanup(deployer: &Deployer<'_>, root: &Path, uninstall: bool) -> Vec<Note> {
    let failed = |error: DeployError| {
        vec![Note::CleanupFailed {
            error: error.into(),
        }]
    };
    let state = match deployer.state() {
        Ok(state) if state.journal.is_some() => return vec![Note::CleanupDeferred],
        Ok(state) => state,
        Err(error) => return failed(error),
    };
    let registrations = match deployer.registrations(&state) {
        Ok(registrations) => registrations,
        Err(error) => return failed(error),
    };
    let keep: Vec<_> = registrations
        .values()
        .filter_map(|r| Path::new(&r.server_path).parent()?.file_name())
        .collect();
    let notes = sweep(root, &keep);
    if uninstall && registrations.is_empty() {
        _ = fs::remove_dir(root);
        if let Some(parent) = root.parent() {
            _ = fs::remove_dir(parent);
        }
    }
    notes
}

fn sweep(root: &Path, keep: &[&OsStr]) -> Vec<Note> {
    let failed = |e| Note::CleanupFailed {
        error: io_error(format_args!("enumerate {}", root.display()), &e),
    };
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => return vec![failed(e)],
    };
    let mut notes = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                notes.push(failed(e));
                continue;
            }
        };
        let name = entry.file_name();
        if !name.to_str().is_some_and(is_hash_dir)
            || keep.iter().any(|hash| hash.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        let dir = entry.path();
        if dir.is_dir()
            && let Err(e) = fs::remove_dir_all(&dir)
        {
            notes.push(Note::StaleVersionKept {
                error: io_error(format_args!("remove {}", dir.display()), &e),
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
    fn hash_directory_uses_the_sha256_prefix_including_leading_zeros() {
        assert_eq!(content_hash(b"s"), "043a718774c572bd8a25adbeb1bfcd5c");
    }

    #[test]
    fn install_validates_bytes_and_reuses_only_identical_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("apo");
        assert!(install(b"invalid", &root).is_err());
        assert!(!root.exists());

        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let apo = fs::read(system.join("WMALFXGFXDSP.dll")).unwrap();
        let first = install(&apo, &root).unwrap();
        assert!(!first.reused);
        assert_eq!(first.path, root.join(content_hash(&apo)).join(APO_DLL_NAME));
        assert_eq!(fs::read(&first.path).unwrap(), apo);
        assert!(install(&apo, &root).unwrap().reused);

        fs::write(&first.path, b"damaged").unwrap();
        assert!(!install(&apo, &root).unwrap().reused);
        assert_eq!(fs::read(first.path).unwrap(), apo);
    }

    #[test]
    fn sweep_retries_after_dll_is_released() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = tempfile::tempdir().unwrap();
        let stale = root.path().join(content_hash(b"stale"));
        fs::create_dir(&stale).unwrap();
        let locked = fs::File::options()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(stale.join(APO_DLL_NAME))
            .unwrap();
        assert!(matches!(
            sweep(root.path(), &[]).as_slice(),
            [Note::StaleVersionKept { .. }]
        ));
        drop(locked);
        assert!(sweep(root.path(), &[]).is_empty());
        assert!(!stale.exists());
    }

    #[test]
    fn cleanup_preserves_pending_registered_and_foreign_versions() {
        use wavesprig_deploy::memory::MemorySystem;
        use wavesprig_deploy::{ComponentRegistration, DeploymentState, Journal, Operation};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let older = root.join(content_hash(b"older"));
        let stale = root.join(content_hash(b"stale"));
        let foreign = root.join("notes");
        for dir in [&older, &stale, &foreign] {
            fs::create_dir_all(dir).unwrap();
        }
        let system = MemorySystem::default();
        let deployer = Deployer::new(&system, &system, &system, &system);
        let pending = DeploymentState {
            journal: Some(Journal {
                operation: Operation::Update,
                steps: vec![],
            }),
            ..Default::default()
        };
        system.external(|w| w.state = Some(serde_json::to_string(&pending).unwrap()));
        assert_eq!(cleanup(&deployer, root, false), [Note::CleanupDeferred]);
        assert!(stale.exists());

        let alias = root
            .join(content_hash(b"older").to_ascii_uppercase())
            .join(APO_DLL_NAME);
        let registered = ComponentRegistration::wavesprig(alias.to_string_lossy());
        system.external(|w| {
            w.state = None;
            w.components.insert(registered.clsid, registered);
        });
        let notes = cleanup(&deployer, root, false);
        assert!(notes.is_empty(), "{notes:?}");
        assert!(older.is_dir() && foreign.is_dir());
        assert!(!stale.exists());
    }
}
