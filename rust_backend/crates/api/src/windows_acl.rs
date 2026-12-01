//! Windows：控制密钥文件 DACL（§11 L736：SYSTEM、Administrators、服务账户只读）。

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HLOCAL, LocalFree, NO_ERROR, PSID};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W,
    NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SET_ACCESS, TRUSTEE_IS_SID, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    CopySid, CreateWellKnownSid, GetLengthSid, GetTokenInformation, LookupAccountNameW,
    TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid, ACL, CONTAINER_INHERIT_ACE,
    DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION,
    SID_NAME_USE, TOKEN_QUERY, TOKEN_USER, WELL_KNOWN_SID_TYPE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ALL_ACCESS, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};
use windows_sys::Win32::System::Memory::{LocalAlloc, LMEM_FIXED};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

struct OwnedSid {
    ptr: PSID,
}

impl Drop for OwnedSid {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                LocalFree(self.ptr as HLOCAL);
            }
        }
    }
}

impl OwnedSid {
    fn as_ptr(&self) -> PSID {
        self.ptr
    }
}

/// 解析服务账户（安装器 `--service-account`）；失败即不留文件。
pub fn validate_service_account(name_or_sid: &str) -> io::Result<()> {
    let _ = resolve_service_account_sid(name_or_sid)?;
    Ok(())
}

/// 安装阶段：当前进程用户可读写（写入密钥正文前）。
pub fn restrict_installer_write_temp(path: &Path) -> io::Result<()> {
    let sid = current_user_sid()?;
    apply_dacl(
        path,
        &[(sid.as_ptr(), FILE_GENERIC_READ | FILE_GENERIC_WRITE)],
    )
}

/// 最终 ACL：SYSTEM、Administrators、服务运行账户只读；受保护、不继承（§11 L736）。
pub fn restrict_control_key_final(path: &Path, service_account: &str) -> io::Result<()> {
    let system = well_known_sid(WinLocalSystemSid)?;
    let administrators = well_known_sid(WinBuiltinAdministratorsSid)?;
    let service = resolve_service_account_sid(service_account)?;
    apply_dacl(
        path,
        &[
            (system.as_ptr(), FILE_GENERIC_READ),
            (administrators.as_ptr(), FILE_GENERIC_READ),
            (service.as_ptr(), FILE_GENERIC_READ),
        ],
    )
}

fn apply_dacl(path: &Path, entries: &[(PSID, u32)]) -> io::Result<()> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut explicit: Vec<EXPLICIT_ACCESS_W> = entries
        .iter()
        .map(|(sid, access)| EXPLICIT_ACCESS_W {
            grfAccessPermissions: *access,
            grfAccessMode: SET_ACCESS,
            grfInheritance: 0,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: std::ptr::null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: 0,
                ptstrName: *sid as *mut u16,
            },
        })
        .collect();
    let mut new_dacl: *mut ACL = std::ptr::null_mut();
    let set_acl_status = unsafe {
        SetEntriesInAclW(
            explicit.len() as u32,
            explicit.as_mut_ptr(),
            std::ptr::null(),
            &mut new_dacl,
        )
    };
    if set_acl_status != NO_ERROR {
        return Err(io::Error::from_raw_os_error(set_acl_status as i32));
    }
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            new_dacl,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        if !new_dacl.is_null() {
            LocalFree(new_dacl as HLOCAL);
        }
    }
    if status != NO_ERROR {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

fn well_known_sid(kind: WELL_KNOWN_SID_TYPE) -> io::Result<OwnedSid> {
    let mut size = 0u32;
    unsafe {
        CreateWellKnownSid(kind, std::ptr::null_mut(), std::ptr::null_mut(), &mut size);
    }
    if size == 0 {
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    let ptr = unsafe { LocalAlloc(LMEM_FIXED, size as usize) };
    if ptr.is_null() {
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    let ok = unsafe {
        CreateWellKnownSid(kind, std::ptr::null_mut(), ptr as PSID, &mut size)
    };
    if ok == 0 {
        unsafe {
            LocalFree(ptr);
        }
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    Ok(OwnedSid { ptr: ptr as PSID })
}

fn resolve_service_account_sid(name_or_sid: &str) -> io::Result<OwnedSid> {
    let trimmed = name_or_sid.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "服务账户为空",
        ));
    }
    if trimmed.starts_with("S-") || trimmed.starts_with("s-") {
        let wide: Vec<u16> = trimmed.encode_utf16().chain(Some(0)).collect();
        let mut sid_ptr: PSID = std::ptr::null_mut();
        let ok = unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid_ptr) };
        if ok == 0 {
            return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
        }
        return Ok(OwnedSid { ptr: sid_ptr });
    }
    let name_wide: Vec<u16> = trimmed.encode_utf16().chain(Some(0)).collect();
    let mut sid_size = 0u32;
    let mut domain_size = 0u32;
    let mut use_type: SID_NAME_USE = 0;
    unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            name_wide.as_ptr(),
            std::ptr::null_mut(),
            &mut sid_size,
            std::ptr::null_mut(),
            &mut domain_size,
            &mut use_type,
        );
    }
    if sid_size == 0 {
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    let sid_ptr = unsafe { LocalAlloc(LMEM_FIXED, sid_size as usize) };
    if sid_ptr.is_null() {
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    let mut domain = vec![0u16; domain_size as usize];
    let ok = unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            name_wide.as_ptr(),
            sid_ptr as PSID,
            &mut sid_size,
            domain.as_mut_ptr(),
            &mut domain_size,
            &mut use_type,
        )
    };
    if ok == 0 {
        unsafe {
            LocalFree(sid_ptr);
        }
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    Ok(OwnedSid {
        ptr: sid_ptr as PSID,
    })
}

fn current_user_sid() -> io::Result<OwnedSid> {
    let mut token = 0isize;
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    let mut needed = 0u32;
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    let mut buffer = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        )
    };
    unsafe {
        CloseHandle(token);
    }
    if ok == 0 {
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    let token_user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let sid_len = unsafe { GetLengthSid(token_user.User.Sid) };
    let sid_copy = unsafe { LocalAlloc(LMEM_FIXED, sid_len as usize) };
    if sid_copy.is_null() {
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    let copied = unsafe { CopySid(sid_len, sid_copy as PSID, token_user.User.Sid) };
    if copied == 0 {
        unsafe {
            LocalFree(sid_copy);
        }
        return Err(io::Error::from_raw_os_error(unsafe { GetLastError() } as i32));
    }
    Ok(OwnedSid {
        ptr: sid_copy as PSID,
    })
}

/// §14.6 / N-90：新建 `logs/` 目录时设置继承 ACL（SYSTEM、Administrators、当前进程完全控制）。
pub fn restrict_logs_directory_new(path: &Path) -> io::Result<()> {
    let system = well_known_sid(WinLocalSystemSid)?;
    let administrators = well_known_sid(WinBuiltinAdministratorsSid)?;
    let current = current_user_sid()?;
    let full = FILE_ALL_ACCESS;
    apply_dacl_inherit(
        path,
        &[
            (system.as_ptr(), full),
            (administrators.as_ptr(), full),
            (current.as_ptr(), full),
        ],
    )
}

fn apply_dacl_inherit(path: &Path, entries: &[(PSID, u32)]) -> io::Result<()> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let inherit = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
    let mut explicit: Vec<EXPLICIT_ACCESS_W> = entries
        .iter()
        .map(|(sid, access)| EXPLICIT_ACCESS_W {
            grfAccessPermissions: *access,
            grfAccessMode: SET_ACCESS,
            grfInheritance: inherit,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: std::ptr::null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: 0,
                ptstrName: *sid as *mut u16,
            },
        })
        .collect();
    let mut new_dacl: *mut ACL = std::ptr::null_mut();
    let set_acl_status = unsafe {
        SetEntriesInAclW(
            explicit.len() as u32,
            explicit.as_mut_ptr(),
            std::ptr::null(),
            &mut new_dacl,
        )
    };
    if set_acl_status != NO_ERROR {
        return Err(io::Error::from_raw_os_error(set_acl_status as i32));
    }
    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            new_dacl,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        if !new_dacl.is_null() {
            LocalFree(new_dacl as HLOCAL);
        }
    }
    if status != NO_ERROR {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}
