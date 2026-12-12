//! 管道安全描述符：只允许当前用户、Administrators、SYSTEM。
//!
//! 不能用 SDDL 里的 `OW`（Owner Rights）：helper 在 Phase 4 会以管理员身份运行，
//! 那时对象的 owner 可能是 Administrators 组，`OW` 会把普通权限的主程序挡在外面。
//! 这里显式取当前**用户账号 SID**（提升前后相同），主程序无论是否提权都能连。

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR};

use crate::IpcError;

/// 安全描述符的拥有者包装：Drop 时 LocalFree。
pub(crate) struct PipeSecurity {
    pub attributes: SECURITY_ATTRIBUTES,
    descriptor: PSECURITY_DESCRIPTOR,
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        if !self.descriptor.is_invalid() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.descriptor.0)));
            }
        }
    }
}

/// 生成 helper 管道用的 SECURITY_ATTRIBUTES。
pub(crate) fn pipe_security() -> Result<PipeSecurity, IpcError> {
    let sid = current_user_sid_string()?;
    let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{sid})");
    let sddl_wide = HSTRING::from(sddl);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        // SDDL_REVISION_1 = 1
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_wide.as_ptr()),
            1,
            &mut descriptor,
            None,
        )?;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: BOOL(0),
    };
    Ok(PipeSecurity {
        attributes,
        descriptor,
    })
}

/// 读取当前进程令牌的用户 SID 字符串（例如 `S-1-5-21-...-1001`）。
pub fn current_user_sid() -> Result<String, IpcError> {
    current_user_sid_string()
}

fn current_user_sid_string() -> Result<String, IpcError> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
    let result = token_sid_string(token);
    unsafe {
        let _ = CloseHandle(token);
    }
    result
}

fn token_sid_string(token: HANDLE) -> Result<String, IpcError> {
    let mut len = 0u32;
    // 第一次调用只取长度，预期返回 ERROR_INSUFFICIENT_BUFFER。
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut len as *mut u32) };
    if len == 0 {
        return Err(IpcError::Internal("读取用户 SID 长度失败".into()));
    }
    // TOKEN_USER 含指针，按 8 字节对齐分配。
    let words = (len as usize).div_ceil(std::mem::size_of::<u64>());
    let mut buf = vec![0u64; words];
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            len,
            &mut len as *mut u32,
        )?;
    }
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut sid_string = PWSTR::null();
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid_string)? };
    let sid = unsafe { sid_string.to_string() }
        .map_err(|e| IpcError::Internal(format!("SID 转字符串失败：{e}")))?;
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sid_string.0 as *mut core::ffi::c_void)));
    }
    Ok(sid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_security_attributes_with_acl() {
        let security = pipe_security().expect("构造安全描述符");
        assert!(security.attributes.nLength > 0);
        assert!(!security.attributes.lpSecurityDescriptor.is_null());
    }

    #[test]
    fn current_user_sid_is_sid_string() {
        let sid = current_user_sid_string().expect("读取当前用户 SID");
        assert!(sid.starts_with("S-1-"), "实际 SID: {sid}");
    }
}
