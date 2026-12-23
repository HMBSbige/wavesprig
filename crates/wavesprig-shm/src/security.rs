use std::fmt::Write as _;

use windows::{
    Win32::{
        Foundation::{HANDLE, HLOCAL},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
            },
            GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TokenOwner, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::{HSTRING, Owned, PWSTR, Result},
};

pub(crate) const SYSTEM_SID: &str = "S-1-5-18";
/// `SECTION_ALL_ACCESS`。
pub(crate) const FULL_ACCESS: u32 = 0xf001f;
/// `SECTION_QUERY | SECTION_MAP_READ`：只能以只读方式映射。
pub(crate) const READ_ACCESS: u32 = 0x5;

/// 受保护、不继承的 DACL，SID 必须是规范字符串。
pub(crate) struct Dacl {
    pub full: Vec<String>,
    pub read: Option<String>,
}

impl Dacl {
    pub(crate) fn descriptor(&self) -> Result<Owned<HLOCAL>> {
        let mut sddl = String::from("D:P");
        for (sids, access) in [
            (self.full.as_slice(), FULL_ACCESS),
            (self.read.as_slice(), READ_ACCESS),
        ] {
            for sid in sids {
                let _ = write!(sddl, "(A;;{access:#x};;;{sid})");
            }
        }
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: 输出指针有效；SDDL 由规范 SID 构造。
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl),
                SDDL_REVISION_1,
                &raw mut sd,
                None,
            )
        }?;
        // SAFETY: 转换成功，返回的描述符归调用方以 LocalFree 释放。
        Ok(unsafe { Owned::new(HLOCAL(sd.0)) })
    }
}

fn sid_to_string(sid: PSID) -> Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: sid 来自仍存活的系统缓冲区，输出指针有效。
    unsafe { ConvertSidToStringSidW(sid, &raw mut text) }?;
    // SAFETY: 转换成功，字符串由调用方以 LocalFree 释放。
    let _free = unsafe { Owned::new(HLOCAL(text.0.cast())) };
    // SAFETY: API 返回以 NUL 结尾的宽字符串。
    Ok(unsafe { text.to_string() }?)
}

/// 规范化 `S-1-…` 形式的 SID；拒绝 `WD`、`BA` 等 SDDL 别名与无效文本。
pub(crate) fn canonical_sid(text: &str) -> Option<String> {
    if !text.get(..4)?.eq_ignore_ascii_case("S-1-") || text.contains('\0') {
        return None;
    }
    let mut sid = PSID::default();
    // SAFETY: 输入不含内嵌 NUL，输出指针有效。
    unsafe { ConvertStringSidToSidW(&HSTRING::from(text), &raw mut sid) }.ok()?;
    // SAFETY: 转换成功，SID 由调用方以 LocalFree 释放。
    let _free = unsafe { Owned::new(HLOCAL(sid.0)) };
    sid_to_string(sid).ok()
}

/// 当前进程令牌的用户 SID，以及新建对象默认采用的所有者 SID（二者可能不同）。
pub(crate) struct Identity {
    pub user: String,
    owner: String,
}

impl Identity {
    pub(crate) fn current() -> Result<Self> {
        let mut token = HANDLE::default();
        // SAFETY: 当前进程伪句柄始终有效，输出指针有效。
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) }?;
        // SAFETY: OpenProcessToken 返回独占句柄。
        let token = unsafe { Owned::new(token) };
        Ok(Self {
            user: token_sid(*token, TokenUser)?,
            owner: token_sid(*token, TokenOwner)?,
        })
    }

    pub(crate) fn trusts(&self, owner: &str) -> bool {
        [SYSTEM_SID, &self.user, &self.owner].contains(&owner)
    }
}

/// 读取以 SID 指针开头的令牌信息（`TOKEN_USER`、`TOKEN_OWNER`）。
fn token_sid(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<String> {
    let mut len = 0;
    // SAFETY: 不传缓冲时 API 只写 `len`。
    let _ = unsafe { GetTokenInformation(token, class, None, 0, &raw mut len) };
    let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: 缓冲至少 `len` 字节且按 8 字节对齐。
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some(buffer.as_mut_ptr().cast()),
            len,
            &raw mut len,
        )
    }?;
    // SAFETY: 两种结构都以指向同一缓冲内 SID 的指针开头。
    sid_to_string(unsafe { *buffer.as_ptr().cast::<PSID>() })
}

/// 内核对象所有者的 SID 字符串。句柄须有 `READ_CONTROL` 权限。
pub(crate) fn owner_of(handle: HANDLE) -> Result<String> {
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: 输出指针有效，owner 借用返回的描述符。
    unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&raw mut owner),
            None,
            None,
            None,
            Some(&raw mut sd),
        )
    }
    .ok()?;
    // SAFETY: GetSecurityInfo 成功，描述符由调用方以 LocalFree 释放。
    let _free = unsafe { Owned::new(HLOCAL(sd.0)) };
    sid_to_string(owner)
}

#[cfg(test)]
pub(crate) mod inspect {
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorControl,
        SE_DACL_PROTECTED,
    };

    use super::*;

    pub(crate) fn dacl_of(handle: HANDLE) -> Result<(bool, Vec<(String, u32)>)> {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: 输出指针有效，dacl 借用返回的描述符。
        unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&raw mut dacl),
                None,
                Some(&raw mut sd),
            )
        }
        .ok()?;
        // SAFETY: GetSecurityInfo 成功，描述符由调用方以 LocalFree 释放。
        let _free = unsafe { Owned::new(HLOCAL(sd.0)) };
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: `sd` 有效。
        unsafe { GetSecurityDescriptorControl(sd, &raw mut control, &raw mut revision) }?;
        assert!(!dacl.is_null());
        // SAFETY: 对象有 DACL 时 `dacl` 指向 `sd` 内的 ACL。
        let count = unsafe { (*dacl).AceCount };
        let mut entries = Vec::new();
        for i in 0..u32::from(count) {
            let mut ace = std::ptr::null_mut();
            // SAFETY: 下标在 AceCount 内。
            unsafe { GetAce(dacl, i, &raw mut ace) }?;
            // SAFETY: 本模块只创建允许项，其 SID 紧随掩码存放。
            let ace = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
            assert_eq!(ace.Header.AceType, 0, "只应有允许项");
            let sid = PSID((&raw const ace.SidStart).cast_mut().cast());
            entries.push((sid_to_string(sid)?, ace.Mask));
        }
        Ok((control & SE_DACL_PROTECTED.0 != 0, entries))
    }
}
