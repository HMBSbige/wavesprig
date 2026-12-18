//! 只用本地缓存校验内嵌签名，不检查吊销。签名有效且证书链通过微软根策略才算微软签名。

use std::mem::size_of;
use std::path::Path;

use wavesprig_deploy::SignatureStatus;
use windows::Win32::Foundation::{
    GetLastError, HWND, INVALID_HANDLE_VALUE, TRUST_E_NOSIGNATURE, TRUST_E_PROVIDER_UNKNOWN,
    TRUST_E_SUBJECT_FORM_UNKNOWN,
};
use windows::Win32::Security::Cryptography::{
    CERT_CHAIN_POLICY_MICROSOFT_ROOT, CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_STATUS,
    CertVerifyCertificateChainPolicy,
};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
    WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvSignerFromChain,
    WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows::core::{HRESULT, HSTRING, PCWSTR};

pub fn dll_signature(path: &Path) -> windows::core::Result<SignatureStatus> {
    // 文件不可读时 WinVerifyTrust 只报“无签名”，先单独确认以免误判。
    std::fs::File::open(path)?;
    let wide = HSTRING::from(path);
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &raw mut file,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let verify = |data: &mut WINTRUST_DATA| {
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        // SAFETY: `data` 与它指向的 `file`、`wide` 在调用期间有效；结构大小已填写。
        HRESULT(unsafe {
            WinVerifyTrust(
                HWND(INVALID_HANDLE_VALUE.0),
                &raw mut action,
                std::ptr::from_mut(data).cast(),
            )
        })
    };

    let status = verify(&mut data);
    // 文件无法读取等系统错误（FACILITY_WIN32）不是签名结论。
    let system_error = |e: HRESULT| e.0.cast_unsigned() & 0xffff_0000 == 0x8007_0000;
    let result = match status {
        HRESULT(0) => Ok(chain_status(&data)),
        TRUST_E_NOSIGNATURE => {
            // SAFETY: 紧接在 WinVerifyTrust 之后读取线程错误码，区分“没有签名”与“签名损坏”。
            let detail = unsafe { GetLastError() }.to_hresult();
            if system_error(detail) {
                Err(windows::core::Error::from_hresult(detail))
            } else if [
                TRUST_E_NOSIGNATURE,
                TRUST_E_SUBJECT_FORM_UNKNOWN,
                TRUST_E_PROVIDER_UNKNOWN,
            ]
            .contains(&detail)
            {
                Ok(SignatureStatus::Unsigned)
            } else {
                Ok(SignatureStatus::Invalid)
            }
        }
        e if system_error(e) => Err(windows::core::Error::from_hresult(e)),
        _ => Ok(SignatureStatus::Invalid),
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    _ = verify(&mut data);
    result
}

fn chain_status(data: &WINTRUST_DATA) -> SignatureStatus {
    // SAFETY: 验证成功后状态句柄有效，直到以 WTD_STATEACTION_CLOSE 关闭；返回的指针由它拥有。
    let chain = unsafe {
        let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
        if provider.is_null() {
            return SignatureStatus::ThirdParty;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, false, 0);
        if signer.is_null() {
            return SignatureStatus::ThirdParty;
        }
        (*signer).pChainContext
    };
    if chain.is_null() {
        return SignatureStatus::ThirdParty;
    }
    let para = CERT_CHAIN_POLICY_PARA {
        cbSize: size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
        ..Default::default()
    };
    let mut status = CERT_CHAIN_POLICY_STATUS {
        cbSize: size_of::<CERT_CHAIN_POLICY_STATUS>() as u32,
        ..Default::default()
    };
    // SAFETY: `chain` 在状态句柄关闭前有效；参数结构大小已填写。
    let checked = unsafe {
        CertVerifyCertificateChainPolicy(
            CERT_CHAIN_POLICY_MICROSOFT_ROOT,
            chain,
            &raw const para,
            &raw mut status,
        )
    };
    if checked.as_bool() && status.dwError == 0 {
        SignatureStatus::Microsoft
    } else {
        SignatureStatus::ThirdParty
    }
}
