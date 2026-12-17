use object::LittleEndian as LE;
use object::pe;
use object::read::pe::{ExportTarget, ImageNtHeaders, PeFile64, ResourceNameOrId};
use wavesprig_deploy::SignatureStatus;
use wavesprig_deploy::ports::PortError;

#[derive(Debug, thiserror::Error)]
enum ApoError {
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

/// 静态检查 APO。证书表的存在不能证明签名可信，此时返回 `None`，待安装后验签。
pub fn check_apo(data: &[u8]) -> Result<Option<SignatureStatus>, PortError> {
    let file = parse(data).map_err(|e| PortError::other(e.to_string()))?;
    Ok(file
        .data_directories()
        .get(pe::IMAGE_DIRECTORY_ENTRY_SECURITY)
        .is_none()
        .then_some(SignatureStatus::Unsigned))
}

const HOST_MACHINE: u16 = if cfg!(target_arch = "aarch64") {
    pe::IMAGE_FILE_MACHINE_ARM64.0
} else {
    pe::IMAGE_FILE_MACHINE_AMD64.0
};

fn parse(data: &[u8]) -> Result<PeFile64<'_>, ApoError> {
    let file = PeFile64::parse(data)?;
    let header = file.nt_headers().file_header();
    let machine = header.machine.get(LE).0;
    if machine != HOST_MACHINE {
        return Err(ApoError::Machine {
            found: machine,
            expected: HOST_MACHINE,
        });
    }
    if header.characteristics.get(LE).0 & pe::IMAGE_FILE_DLL.0 == 0 {
        return Err(ApoError::NotDll);
    }

    check_class_factory(&file)?;
    if let Some(imports) = file.import_table()? {
        let mut descriptors = imports.descriptors()?;
        while let Some(descriptor) = descriptors.next()? {
            let name = imports.name(descriptor.name.get(LE))?;
            if [b"vcruntime".as_slice(), b"msvcp"]
                .into_iter()
                .any(|prefix| {
                    name.get(..prefix.len())
                        .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
                })
            {
                return Err(ApoError::VcRuntime(
                    String::from_utf8_lossy(name).into_owned(),
                ));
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
            return Err(ApoError::EmbeddedManifest);
        }
    }
    Ok(file)
}

fn check_class_factory(file: &PeFile64<'_>) -> Result<(), ApoError> {
    let exports = file.export_table()?.ok_or(ApoError::MissingExport)?;
    // 同一地址可有多个名字，按地址枚举只保留其中一个。
    for (pointer, index) in exports.name_iter() {
        if exports.name_from_pointer(pointer)? == b"DllGetClassObject"
            && !matches!(exports.target_by_index(index)?, ExportTarget::Address(0))
        {
            return Ok(());
        }
    }
    Err(ApoError::MissingExport)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_apo_images() {
        let exe = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(matches!(parse(&exe), Err(ApoError::NotDll)));
        assert!(matches!(parse(b"MZ not really"), Err(ApoError::NotPe(_))));
        let system =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let kernel32 = std::fs::read(system.join("kernel32.dll")).unwrap();
        assert!(matches!(parse(&kernel32), Err(ApoError::MissingExport)));
    }
}
