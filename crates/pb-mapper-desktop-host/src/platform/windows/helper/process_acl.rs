//! Let the approved UI verify this service's image without elevating the UI.
use super::{Result, error, os};
use crate::platform::windows::win32::LocalAllocation;
use windows::{
    Win32::{Security::Authorization::*, Security::*, System::Threading::*},
    core::{PCWSTR, PWSTR},
};

/// Called by the service itself before publishing Running/listening. Preserve
/// its existing DACL and add only image-query access for the configured owner.
/// No process-control, memory, token, synchronization or handle-duplication
/// permission is granted. IPC still independently verifies the approved app.
pub(super) fn allow_identity_query(owner: &str) -> Result<()> {
    let process = unsafe { GetCurrentProcess() };
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let mut old_acl = std::ptr::null_mut();
    unsafe {
        GetSecurityInfo(
            process,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut old_acl),
            None,
            Some(&mut descriptor),
        )
    }
    .ok()
    .map_err(error)?;
    let _descriptor = unsafe { LocalAllocation::own(descriptor.0) };
    if old_acl.is_null() {
        return Err(error("helper process has no restrictive DACL"));
    }
    let mut sid = PSID::default();
    unsafe { ConvertStringSidToSidW(PCWSTR(os::wide(owner).as_ptr()), &mut sid) }.map_err(error)?;
    let _sid = unsafe { LocalAllocation::own(sid.0) };
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: PROCESS_QUERY_LIMITED_INFORMATION.0,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: PWSTR(sid.0.cast()),
            ..Default::default()
        },
    };
    let mut new_acl = std::ptr::null_mut();
    unsafe { SetEntriesInAclW(Some(&[entry]), Some(old_acl), &mut new_acl) }
        .ok()
        .map_err(error)?;
    let _acl = unsafe { LocalAllocation::own(new_acl.cast()) };
    unsafe {
        SetSecurityInfo(
            process,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(new_acl),
            None,
        )
    }
    .ok()
    .map_err(error)
}
